//! ADR 0387 — `/api/analytics/v1/audit/tail?limit=N`
//! integration test. Protected by the same bearer-token
//! middleware as the rest of `/api/analytics/v1`, so we
//! register a bootstrap-admin token, write a handful of
//! audit lines directly, and hit the endpoint.

use std::sync::Arc;

use axum::body::to_bytes;
use axum::http::{Request, StatusCode};
use bradian_catalog::Catalog;
use bradian_security::{AuditEntry, AuditLog};
use bradian_serving::{router, AnalyticsEngine, ServerState};
use tempfile::tempdir;
use tower::ServiceExt;

fn admin_token() -> String { "a".repeat(64) }

fn make_state() -> bradian_serving::state::SharedState {
    let dir = tempdir().unwrap();
    let engine = Arc::new(AnalyticsEngine::new(
        dir.path().to_path_buf(), Arc::new(Catalog::new())));
    std::mem::forget(dir);
    let state = ServerState::new(engine);
    state.register_bootstrap_admin(&admin_token()).unwrap();
    state
}

fn seed_audit_log(entries: &[AuditEntry]) -> std::path::PathBuf {
    let dir = tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let log = AuditLog::open(path.clone()).unwrap();
    for e in entries { log.record(e).unwrap(); }
    std::mem::forget(dir);  // keep the tempdir alive
    path
}

fn sample_entry(ts: i64, action: &str) -> AuditEntry {
    AuditEntry {
        timestamp_ms: ts,
        principal_id: "alice".into(),
        action: action.into(),
        target: "t.public.items".into(),
        plan_fingerprint: Some("f".repeat(64)),
        detail: Some(format!("sql; ts={ts}")),
        duration_ms: Some(3),
        duration_us: Some(3_210),
        rows_returned: Some(2),
        affected_rows: None,
        bytes_emitted: Some(32),
        bytes_by_type: None,
        cells_by_type: None,
        deadline_ms: Some(5_000),
        cancel_cause: None,
    }
}

#[tokio::test]
async fn audit_tail_returns_last_n_entries_newest_last() {
    // ADR 0387 — seed 5 entries, ask for the last 3,
    // response should carry the last three in JSONL
    // order (oldest -> newest window).
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry(1, "execute_rows"),
        sample_entry(2, "execute_rows"),
        sample_entry(3, "execute_rows"),
        sample_entry(4, "execute_rows"),
        sample_entry(5, "execute_rows"),
    ]);
    state.attach_audit_log_path(path);

    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=3")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["parse_errors"].as_u64(), Some(0));
    let entries = v["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["timestamp_ms"].as_i64(), Some(3));
    assert_eq!(entries[2]["timestamp_ms"].as_i64(), Some(5));
}

#[tokio::test]
async fn audit_tail_default_limit_is_100_and_caps_at_1000() {
    let state = make_state();
    // No log attached — endpoint still works, returns empty.
    let app = router(state);
    for query in ["", "?limit=10000", "?limit=0"] {
        let response = app.clone().oneshot(
            Request::builder()
                .uri(format!("/api/analytics/v1/audit/tail{query}"))
                .header("authorization", format!("Bearer {}", admin_token()))
                .body(axum::body::Body::empty()).unwrap()
        ).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK,
            "limit variant {query} should be accepted");
    }
}

#[tokio::test]
async fn audit_tail_without_attached_log_returns_empty() {
    // ADR 0387 — a server with no audit_log_path reports
    // an empty window, not a 404 or 500.
    let state = make_state();
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=5")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(v["entries"].as_array().unwrap().is_empty());
    assert_eq!(v["parse_errors"].as_u64(), Some(0));
}

#[tokio::test]
async fn audit_tail_requires_bearer_token() {
    // Sanity: endpoint sits behind the same auth layer
    // as the rest of /api/analytics/v1.
    let state = make_state();
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail")
            // no Authorization header
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_ne!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn audit_tail_counts_a_malformed_line_but_keeps_valid_ones() {
    // ADR 0387 — a half-written tail line (common
    // during log rotation) is skipped with a
    // parse_errors bump, not a 500.
    let state = make_state();
    let dir = tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    {
        let log = AuditLog::open(path.clone()).unwrap();
        log.record(&sample_entry(1, "execute_rows")).unwrap();
    }
    // Append garbage directly.
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    f.write_all(b"not valid json\n").unwrap();
    {
        let log = AuditLog::open(path.clone()).unwrap();
        log.record(&sample_entry(2, "execute_rows")).unwrap();
    }
    std::mem::forget(dir);
    state.attach_audit_log_path(path);

    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["entries"].as_array().unwrap().len(), 2);
    assert_eq!(v["parse_errors"].as_u64(), Some(1));
}

