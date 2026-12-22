//! One way bytes come into the Files store (Files saves and uploads, note
//! attachments, mail captured to Notes, WebDAV, imports).
//!
//! [`Ingest::begin`] takes one of the user's upload slots
//! ([`store::MAX_UPLOADS`]); [`Ingest::stage`] streams a body into `tmp/`
//! within the size limit and what the quota leaves now; [`Ingest::commit`]
//! takes the user's [`store::lock`], places the blob, runs the caller's
//! rows in one transaction, removes a blob no row came to use when that
//! fails, and settles the slot. The slot goes when the `Ingest` is dropped,
//! an early return included. Callers keep their rows and how they answer
//! an [`IngestError`].

use std::sync::Arc;

use axum::body::Bytes;
use futures::Stream;
use rusqlite::Connection;

use super::store::{self, Slot, StageError, Staged, Store};
use crate::db::pool::DbPoolManager;

/// Why an ingest stopped; `E` is the caller's own refusal (its rows').
#[derive(Debug)]
pub enum IngestError<E> {
    /// Staging stopped: over the size limit or the quota, the body broke
    /// off, or `tmp/` could not be written.
    Stage(StageError),
    /// A staged file could not be moved into `blobs/`.
    Place(std::io::Error),
    /// The user's database could not be reached (or a blocking task
    /// failed).
    Internal(String),
    /// The caller's rows were refused (nothing of them written).
    Refused(E),
}

/// An upload in progress for one user: one upload slot, the store and the
/// quota. Stage and commit any number of files with it, one at a time.
pub struct Ingest {
    pools: Arc<DbPoolManager>,
    user: String,
    store: Store,
    slot: Slot,
    quota: Option<u64>,
    max: u64,
}

impl Ingest {
    /// One of the user's upload slots in `store` (quota `quota`, files of
    /// at most `max` bytes), or `None` when the user has
    /// [`store::MAX_UPLOADS`] going.
    pub fn begin(pools: Arc<DbPoolManager>, user: &str, store: Store, quota: Option<u64>, max: u64) -> Option<Self> {
        let slot = store::begin_upload(&store)?;
        Some(Ingest { pools, user: user.to_string(), store, slot, quota, max })
    }

    /// The quota (`None`: no limit), for the rows' exact check.
    pub fn quota(&self) -> Option<u64> {
        self.quota
    }

    /// What the quota leaves now (`u64::MAX`: no quota).
    pub async fn room<E>(&self) -> Result<u64, IngestError<E>> {
        let used = crate::db::pool::with_user_db(&self.pools, &self.user, |c| Ok(super::db::usage(c).map(|u| u.used)))
            .await
            .map_err(IngestError::Internal)?
            .map_err(|e| {
                IngestError::Internal(match e {
                    super::db::FilesError::Db(e) => format!("Files: {e}"),
                    other => format!("Files: {other:?}"),
                })
            })?;
        Ok(self.quota.map(|q| q.saturating_sub(used)).unwrap_or(u64::MAX))
    }

    /// Stream `body` into `tmp/` within the size limit and what the quota
    /// leaves now.
    pub async fn stage<S, B, E>(&mut self, body: S) -> Result<Staged, IngestError<E>>
    where
        S: Stream<Item = Result<Bytes, B>> + Unpin,
        B: std::fmt::Display,
    {
        let room = self.room().await?;
        self.stage_in(body, room).await
    }

    /// [`Self::stage`] within `room` (what the quota leaves, as the caller
    /// counts it: a save that may take the place of a version may use its
    /// room too).
    pub async fn stage_in<S, B, E>(&mut self, body: S, room: u64) -> Result<Staged, IngestError<E>>
    where
        S: Stream<Item = Result<Bytes, B>> + Unpin,
        B: std::fmt::Display,
    {
        store::stage(&self.store, body, self.max, room, &mut self.slot).await.map_err(IngestError::Stage)
    }

    /// [`Self::stage`] for bytes already in memory.
    pub async fn stage_bytes<E>(&mut self, data: Vec<u8>) -> Result<Staged, IngestError<E>> {
        let room = self.room().await?;
        self.stage_bytes_in(data, room).await
    }

    /// [`Self::stage_in`] for bytes already in memory.
    pub async fn stage_bytes_in<E>(&mut self, data: Vec<u8>, room: u64) -> Result<Staged, IngestError<E>> {
        store::stage_bytes(&self.store, data, self.max, room, &mut self.slot).await.map_err(IngestError::Stage)
    }

