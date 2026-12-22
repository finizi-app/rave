//! The route table: every route's methods, the middleware a request passes
//! on its way there (outermost first), its rate limit and what the demo
//! (DEMO_MODE) makes of it, against `route_table.txt`.
//!
//! Each route is probed through the app's routes with a request that carries
//! a [`Probe`]: the route middleware (CSRF, session, administrator, ...) let
//! it through unchecked and note their names (`routes/probe.rs`). The
//! methods come from the `Allow` header of a 405, the rate limit from
//! repeating the request until a 429 (a fresh router per route, so no bucket
//! is shared). The paths come from the routes' registration
//! (`routes::registry`), the demo's rule from their declarations
//! (`crate::demo::describe`).
//!
//! A route added, removed or guarded differently changes the table: update
//! it with `ROUTE_TABLE_UPDATE=1 cargo test route_table` (with
//! `--all-features`) and check the diff. Lines starting `[feature]` are only
//! in builds with that feature.

use super::*;
use crate::routes::probe::Probe;

const SNAPSHOT: &str = include_str!("route_table.txt");
const SNAPSHOT_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/routes/tests/route_table.txt");

/// Requests to paths no route has: what the fallback does.
const UNMATCHED: &[&str] = &["/api/p-unknown", "/api/files/p-id/p-unknown", "/p-unknown"];

/// Most requests sent to find a rate limit (the widest burst is 60).
const RATE_PROBES: usize = 70;

struct Line {
    feature: Option<String>,
    path: String,
    text: String,
}

fn parse(snapshot: &str) -> Vec<Line> {
    snapshot
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let (feature, rest) = match l.strip_prefix('[') {
                Some(r) => {
                    let (f, rest) = r.split_once("] ").expect("[feature] line");
                    (Some(f.to_string()), rest)
                }
                None => (None, l),
            };
            let path = rest.split(' ').nth(1).expect("method and path").to_string();
            Line { feature, path, text: rest.to_string() }
        })
        .collect()
}

fn enabled(feature: Option<&str>) -> bool {
    match feature {
        None => true,
        Some("matrix") => cfg!(feature = "matrix"),
        Some("stickers") => cfg!(feature = "stickers"),
        Some(other) => panic!("unknown feature {other} in route_table.txt"),
    }
}

