use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Serialize;

use crate::auth::session::SessionState;
use crate::db;
use crate::error::AppError;
use crate::imap::client::ImapClient;

#[derive(Serialize, Clone)]
struct QuotaResponse {
    /// Storage used in bytes, or null if unavailable.
    usage_bytes: Option<u64>,
    /// Storage limit in bytes, or null if unlimited/unavailable.
    limit_bytes: Option<u64>,
}

/// `GET /api/quota`
///
/// Returns the mailbox storage quota for the authenticated user.
/// Tries IMAP GETQUOTAROOT first; if no quota is configured, falls back to
/// summing RFC822.SIZE across all folders via IMAP FETCH (with a 90s timeout).
pub async fn get_quota(
    Extension(session): Extension<SessionState>,
    Extension(imap_client): Extension<Arc<dyn ImapClient>>,
    Extension(db_pool_manager): Extension<Arc<db::pool::DbPoolManager>>,
) -> Result<Response, AppError> {
    let creds = session.imap_creds();

    if let Some(cached) = QUOTA_CACHE.get(&session.user_hash)
        && cached.0 > Instant::now()
    {
        return Ok(Json(cached.1.clone()).into_response());
    }

    // Try IMAP GETQUOTAROOT first.
    let quota = imap_client.get_quota(&creds).await.unwrap_or(None);
    // Summing every folder's size is far heavier than asking for the quota.
    let ttl = if quota.is_some() { QUOTA_TTL } else { SUMMED_SIZE_TTL };

    let resp = match quota {
        Some(q) => QuotaResponse {
            usage_bytes: Some(q.usage_bytes),
            limit_bytes: if q.limit_bytes > 0 { Some(q.limit_bytes) } else { None },
        },
        None => {
            // No IMAP QUOTA — sum RFC822.SIZE across all folders.
            let folders: Vec<String> = db::pool::with_user_db(&db_pool_manager, &session.user_hash, |conn| {
                Ok(
                    db::folders::get_all_folders(conn)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|f| f.name)
                        .collect(),
                )
            })
            .await
            .map_err(|e| AppError::InternalError(format!("Database error: {e}")))?;

            // Fetch sizes with a 90s overall timeout.
            let total = tokio::time::timeout(Duration::from_secs(90), async {
                let mut sum: u64 = 0;
                for folder in &folders {
                    if let Ok(size) = imap_client.fetch_folder_size(&creds, folder).await {
                        sum += size;
                    }
                }
                sum
            })
            .await
            .unwrap_or_else(|_| {
                tracing::warn!("Quota folder-size fallback timed out after 90s");
                0
            });

            QuotaResponse {
                usage_bytes: if total > 0 { Some(total) } else { None },
                limit_bytes: None,
            }
        }
    };

    QUOTA_CACHE.insert(session.user_hash.clone(), (Instant::now() + ttl, resp.clone()));
    Ok(Json(resp).into_response())
}

/// How long a quota answer is reused: the client asks every 5 minutes per tab,
/// and each answer costs an IMAP login (and, without QUOTA support, a FETCH of
/// every message size in every folder).
const QUOTA_TTL: Duration = Duration::from_secs(5 * 60);
const SUMMED_SIZE_TTL: Duration = Duration::from_secs(30 * 60);

static QUOTA_CACHE: LazyLock<dashmap::DashMap<String, (Instant, QuotaResponse)>> =
    LazyLock::new(dashmap::DashMap::new);

/// This module's routes (`routes::registry`): signed in, with CSRF.
pub(crate) fn routes() -> crate::routes::Routes {
    use crate::routes::Routes;
    use axum::routing::get;

    Routes::new()
        .route("/quota", get(get_quota))
        .authed()
}