    /// Place `staged` and write its rows with `f`, in one transaction under
    /// the user's lock (check the quota there, with [`Self::quota`]). When
    /// `f` or the database fails, the blob goes again unless a row uses it.
    pub async fn commit<T, E>(&mut self, staged: Staged, f: impl FnOnce(&Connection) -> Result<T, E> + Send + 'static) -> Result<T, IngestError<E>>
    where
        T: Send + 'static,
        E: From<rusqlite::Error> + Send + 'static,
    {
        self.commit_all(vec![staged], move |c| f(c).map(|t| (t, Vec::new()))).await
    }

    /// [`Self::commit`] for rows that may take the place of others: `f`
    /// also answers the blobs no row uses any more, removed still under the
    /// lock (so a save of the same bytes cannot come between).
    pub async fn commit_replacing<T, E>(
        &mut self,
        staged: Staged,
        f: impl FnOnce(&Connection) -> Result<(T, Vec<String>), E> + Send + 'static,
    ) -> Result<T, IngestError<E>>
    where
        T: Send + 'static,
        E: From<rusqlite::Error> + Send + 'static,
    {
        self.commit_all(vec![staged], f).await
    }

    /// [`Self::commit`] for several staged files written by one transaction
    /// (a mail's parts): all placed first, all forgotten when it fails.
    pub async fn commit_many<T, E>(&mut self, staged: Vec<Staged>, f: impl FnOnce(&Connection) -> Result<T, E> + Send + 'static) -> Result<T, IngestError<E>>
    where
        T: Send + 'static,
        E: From<rusqlite::Error> + Send + 'static,
    {
        self.commit_all(staged, move |c| f(c).map(|t| (t, Vec::new()))).await
    }

    async fn commit_all<T, E>(
        &mut self,
        staged: Vec<Staged>,
        f: impl FnOnce(&Connection) -> Result<(T, Vec<String>), E> + Send + 'static,
    ) -> Result<T, IngestError<E>>
    where
        T: Send + 'static,
        E: From<rusqlite::Error> + Send + 'static,
    {
        let shas: Vec<String> = staged.iter().map(|s| s.sha256.clone()).collect();
        // Placing, the rows and removing what they leave unused run in a task
        // of their own that holds the user's lock: a request dropped while
        // the blocking transaction still writes cannot let a save of the
        // same bytes (or a sweep) in between.
        let held = store::lock(&self.user).lock_owned().await;
        let (pools, user, st) = (Arc::clone(&self.pools), self.user.clone(), self.store.clone());
        let task = tokio::spawn(async move {
            let _held = held;
            let placing = st.clone();
            let placed = tokio::task::spawn_blocking(move || staged.into_iter().try_for_each(|s| s.place(&placing))).await;
            let written = match placed {
                Ok(Ok(())) => crate::db::pool::with_user_db(&pools, &user, move |c| Ok(in_tx(c, f)))
                    .await
                    .map_err(IngestError::Internal)
                    .and_then(|r| r.map_err(IngestError::Refused)),
                Ok(Err(e)) => Err(IngestError::Place(e)),
                Err(e) => Err(IngestError::Internal(e.to_string())),
            };
            match written {
                Ok((t, gone)) => {
                    if !gone.is_empty() {
                        let _ = tokio::task::spawn_blocking(move || store::remove_blobs(&st, &gone)).await;
                    }
                    Ok(t)
                }
                Err(e) => {
                    forget_unused(&pools, &user, &st, &shas).await;
                    Err(e)
                }
            }
        });
        let out = task.await.unwrap_or_else(|e| Err(IngestError::Internal(e.to_string())));
        // The bytes are in the rows now (or gone): no longer counted here.
        self.slot.settle();
        out
    }
}

/// `f` in a write transaction of its own, or in the one open on `conn`.
fn in_tx<T, E: From<rusqlite::Error>>(conn: &Connection, f: impl FnOnce(&Connection) -> Result<T, E>) -> Result<T, E> {
    if !conn.is_autocommit() {
        return f(conn);
    }
    let tx = crate::db::write_tx(conn)?;
    let out = f(&tx)?;
    tx.commit()?;
    Ok(out)
}

/// The rows were not written: blobs placed for them that no row uses go
/// now (call under the user's lock), not at the next sweep. Kept when the
/// database cannot say.
pub(crate) async fn forget_unused(pools: &DbPoolManager, user: &str, store: &Store, shas: &[String]) {
    let wanted = shas.to_vec();
    let unused = crate::db::pool::with_user_db(pools, user, move |c| {
        let mut unused = Vec::new();
        for sha in wanted {
            let used = c.query_row("SELECT EXISTS (SELECT 1 FROM file_blobs WHERE sha256 = ?1)", [&sha], |r| r.get::<_, bool>(0)).map_err(|e| e.to_string())?;
            if !used && !unused.contains(&sha) {
                unused.push(sha);
            }
        }
        Ok(unused)
    })
    .await
    .unwrap_or_default();
    if !unused.is_empty() {
        store::remove_blobs(store, &unused);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::db::{self as fdb, FilesError};

    const USER: &str = "ab12cd34";

    struct Env {
        _dir: tempfile::TempDir,
        pools: Arc<DbPoolManager>,
        store: Store,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_str().unwrap().to_string();
        crate::auth::user_data::provision_user_data(&data, USER).unwrap();
        let pools = Arc::new(DbPoolManager::new(data.clone(), 2, std::time::Duration::from_secs(60), 10));
        let store = Store::for_user(&data, None, USER).unwrap();
        Env { _dir: dir, pools, store }
    }

    fn begin(e: &Env, quota: Option<u64>) -> Option<Ingest> {
        Ingest::begin(e.pools.clone(), USER, e.store.clone(), quota, 100)
    }

    /// A row for the blob, as a file's version would make.
    fn use_blob(sha: String, size: u64, quota: Option<u64>) -> impl FnOnce(&Connection) -> Result<(), FilesError> + Send + 'static {
        move |c| fdb::use_blob(c, &sha, size, quota, 1)
    }

    async fn blob_rows(e: &Env) -> i64 {
        crate::db::pool::with_user_db(&e.pools, USER, |c| c.query_row("SELECT COUNT(*) FROM file_blobs", [], |r| r.get(0)).map_err(|x| x.to_string())).await.unwrap()
    }

    #[tokio::test]
    async fn commit_places_the_blob_and_writes_the_rows() {
        let e = env();
        let mut ing = begin(&e, None).unwrap();
        let staged = ing.stage_bytes::<FilesError>(b"hello".to_vec()).await.unwrap();
        let sha = staged.sha256.clone();
        ing.commit(staged, use_blob(sha.clone(), 5, None)).await.unwrap();
        assert!(e.store.blob_path(&sha).is_file());
        assert_eq!(blob_rows(&e).await, 1);
    }

    #[tokio::test]
    async fn a_refused_write_forgets_the_blob_and_rolls_back() {
        let e = env();
        let mut ing = begin(&e, None).unwrap();
        let staged = ing.stage_bytes::<FilesError>(b"refused".to_vec()).await.unwrap();
        let sha = staged.sha256.clone();
        let s2 = sha.clone();
        let r = ing
            .commit(staged, move |c| {
                fdb::use_blob(c, &s2, 7, None, 1)?;
                Err::<(), _>(FilesError::NotFound)
            })
            .await;
        assert!(matches!(r, Err(IngestError::Refused(FilesError::NotFound))));
        assert!(!e.store.blob_path(&sha).exists(), "no row uses it: gone now");
        assert_eq!(blob_rows(&e).await, 0, "the transaction was rolled back");
    }

    #[tokio::test]
    async fn a_refused_write_keeps_a_blob_another_row_uses() {
        let e = env();
        let mut ing = begin(&e, None).unwrap();
        let first = ing.stage_bytes::<FilesError>(b"shared".to_vec()).await.unwrap();
        let sha = first.sha256.clone();
        ing.commit(first, use_blob(sha.clone(), 6, None)).await.unwrap();
        let again = ing.stage_bytes::<FilesError>(b"shared".to_vec()).await.unwrap();
        let r = ing.commit(again, |_| Err::<(), _>(FilesError::OverQuota)).await;
        assert!(matches!(r, Err(IngestError::Refused(FilesError::OverQuota))));
        assert!(e.store.blob_path(&sha).is_file());
    }

    #[tokio::test]
    async fn commit_many_forgets_every_part() {
        let e = env();
        let mut ing = begin(&e, None).unwrap();
        let a = ing.stage_bytes::<FilesError>(b"part a".to_vec()).await.unwrap();
        let b = ing.stage_bytes::<FilesError>(b"part b".to_vec()).await.unwrap();
        let shas = [a.sha256.clone(), b.sha256.clone()];
        let r = ing.commit_many(vec![a, b], |_| Err::<(), _>(FilesError::NotFound)).await;
        assert!(r.is_err());
        assert!(shas.iter().all(|s| !e.store.blob_path(s).exists()));
    }

    #[tokio::test]
    async fn commit_replacing_removes_the_blobs_the_rows_dropped() {
        let e = env();
        let mut ing = begin(&e, None).unwrap();
        let old = ing.stage_bytes::<FilesError>(b"old".to_vec()).await.unwrap();
        let old_sha = old.sha256.clone();
        ing.commit(old, use_blob(old_sha.clone(), 3, None)).await.unwrap();
        let new = ing.stage_bytes::<FilesError>(b"new".to_vec()).await.unwrap();
        let (n, o) = (new.sha256.clone(), old_sha.clone());
        ing.commit_replacing(new, move |c| {
            fdb::use_blob(c, &n, 3, None, 1)?;
            Ok::<_, FilesError>(((), fdb::release(c, &[o])?))
        })
        .await
        .unwrap();
        assert!(!e.store.blob_path(&old_sha).exists());
        assert_eq!(blob_rows(&e).await, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dropped_commit_keeps_the_lock_until_the_rows_are_written() {
        let e = env();
        let mut ing = begin(&e, None).unwrap();
        let staged = ing.stage_bytes::<FilesError>(b"slow".to_vec()).await.unwrap();
        let sha = staged.sha256.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let commit = ing.commit(staged, move |c| {
            let _ = started_tx.send(());
            std::thread::sleep(std::time::Duration::from_millis(400));
            fdb::use_blob(c, &sha, 4, None, 1)
        });
        // The request goes away while the transaction is writing.
        let dropped = tokio::time::timeout(std::time::Duration::from_millis(1500), async {
            tokio::select! {
                _ = commit => panic!("the commit should still be writing"),
                _ = tokio::task::spawn_blocking(move || started_rx.recv()) => {}
            }
        })
        .await;
        assert!(dropped.is_ok(), "the transaction started");
        let lock = store::lock(USER);
        assert!(lock.try_lock().is_err(), "the lock is still held while the rows are written");
        let held = tokio::time::timeout(std::time::Duration::from_secs(5), lock.lock()).await;
        assert!(held.is_ok(), "the lock goes once the write is done");
        drop(held);
        assert_eq!(blob_rows(&e).await, 1, "the write finished although the request went away");
    }

    #[tokio::test]
    async fn the_quota_refuses_what_does_not_fit() {
        let e = env();
        let mut ing = begin(&e, Some(10)).unwrap();
        let staged = ing.stage_bytes::<FilesError>(b"123456".to_vec()).await.unwrap();
        let sha = staged.sha256.clone();
        ing.commit(staged, use_blob(sha, 6, Some(10))).await.unwrap();
        assert_eq!(ing.room::<FilesError>().await.unwrap(), 4);
        let over = ing.stage_bytes::<FilesError>(b"abcde".to_vec()).await;
        assert!(matches!(over, Err(IngestError::Stage(StageError::OverQuota))));
        let large = ing.stage_in::<_, _, FilesError>(futures::stream::iter([Ok::<_, std::io::Error>(Bytes::from(vec![0u8; 101]))]), u64::MAX).await;
        assert!(matches!(large, Err(IngestError::Stage(StageError::TooLarge))), "over the size limit");
    }

    #[tokio::test]
    async fn a_failed_commit_settles_the_slot() {
        let e = env();
        let mut ing = begin(&e, Some(10)).unwrap();
        let staged = ing.stage_bytes::<FilesError>(vec![1u8; 10]).await.unwrap();
        // While staged, the bytes count against the user's other uploads.
        let mut other = begin(&e, Some(10)).unwrap();
        assert!(matches!(other.stage_bytes::<FilesError>(vec![2u8; 10]).await, Err(IngestError::Stage(StageError::OverQuota))));
        let r = ing.commit(staged, |_| Err::<(), _>(FilesError::NotFound)).await;
        assert!(r.is_err());
        // `ing` is still alive: its bytes no longer count.
        assert!(other.stage_bytes::<FilesError>(vec![2u8; 10]).await.is_ok());
        drop(ing);
    }

    #[tokio::test]
    async fn the_slot_goes_when_the_ingest_is_dropped() {
        let e = env();
        let mut held: Vec<Ingest> = (0..store::MAX_UPLOADS).map(|_| begin(&e, None).unwrap()).collect();
        assert!(begin(&e, None).is_none(), "at most {} at once", store::MAX_UPLOADS);
        // An early return (a stage error) drops it.
        async fn fails(mut ing: Ingest) -> Result<(), IngestError<FilesError>> {
            ing.stage_bytes(vec![0u8; 101]).await?;
            Ok(())
        }
        assert!(fails(held.pop().unwrap()).await.is_err());
        assert!(begin(&e, None).is_some());
    }
}