/// A request path for a route path: `{name}` and `{*name}` become `p-name`.
fn sample(path: &str) -> String {
    path.split('/')
        .map(|s| match s.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            Some(name) => format!("p-{}", name.trim_start_matches('*')),
            None => s.to_string(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// One probe request: the status and the middleware it passed.
async fn probe(app: &Router, method: &axum::http::Method, uri: &str) -> (StatusCode, axum::http::HeaderMap, Vec<&'static str>) {
    let probe = Probe::default();
    let req = Request::builder().method(method.clone()).uri(uri).extension(probe.clone()).body(Body::empty()).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let passed = probe.0.lock().unwrap().clone();
    (resp.status(), resp.headers().clone(), passed)
}

/// The burst of the rate limit in front of a route, if any.
async fn burst(app: &Router, method: &axum::http::Method, uri: &str) -> Option<usize> {
    for n in 0..RATE_PROBES {
        if probe(app, method, uri).await.0 == StatusCode::TOO_MANY_REQUESTS {
            return Some(n);
        }
    }
    None
}

fn demo_rule(policy: &crate::demo::Policy, method: &axum::http::Method, uri: &str) -> String {
    let segments: Vec<&str> = uri.split('/').filter(|s| !s.is_empty()).collect();
    crate::demo::describe(policy, method, &segments)
}

/// What the routes declare for the demo.
fn policy() -> crate::demo::Policy {
    crate::demo::Policy::new(route_rules(&base_test_config("/tmp", "/tmp/rav-test")))
}

/// A route's lines, probed through the app's routes alone (no services: the
/// handlers a probe reaches fail at their first extractor and do nothing).
async fn lines_for(config: &AppConfig, policy: &crate::demo::Policy, path: &str) -> Vec<String> {
    use axum::http::Method;
    let uri = sample(path);
    let app = app_routes(config).into_parts().0;
    let any = Method::from_bytes(b"PROBE").unwrap();
    let (status, headers, _) = probe(&app, &any, &uri).await;
    let methods: Vec<String> = if status == StatusCode::METHOD_NOT_ALLOWED {
        let allow = headers.get(header::ALLOW).and_then(|v| v.to_str().ok()).unwrap_or_default();
        allow.split(',').map(str::trim).filter(|m| !m.is_empty() && *m != "HEAD").map(str::to_string).collect()
    } else {
        vec!["ANY".to_string()]
    };
    assert!(!methods.is_empty(), "{path}: no methods");
    let mut out = Vec::new();
    for m in methods {
        let method = if m == "ANY" { Method::GET } else { Method::from_bytes(m.as_bytes()).unwrap() };
        let app = app_routes(config).into_parts().0;
        let (_, _, passed) = probe(&app, &method, &uri).await;
        let rate = burst(&app, &method, &uri).await.map_or("-".to_string(), |n| n.to_string());
        let demo = if m == "ANY" {
            format!("{} / changes {}", demo_rule(policy, &Method::GET, &uri), demo_rule(policy, &Method::POST, &uri))
        } else {
            demo_rule(policy, &method, &uri)
        };
        let layers = if passed.is_empty() { "-".to_string() } else { passed.join(" ") };
        out.push(format!("{m} {path} | {layers} | rate {rate} | demo {demo}"));
    }
    out
}

/// Through the whole app: the fallback is `create_router`'s.
async fn unmatched_lines(services: &AppServices, policy: &crate::demo::Policy) -> Vec<String> {
    use axum::http::Method;
    let mut out = Vec::new();
    for path in UNMATCHED {
        for method in [Method::GET, Method::POST] {
            let app = create_router(services.clone());
            let (status, _, passed) = probe(&app, &method, path).await;
            let layers = if passed.is_empty() { "-".to_string() } else { passed.join(" ") };
            out.push(format!("{method} {path} | {layers} | unmatched {} | demo {}", status.as_u16(), demo_rule(policy, &method, path)));
        }
    }
    out
}

/// The paths the router has.
fn registered_paths() -> Vec<String> {
    let mut paths: Vec<String> =
        route_rules(&base_test_config("/tmp", "/tmp/rav-test")).iter().map(|r| r.path().to_string()).collect();
    paths.sort();
    paths.dedup();
    paths
}

#[tokio::test]
async fn route_table() {
    let static_dir = setup_static_dir();
    let services = test_services(static_dir.path().to_str().unwrap());
    let policy = policy();
    let lines = parse(SNAPSHOT);

    let mut observed = Vec::new();
    for path in registered_paths() {
        observed.extend(lines_for(&services.config, &policy, &path).await);
    }
    observed.extend(unmatched_lines(&services, &policy).await);

    if std::env::var("ROUTE_TABLE_UPDATE").is_ok_and(|v| v == "1") {
        // Keep each path's feature, and the lines of features this build lacks.
        let feature_of = |path: &str| lines.iter().find(|l| l.path == path).and_then(|l| l.feature.clone());
        let mut out: Vec<(String, String)> = observed
            .iter()
            .map(|text| {
                let path = text.split(' ').nth(1).unwrap();
                let tagged = match feature_of(path) {
                    Some(f) => format!("[{f}] {text}"),
                    None => text.clone(),
                };
                (path.to_string(), tagged)
            })
            .collect();
        for l in lines.iter().filter(|l| !enabled(l.feature.as_deref())) {
            out.push((l.path.clone(), format!("[{}] {}", l.feature.as_deref().unwrap(), l.text)));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        let header: String = SNAPSHOT.lines().take_while(|l| l.starts_with('#')).map(|l| format!("{l}\n")).collect();
        let body: String = out.into_iter().map(|(_, l)| l + "\n").collect();
        std::fs::write(SNAPSHOT_PATH, format!("{header}{body}")).expect("write route_table.txt");
        return;
    }

    let mut expected: Vec<String> = lines.iter().filter(|l| enabled(l.feature.as_deref())).map(|l| l.text.clone()).collect();
    expected.sort();
    observed.sort();
    let missing: Vec<&String> = expected.iter().filter(|l| !observed.contains(l)).collect();
    let extra: Vec<&String> = observed.iter().filter(|l| !expected.contains(l)).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "the route table differs from route_table.txt (ROUTE_TABLE_UPDATE=1 to rewrite it)\nonly in the file:\n{}\nonly in the router:\n{}",
        missing.iter().map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n"),
        extra.iter().map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n"),
    );
}
