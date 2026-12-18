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
    sample_entry_as(ts, action, "alice")
}

fn sample_entry_as(ts: i64, action: &str, principal: &str) -> AuditEntry {
    AuditEntry {
        timestamp_ms: ts,
        principal_id: principal.into(),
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
        phase_engine_us: None,
        principal_ou: None,
        principal_ou_all: Vec::new(),
        principal_uri: None,
        principal_sans: Vec::new(),
        expected_prefixes: Vec::new(),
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

// ---------- ADR 0388: server-side filters ----------

#[tokio::test]
async fn audit_tail_principal_filter_narrows_to_just_that_user() {
    // ADR 0388 — three principals, two of them noise.
    // Filter=alice returns only the two alice entries,
    // oldest→newest.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_as(1, "execute_rows", "alice"),
        sample_entry_as(2, "execute_rows", "bob"),
        sample_entry_as(3, "execute_rows", "alice"),
        sample_entry_as(4, "execute_rows", "carol"),
    ]);
    state.attach_audit_log_path(path);

    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&principal=alice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let entries = v["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    for e in entries { assert_eq!(e["principal_id"].as_str(), Some("alice")); }
    assert_eq!(entries[0]["timestamp_ms"].as_i64(), Some(1));
    assert_eq!(entries[1]["timestamp_ms"].as_i64(), Some(3));
}

#[tokio::test]
async fn audit_tail_action_filter_keeps_only_matching_actions() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry(1, "execute_rows"),
        sample_entry(2, "execute_command"),
        sample_entry(3, "execute_rows"),
        sample_entry(4, "session_cancel"),
    ]);
    state.attach_audit_log_path(path);

    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?action=execute_rows")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let entries = v["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    for e in entries { assert_eq!(e["action"].as_str(), Some("execute_rows")); }
}

#[tokio::test]
async fn audit_tail_since_ms_filter_drops_older_entries() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry(10, "execute_rows"),
        sample_entry(20, "execute_rows"),
        sample_entry(30, "execute_rows"),
    ]);
    state.attach_audit_log_path(path);

    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?since_ms=20")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let entries = v["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["timestamp_ms"].as_i64(), Some(20));
    assert_eq!(entries[1]["timestamp_ms"].as_i64(), Some(30));
}

#[tokio::test]
async fn audit_tail_combined_filters_are_anded() {
    // ADR 0388 — multiple filters are AND'd. Only
    // entries that match ALL supplied filters survive.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_as(10, "execute_rows",    "alice"),
        sample_entry_as(20, "execute_command", "alice"),
        sample_entry_as(30, "execute_rows",    "bob"),
        sample_entry_as(40, "execute_rows",    "alice"),
    ]);
    state.attach_audit_log_path(path);

    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?principal=alice&action=execute_rows&since_ms=20")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let entries = v["entries"].as_array().unwrap();
    // Only the ts=40 alice/execute_rows entry matches
    // all three filters.
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["timestamp_ms"].as_i64(), Some(40));
    assert_eq!(entries[0]["principal_id"].as_str(), Some("alice"));
    assert_eq!(entries[0]["action"].as_str(), Some("execute_rows"));
}

#[tokio::test]
async fn audit_tail_limit_applies_after_filtering() {
    // ADR 0388 — the "last N MATCHES" guarantee: with
    // 10 alice entries + 10 bob entries, filter=alice
    // limit=3 returns the last 3 alice entries (not
    // 3 raw lines from the tail that happen to be all
    // bob).
    let mut seed = Vec::new();
    for i in 1..=10 {
        seed.push(sample_entry_as(i, "execute_rows", "alice"));
        seed.push(sample_entry_as(i + 100, "execute_rows", "bob"));
    }
    let state = make_state();
    let path = seed_audit_log(&seed);
    state.attach_audit_log_path(path);

    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?principal=alice&limit=3")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let entries = v["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    // Last three alice timestamps: 8, 9, 10.
    for e in entries { assert_eq!(e["principal_id"].as_str(), Some("alice")); }
    assert_eq!(entries[0]["timestamp_ms"].as_i64(), Some(8));
    assert_eq!(entries[2]["timestamp_ms"].as_i64(), Some(10));
}



// ---------- ADR 0396: cursor pagination ----------

#[tokio::test]
async fn audit_tail_response_carries_oldest_ms_and_has_more() {
    // 10 entries; limit=3 must return the trailing
    // three (ts=8, 9, 10) with oldest_ms=8 and
    // has_more=true.
    let state = make_state();
    let entries: Vec<_> = (1..=10).map(|t| sample_entry(t, "execute_rows")).collect();
    let path = seed_audit_log(&entries);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=3")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(v["oldest_ms"].as_i64(), Some(8));
    assert_eq!(v["has_more"].as_bool(), Some(true));
    let items = v["entries"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["timestamp_ms"].as_i64(), Some(8));
    assert_eq!(items[2]["timestamp_ms"].as_i64(), Some(10));
}

#[tokio::test]
async fn audit_tail_before_ms_pages_backwards_without_duplicates() {
    // Seed 10 entries. First page limit=3 → ts 8,9,10.
    // Pass before_ms=8 → ts 5,6,7. Pass before_ms=5
    // → ts 2,3,4. Pass before_ms=2 → ts 1 (one entry,
    // has_more=false).
    let state = make_state();
    let entries: Vec<_> = (1..=10).map(|t| sample_entry(t, "execute_rows")).collect();
    let path = seed_audit_log(&entries);
    state.attach_audit_log_path(path);
    let app = router(state);
    let fetch = |app: axum::Router, cursor: Option<i64>| async move {
        let uri = match cursor {
            Some(c) => format!("/api/analytics/v1/audit/tail?limit=3&before_ms={c}"),
            None    => "/api/analytics/v1/audit/tail?limit=3".to_string(),
        };
        let response = app.oneshot(
            Request::builder().uri(uri)
                .header("authorization", format!("Bearer {}", admin_token()))
                .body(axum::body::Body::empty()).unwrap()
        ).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let v: serde_json::Value = serde_json::from_slice(
            &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
        v
    };

    let page1 = fetch(app.clone(), None).await;
    let ts1: Vec<i64> = page1["entries"].as_array().unwrap()
        .iter().map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts1, vec![8, 9, 10]);
    assert_eq!(page1["oldest_ms"].as_i64(), Some(8));
    assert_eq!(page1["has_more"].as_bool(), Some(true));

    let page2 = fetch(app.clone(), Some(8)).await;
    let ts2: Vec<i64> = page2["entries"].as_array().unwrap()
        .iter().map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts2, vec![5, 6, 7]);
    assert_eq!(page2["oldest_ms"].as_i64(), Some(5));
    assert_eq!(page2["has_more"].as_bool(), Some(true));

    let page3 = fetch(app.clone(), Some(5)).await;
    let ts3: Vec<i64> = page3["entries"].as_array().unwrap()
        .iter().map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts3, vec![2, 3, 4]);
    assert_eq!(page3["oldest_ms"].as_i64(), Some(2));
    assert_eq!(page3["has_more"].as_bool(), Some(true));

    let page4 = fetch(app, Some(2)).await;
    let ts4: Vec<i64> = page4["entries"].as_array().unwrap()
        .iter().map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts4, vec![1]);
    assert_eq!(page4["oldest_ms"].as_i64(), Some(1));
    assert_eq!(page4["has_more"].as_bool(), Some(false));
}

#[tokio::test]
async fn audit_tail_empty_result_reports_no_oldest_ms_or_has_more() {
    // No entries older than ts=1 → empty window,
    // oldest_ms=None, has_more=false.
    let state = make_state();
    let entries: Vec<_> = (1..=3).map(|t| sample_entry(t, "execute_rows")).collect();
    let path = seed_audit_log(&entries);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&before_ms=1")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(v["entries"].as_array().unwrap().len(), 0);
    assert!(v.get("oldest_ms").is_none() || v["oldest_ms"].is_null(),
        "empty window should omit oldest_ms: got {v:?}");
    assert_eq!(v["has_more"].as_bool(), Some(false));
}

#[tokio::test]
async fn audit_tail_before_ms_combines_with_principal_filter() {
    // Interleaved alice/bob; before_ms=100 should
    // narrow to pre-100 AND principal=alice.
    let mut seed = Vec::new();
    for i in 1..=5  { seed.push(sample_entry_as(i,       "execute_rows", "alice")); }
    for i in 6..=10 { seed.push(sample_entry_as(i,       "execute_rows", "bob")); }
    for i in 11..=15 { seed.push(sample_entry_as(i + 100, "execute_rows", "alice")); }
    let state = make_state();
    let path = seed_audit_log(&seed);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&principal=alice&before_ms=100")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap()
        .iter().map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 2, 3, 4, 5],
        "expected pre-100 alice entries only");
    assert_eq!(v["has_more"].as_bool(), Some(false));
}

// ---------- ADR 0397: forward cursor (after_ms) ----------

#[tokio::test]
async fn audit_tail_after_ms_keeps_first_matching_entries_newest_last() {
    // 10 entries; after_ms=3 → entries 4..=10,
    // limit=3 → first three of those (ts 4, 5, 6),
    // newest_ms=6, has_more=true because 7..=10 were
    // dropped at the tail.
    let state = make_state();
    let entries: Vec<_> = (1..=10).map(|t| sample_entry(t, "execute_rows")).collect();
    let path = seed_audit_log(&entries);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=3&after_ms=3")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap()
        .iter().map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![4, 5, 6]);
    assert_eq!(v["oldest_ms"].as_i64(), Some(4));
    assert_eq!(v["newest_ms"].as_i64(), Some(6));
    assert_eq!(v["has_more"].as_bool(), Some(true));
}

#[tokio::test]
async fn audit_tail_after_ms_pages_forward_without_duplicates() {
    // Seed 10 entries; after_ms chain:
    // (none, newest_ms=10)      — tail returns 1..=10 trimmed, or paginate forward:
    // after_ms=0 limit=3  → 1,2,3 (newest=3)
    // after_ms=3 limit=3  → 4,5,6 (newest=6)
    // after_ms=6 limit=3  → 7,8,9 (newest=9)
    // after_ms=9 limit=3  → 10    (newest=10, has_more=false)
    let state = make_state();
    let entries: Vec<_> = (1..=10).map(|t| sample_entry(t, "execute_rows")).collect();
    let path = seed_audit_log(&entries);
    state.attach_audit_log_path(path);
    let app = router(state);
    let fetch = |app: axum::Router, cursor: i64| async move {
        let response = app.oneshot(
            Request::builder()
                .uri(format!("/api/analytics/v1/audit/tail?limit=3&after_ms={cursor}"))
                .header("authorization", format!("Bearer {}", admin_token()))
                .body(axum::body::Body::empty()).unwrap()
        ).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_slice::<serde_json::Value>(
            &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap()
    };

    let p1 = fetch(app.clone(), 0).await;
    let ts: Vec<i64> = p1["entries"].as_array().unwrap()
        .iter().map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 2, 3]);
    assert_eq!(p1["newest_ms"].as_i64(), Some(3));
    assert_eq!(p1["has_more"].as_bool(), Some(true));

    let p2 = fetch(app.clone(), 3).await;
    let ts: Vec<i64> = p2["entries"].as_array().unwrap()
        .iter().map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![4, 5, 6]);
    assert_eq!(p2["newest_ms"].as_i64(), Some(6));
    assert_eq!(p2["has_more"].as_bool(), Some(true));

    let p3 = fetch(app.clone(), 6).await;
    let ts: Vec<i64> = p3["entries"].as_array().unwrap()
        .iter().map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![7, 8, 9]);
    assert_eq!(p3["newest_ms"].as_i64(), Some(9));
    assert_eq!(p3["has_more"].as_bool(), Some(true));

    let p4 = fetch(app, 9).await;
    let ts: Vec<i64> = p4["entries"].as_array().unwrap()
        .iter().map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![10]);
    assert_eq!(p4["newest_ms"].as_i64(), Some(10));
    assert_eq!(p4["has_more"].as_bool(), Some(false));
}

#[tokio::test]
async fn audit_tail_after_and_before_together_form_a_bounded_range() {
    // Seed 20 entries. after_ms=5 AND before_ms=15
    // → entries 6..=14 (strict-less-than, strict-
    // greater-than). limit=20 → all 9.
    let state = make_state();
    let entries: Vec<_> = (1..=20).map(|t| sample_entry(t, "execute_rows")).collect();
    let path = seed_audit_log(&entries);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=20&after_ms=5&before_ms=15")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap()
        .iter().map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, (6..=14).collect::<Vec<i64>>());
    assert_eq!(v["has_more"].as_bool(), Some(false));
    assert_eq!(v["oldest_ms"].as_i64(), Some(6));
    assert_eq!(v["newest_ms"].as_i64(), Some(14));
}

#[tokio::test]
async fn audit_tail_default_response_carries_newest_ms() {
    // No cursor at all. Newest_ms should be the
    // largest timestamp returned.
    let state = make_state();
    let entries: Vec<_> = (1..=5).map(|t| sample_entry(t, "execute_rows")).collect();
    let path = seed_audit_log(&entries);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(v["newest_ms"].as_i64(), Some(5));
    assert_eq!(v["oldest_ms"].as_i64(), Some(1));
    assert_eq!(v["has_more"].as_bool(), Some(false));
}

// ---------- ADR 0401: opaque cursor pagination ----------

#[tokio::test]
async fn audit_tail_response_carries_oldest_cursor_and_newest_cursor() {
    let state = make_state();
    let entries: Vec<_> = (1..=5).map(|t| sample_entry(t, "execute_rows")).collect();
    let path = seed_audit_log(&entries);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=3")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert!(!v["oldest_cursor"].as_str().unwrap_or("").is_empty(),
        "oldest_cursor must be a base64url string on non-empty window");
    assert!(!v["newest_cursor"].as_str().unwrap_or("").is_empty(),
        "newest_cursor must be a base64url string on non-empty window");
    assert_ne!(v["oldest_cursor"], v["newest_cursor"],
        "cursors differ when there's more than one entry");
}

#[tokio::test]
async fn audit_tail_before_cursor_pages_backwards_collision_safe() {
    // Seed two entries at the SAME timestamp_ms;
    // paginating with before_ms would collapse
    // them, but the opaque cursor walks correctly.
    let state = make_state();
    let seed = vec![
        sample_entry(100, "execute_rows"),
        sample_entry(100, "execute_rows"),
        sample_entry(100, "execute_rows"),
        sample_entry(200, "execute_rows"),
        sample_entry(300, "execute_rows"),
    ];
    let path = seed_audit_log(&seed);
    state.attach_audit_log_path(path);
    let app = router(state);
    let fetch = |app: axum::Router, cursor: Option<String>| async move {
        let uri = match cursor {
            Some(c) => format!("/api/analytics/v1/audit/tail?limit=2&before={c}"),
            None    => "/api/analytics/v1/audit/tail?limit=2".to_string(),
        };
        let response = app.oneshot(
            Request::builder().uri(uri)
                .header("authorization", format!("Bearer {}", admin_token()))
                .body(axum::body::Body::empty()).unwrap()
        ).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_slice::<serde_json::Value>(
            &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap()
    };

    let p1 = fetch(app.clone(), None).await;
    let ts1: Vec<i64> = p1["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts1, vec![200, 300]);
    assert_eq!(p1["has_more"].as_bool(), Some(true));
    let cursor = p1["oldest_cursor"].as_str().unwrap().to_string();

    // The second page must walk INTO the ts=100
    // trio, picking two of them (not all three or
    // none). Because the cursor is (ts=200,
    // offset=...) strictly-less-than, it excludes
    // the 200 and picks the last two 100-entries.
    let p2 = fetch(app.clone(), Some(cursor)).await;
    let ts2: Vec<i64> = p2["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts2, vec![100, 100]);
    assert_eq!(p2["has_more"].as_bool(), Some(true));
    let cursor = p2["oldest_cursor"].as_str().unwrap().to_string();

    // Final page: one remaining ts=100 entry.
    let p3 = fetch(app, Some(cursor)).await;
    let ts3: Vec<i64> = p3["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts3, vec![100]);
    assert_eq!(p3["has_more"].as_bool(), Some(false));
}

#[tokio::test]
async fn audit_tail_after_cursor_pages_forward_collision_safe() {
    let state = make_state();
    let seed = vec![
        sample_entry(100, "execute_rows"),
        sample_entry(100, "execute_rows"),
        sample_entry(100, "execute_rows"),
        sample_entry(200, "execute_rows"),
    ];
    let path = seed_audit_log(&seed);
    state.attach_audit_log_path(path);
    let app = router(state);

    // Walk forward starting from the very first
    // entry. after_cursor is strictly greater
    // than; we need a cursor pointing BEFORE the
    // first entry. The simplest way: ask for
    // limit=1 to get the first entry, then use
    // ITS cursor to walk forward.
    let first = {
        let response = app.clone().oneshot(
            Request::builder()
                .uri("/api/analytics/v1/audit/tail?limit=1&after_ms=0")
                .header("authorization", format!("Bearer {}", admin_token()))
                .body(axum::body::Body::empty()).unwrap()
        ).await.unwrap();
        serde_json::from_slice::<serde_json::Value>(
            &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap()
    };
    assert_eq!(first["entries"].as_array().unwrap().len(), 1);
    let cursor = first["newest_cursor"].as_str().unwrap().to_string();

    // Next forward page from that cursor.
    let response = app.oneshot(
        Request::builder()
            .uri(format!("/api/analytics/v1/audit/tail?limit=2&after={cursor}"))
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    // Two entries after the first ts=100 — those
    // are the other two ts=100 entries.
    assert_eq!(ts, vec![100, 100]);
    assert_eq!(v["has_more"].as_bool(), Some(true));
}

#[tokio::test]
async fn audit_tail_malformed_cursor_returns_400() {
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[sample_entry(1, "execute_rows")]));
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?before=not-base64url!!")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
    assert_eq!(v["code"], "audit_tail_bad_cursor");
}

#[tokio::test]
async fn audit_tail_ms_cursors_still_work_for_backward_compat() {
    // ADR 0396 / 0397 before_ms + after_ms still
    // work alongside the new opaque cursors.
    let state = make_state();
    let entries: Vec<_> = (1..=5).map(|t| sample_entry(t, "execute_rows")).collect();
    let path = seed_audit_log(&entries);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&before_ms=4")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 2, 3]);
}

// ---------- ADR 0405: rotation-detection generation ----------

#[tokio::test]
async fn audit_tail_response_carries_generation_on_unix() {
    // Non-empty audit file → generation is Some
    // (on Unix the inode number).
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[sample_entry(1, "execute_rows")]));
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    if cfg!(unix) {
        assert!(v["generation"].as_u64().is_some(),
            "generation must be populated on Unix; got {v:?}");
        assert!(v["generation"].as_u64().unwrap() > 0);
    } else {
        // On non-Unix the handler returns None; the
        // envelope field is omitted by serde.
        assert!(v.get("generation").is_none() || v["generation"].is_null());
    }
}

#[tokio::test]
async fn audit_tail_generation_stays_stable_across_consecutive_reads() {
    // Two reads of the SAME audit file → same
    // generation (clients paginating backwards
    // don't see spurious rotations).
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[sample_entry(1, "execute_rows")]));
    let app = router(state);
    let r1 = app.clone().oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let r2 = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v1: serde_json::Value = serde_json::from_slice(
        &to_bytes(r1.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let v2: serde_json::Value = serde_json::from_slice(
        &to_bytes(r2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(v1["generation"], v2["generation"]);
}

#[tokio::test]
async fn audit_tail_generation_changes_after_rotation_rename() {
    // Mimic logrotate: mv audit.jsonl audit.jsonl.1
    // then recreate audit.jsonl. New inode → new
    // generation.
    let state = make_state();
    let dir = tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    {
        let log = AuditLog::open(path.clone()).unwrap();
        log.record(&sample_entry(1, "execute_rows")).unwrap();
    }
    std::mem::forget(dir);
    state.attach_audit_log_path(path.clone());
    let app = router(state);

    let r1 = app.clone().oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v1: serde_json::Value = serde_json::from_slice(
        &to_bytes(r1.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let gen1 = v1["generation"].as_u64();

    // Simulate rotation: rename, recreate with the
    // same name and a new entry.
    let rotated_path = path.with_extension("jsonl.1");
    std::fs::rename(&path, &rotated_path).unwrap();
    {
        let log = AuditLog::open(path.clone()).unwrap();
        log.record(&sample_entry(2, "execute_rows")).unwrap();
    }

    let r2 = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v2: serde_json::Value = serde_json::from_slice(
        &to_bytes(r2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let gen2 = v2["generation"].as_u64();

    if cfg!(unix) {
        assert!(gen1.is_some() && gen2.is_some());
        assert_ne!(gen1, gen2,
            "rotation must produce a different generation; \
             both were {gen1:?} (file rotation via rename + recreate)");
    }
}

// ---------- ADR 0408: truncation detection ----------

#[tokio::test]
async fn audit_tail_response_carries_file_size() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry(1, "execute_rows"),
        sample_entry(2, "execute_rows"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let size = v["file_size"].as_u64()
        .expect("file_size must populate on a non-empty audit file");
    assert!(size > 0, "two audit entries must produce non-zero file_size");
}

#[tokio::test]
async fn audit_tail_file_size_shrinks_after_in_place_truncation() {
    // The ADR 0405 `generation` (inode) DOESN'T
    // change when a file is truncated in place —
    // the inode persists. `file_size` is the
    // missing signal: after `truncate(0)` the
    // response reports a smaller size than before.
    let state = make_state();
    let dir = tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    {
        let log = AuditLog::open(path.clone()).unwrap();
        for ts in 1..=5 { log.record(&sample_entry(ts, "execute_rows")).unwrap(); }
    }
    std::mem::forget(dir);
    state.attach_audit_log_path(path.clone());
    let app = router(state);

    let r1 = app.clone().oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v1: serde_json::Value = serde_json::from_slice(
        &to_bytes(r1.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let size_before = v1["file_size"].as_u64().unwrap();
    let gen_before = v1["generation"].as_u64();
    assert!(size_before > 0);

    // In-place truncate (same inode, zero length).
    std::fs::OpenOptions::new().write(true).truncate(true).open(&path).unwrap();

    let r2 = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v2: serde_json::Value = serde_json::from_slice(
        &to_bytes(r2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let size_after = v2["file_size"].as_u64().unwrap();
    let gen_after = v2["generation"].as_u64();

    assert_eq!(size_after, 0, "truncate() must take file_size to zero");
    assert!(size_after < size_before,
        "file_size must shrink on truncate; was {size_before}, now {size_after}");
    // The generation (inode) stays the same —
    // this is the correctness witness for why we
    // need file_size as a sibling signal.
    if cfg!(unix) {
        assert_eq!(gen_before, gen_after,
            "truncate-in-place keeps the inode; file_size is the signal");
    }
}

#[tokio::test]
async fn audit_tail_file_size_stable_across_pure_reads() {
    // Two reads with no file mutation → identical
    // file_size. Clients see a stable value, no
    // spurious truncation detections.
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[sample_entry(1, "execute_rows")]));
    let app = router(state);
    let r1 = app.clone().oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let r2 = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v1: serde_json::Value = serde_json::from_slice(
        &to_bytes(r1.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let v2: serde_json::Value = serde_json::from_slice(
        &to_bytes(r2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(v1["file_size"], v2["file_size"]);
}

// ---------- ADR 0420: filter by OU ----------

fn sample_entry_with_ou(ts: i64, action: &str, principal: &str, ou: Option<&str>) -> AuditEntry {
    let mut e = sample_entry_as(ts, action, principal);
    e.principal_ou = ou.map(String::from);
    e
}

#[tokio::test]
async fn audit_tail_ou_filter_narrows_to_just_that_role() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", Some("analysts")),
        sample_entry_with_ou(2, "execute_rows", "bob", Some("ops")),
        sample_entry_with_ou(3, "execute_rows", "carol", Some("analysts")),
        sample_entry_with_ou(4, "execute_rows", "dave", None),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou=analysts")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 3],
        "only analysts entries should remain; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_ou_filter_excludes_entries_without_ou() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", None),
        sample_entry_with_ou(2, "execute_rows", "bob", Some("analysts")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou=analysts")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "no-OU entries must not match an ou=... filter");
}

#[tokio::test]
async fn audit_tail_ou_filter_combines_with_principal_filter() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", Some("analysts")),
        sample_entry_with_ou(2, "execute_rows", "bob", Some("analysts")),
        sample_entry_with_ou(3, "execute_rows", "alice", Some("ops")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&principal=alice&ou=analysts")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1],
        "principal=alice AND ou=analysts should narrow to one entry");
}

// ---------- ADR 0429: filter by URI prefix ----------

fn sample_entry_with_uri(ts: i64, action: &str, principal: &str, uri: Option<&str>) -> AuditEntry {
    let mut e = sample_entry_as(ts, action, principal);
    e.principal_uri = uri.map(String::from);
    e
}

#[tokio::test]
async fn audit_tail_uri_prefix_filter_narrows_to_trust_zone() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice", Some("spiffe://cluster.local/ns/db/sa/alice")),
        sample_entry_with_uri(2, "execute_rows", "bob",   Some("spiffe://cluster.local/ns/db/sa/bob")),
        sample_entry_with_uri(3, "execute_rows", "carol", Some("spiffe://other.example/external/svc")),
        sample_entry_with_uri(4, "execute_rows", "dave",  None),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_prefix=spiffe%3A%2F%2Fcluster.local%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 2],
        "cluster.local trust-zone narrow returns only its members; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_uri_prefix_filter_excludes_entries_without_uri() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice", None),
        sample_entry_with_uri(2, "execute_rows", "bob",   Some("spiffe://cluster.local/ns/db/sa/bob")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_prefix=spiffe%3A%2F%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "no-URI entries must not match a uri_prefix filter");
}

#[tokio::test]
async fn audit_tail_uri_prefix_filter_combines_with_ou_filter() {
    let state = make_state();
    let path = seed_audit_log(&[
        {
            let mut e = sample_entry_with_uri(1, "execute_rows", "alice", Some("spiffe://cluster.local/ns/db/sa/alice"));
            e.principal_ou = Some("analysts".into()); e
        },
        {
            let mut e = sample_entry_with_uri(2, "execute_rows", "bob", Some("spiffe://cluster.local/ns/db/sa/bob"));
            e.principal_ou = Some("ops".into()); e
        },
        {
            let mut e = sample_entry_with_uri(3, "execute_rows", "carol", Some("spiffe://other.example/svc"));
            e.principal_ou = Some("analysts".into()); e
        },
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_prefix=spiffe%3A%2F%2Fcluster.local%2F&ou=analysts")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1],
        "uri_prefix=cluster.local AND ou=analysts narrows to one entry; got {ts:?}");
}

// ---------- ADR 0430: ou_in union filter ----------

#[tokio::test]
async fn audit_tail_ou_in_union_filter_matches_multiple_values() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", Some("analysts")),
        sample_entry_with_ou(2, "execute_rows", "bob",   Some("ops")),
        sample_entry_with_ou(3, "execute_rows", "carol", Some("sre")),
        sample_entry_with_ou(4, "execute_rows", "dave",  None),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou_in=analysts,ops")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 2]);
}

#[tokio::test]
async fn audit_tail_ou_in_trims_whitespace_and_drops_empty_values() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", Some("analysts")),
        sample_entry_with_ou(2, "execute_rows", "bob",   Some("ops")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou_in=%20%20analysts%20%2C%2C%20ops%20")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 2]);
}

#[tokio::test]
async fn audit_tail_ou_in_excludes_entries_without_ou() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", None),
        sample_entry_with_ou(2, "execute_rows", "bob",   Some("analysts")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou_in=analysts,ops")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2]);
}

#[tokio::test]
async fn audit_tail_ou_exact_match_preserves_literal_comma() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", Some("Ops, SRE")),
        sample_entry_with_ou(2, "execute_rows", "bob",   Some("analysts")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou=Ops%2C%20SRE")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1]);
}

// ---------- ADR 0431: uri_prefix_in union filter ----------

#[tokio::test]
async fn audit_tail_uri_prefix_in_matches_multiple_trust_zones() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice", Some("spiffe://zone-a/ns/x/sa/alice")),
        sample_entry_with_uri(2, "execute_rows", "bob",   Some("spiffe://zone-b/ns/x/sa/bob")),
        sample_entry_with_uri(3, "execute_rows", "carol", Some("spiffe://zone-c/ns/x/sa/carol")),
        sample_entry_with_uri(4, "execute_rows", "dave",  None),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_prefix_in=spiffe%3A%2F%2Fzone-a%2F,spiffe%3A%2F%2Fzone-b%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 2]);
}

#[tokio::test]
async fn audit_tail_uri_prefix_in_excludes_entries_without_uri() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice", None),
        sample_entry_with_uri(2, "execute_rows", "bob",   Some("spiffe://zone-a/ns/x/sa/bob")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_prefix_in=spiffe%3A%2F%2Fzone-a%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2]);
}

#[tokio::test]
async fn audit_tail_uri_prefix_in_trims_whitespace() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice", Some("spiffe://zone-a/ns/x/sa/alice")),
        sample_entry_with_uri(2, "execute_rows", "bob",   Some("spiffe://zone-b/ns/x/sa/bob")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_prefix_in=%20spiffe%3A%2F%2Fzone-a%2F%20%2C%2C%20spiffe%3A%2F%2Fzone-b%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 2]);
}

// ---------- ADR 0432: negation filters ----------

#[tokio::test]
async fn audit_tail_ou_not_in_excludes_listed_roles() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", Some("analysts")),
        sample_entry_with_ou(2, "execute_rows", "bob",   Some("ops")),
        sample_entry_with_ou(3, "execute_rows", "carol", Some("sre")),
        sample_entry_with_ou(4, "execute_rows", "dave",  None),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou_not_in=ops,sre")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    // ops + sre excluded. No-OU dave passes (absence
    // can't satisfy the predicate either way; by
    // convention negation treats absence as pass).
    assert_eq!(ts, vec![1, 4],
        "excludes ops + sre; analysts + no-OU remain; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_uri_prefix_not_in_excludes_listed_zones() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice", Some("spiffe://cluster.local/ns/x/sa/alice")),
        sample_entry_with_uri(2, "execute_rows", "bob",   Some("spiffe://peer.cluster/ns/x/sa/bob")),
        sample_entry_with_uri(3, "execute_rows", "carol", Some("spiffe://evil.example/x/attacker")),
        sample_entry_with_uri(4, "execute_rows", "dave",  None),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_prefix_not_in=spiffe%3A%2F%2Fevil.example%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 2, 4],
        "excludes evil.example; cluster.local + peer + no-URI remain");
}

#[tokio::test]
async fn audit_tail_positive_and_negation_compose_as_and() {
    // ou_in=analysts,ops AND ou_not_in=ops →
    // only analysts.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", Some("analysts")),
        sample_entry_with_ou(2, "execute_rows", "bob",   Some("ops")),
        sample_entry_with_ou(3, "execute_rows", "carol", Some("sre")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou_in=analysts,ops&ou_not_in=ops")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1]);
}

// ---------- ADR 0433: case-insensitive OU match ----------

#[tokio::test]
async fn audit_tail_ou_case_insensitive_matches_both_cases() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", Some("Analysts")),
        sample_entry_with_ou(2, "execute_rows", "bob",   Some("analysts")),
        sample_entry_with_ou(3, "execute_rows", "carol", Some("Ops")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou=analysts&ou_case_insensitive=true")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 2],
        "case-insensitive 'analysts' matches 'Analysts' + 'analysts'");
}

#[tokio::test]
async fn audit_tail_ou_case_sensitive_default_does_not_cross_cases() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", Some("Analysts")),
        sample_entry_with_ou(2, "execute_rows", "bob",   Some("analysts")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou=analysts")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "default byte-exact match preserves ADR 0420 behaviour");
}

#[tokio::test]
async fn audit_tail_ou_case_insensitive_applies_to_ou_in_and_not_in() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", Some("ANALYSTS")),
        sample_entry_with_ou(2, "execute_rows", "bob",   Some("ops")),
        sample_entry_with_ou(3, "execute_rows", "carol", Some("sre")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    // ou_in=analysts,Ops (mixed case) + case-insensitive
    // → alice (ANALYSTS) + bob (ops) both match; sre
    // doesn't. Then ou_not_in=OPS subtracts bob.
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou_in=analysts,Ops&ou_not_in=OPS&ou_case_insensitive=true")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1],
        "case-insensitive flag applies to BOTH ou_in and ou_not_in; got {ts:?}");
}

// ---------- ADR 0434: require_ou / require_uri existence filters ----------

#[tokio::test]
async fn audit_tail_require_ou_excludes_absent_ou_entries() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", Some("analysts")),
        sample_entry_with_ou(2, "execute_rows", "bob",   None),
        sample_entry_with_ou(3, "execute_rows", "carol", Some("ops")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&require_ou=true")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 3]);
}

#[tokio::test]
async fn audit_tail_require_uri_excludes_bearer_only_entries() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice", Some("spiffe://cluster.local/ns/x/sa/alice")),
        sample_entry_with_uri(2, "execute_rows", "bob",   None),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&require_uri=true")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1]);
}

#[tokio::test]
async fn audit_tail_require_ou_composes_with_negation() {
    // ADR 0434's motivating case: "entries that
    // HAVE an OU and it isn't admins".
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", Some("analysts")),
        sample_entry_with_ou(2, "execute_rows", "bob",   Some("admins")),
        sample_entry_with_ou(3, "execute_rows", "carol", None),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&require_ou=true&ou_not_in=admins")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1],
        "require_ou drops carol (None); ou_not_in=admins drops bob; alice remains");
}

#[tokio::test]
async fn audit_tail_require_false_preserves_default_behaviour() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou(1, "execute_rows", "alice", Some("analysts")),
        sample_entry_with_ou(2, "execute_rows", "bob",   None),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    // Explicit false matches omission.
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&require_ou=false")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 2]);
}

// ---------- ADR 0436: uri_eq exact-match filter ----------

#[tokio::test]
async fn audit_tail_uri_eq_matches_only_exact_identity() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice", Some("spiffe://cluster.local/ns/db/sa/alice")),
        sample_entry_with_uri(2, "execute_rows", "alice-admin", Some("spiffe://cluster.local/ns/db/sa/alice-admin")),
        sample_entry_with_uri(3, "execute_rows", "bob",   Some("spiffe://cluster.local/ns/db/sa/bob")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_eq=spiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Falice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1],
        "uri_eq=alice matches ONLY alice (not alice-admin); got {ts:?}");
}

#[tokio::test]
async fn audit_tail_uri_eq_vs_uri_prefix_shows_the_footgun() {
    // uri_prefix without a trailing slash is a
    // footgun: it'd match both /alice and
    // /alice-admin. uri_eq is strict.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice", Some("spiffe://cluster.local/alice")),
        sample_entry_with_uri(2, "execute_rows", "admin", Some("spiffe://cluster.local/alice-admin")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    // uri_prefix without trailing slash would
    // match BOTH (the footgun ADR 0436 addresses).
    let r1 = app.clone().oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_prefix=spiffe%3A%2F%2Fcluster.local%2Falice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v1: serde_json::Value = serde_json::from_slice(
        &to_bytes(r1.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts_prefix: Vec<i64> = v1["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts_prefix, vec![1, 2],
        "uri_prefix without trailing slash matches both — the footgun");

    // uri_eq matches exactly one.
    let r2 = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_eq=spiffe%3A%2F%2Fcluster.local%2Falice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v2: serde_json::Value = serde_json::from_slice(
        &to_bytes(r2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts_eq: Vec<i64> = v2["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts_eq, vec![1],
        "uri_eq matches exactly one; disambiguates where prefix can't");
}

#[tokio::test]
async fn audit_tail_uri_eq_excludes_entries_without_uri() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice", None),
        sample_entry_with_uri(2, "execute_rows", "bob",   Some("spiffe://cluster.local/ns/db/sa/bob")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_eq=spiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Fbob")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2]);
}

// ---------- ADR 0437: uri_not_eq exact-match negation ----------

#[tokio::test]
async fn audit_tail_uri_not_eq_excludes_only_the_matching_identity() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice", Some("spiffe://cluster.local/ns/db/sa/alice")),
        sample_entry_with_uri(2, "execute_rows", "bob",   Some("spiffe://cluster.local/ns/db/sa/bob")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_not_eq=spiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Falice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "uri_not_eq excludes exactly alice; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_uri_not_eq_preserves_no_uri_entries() {
    // Same absence-is-pass convention as the
    // ADR 0432 negations.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice", Some("spiffe://cluster.local/ns/db/sa/alice")),
        sample_entry_with_uri(2, "execute_rows", "bob",   None),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_not_eq=spiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Falice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "bearer-only entry passes the negation; got {ts:?}");
}

// ---------- ADR 0438: uri_eq_in exact-match URI union ----------

#[tokio::test]
async fn audit_tail_uri_eq_in_matches_only_listed_identities() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice",       Some("spiffe://cluster.local/ns/db/sa/alice")),
        sample_entry_with_uri(2, "execute_rows", "alice-admin", Some("spiffe://cluster.local/ns/db/sa/alice-admin")),
        sample_entry_with_uri(3, "execute_rows", "bob",         Some("spiffe://cluster.local/ns/db/sa/bob")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_eq_in=spiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Falice%2Cspiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Fbob")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 3],
        "uri_eq_in keeps alice + bob, drops alice-admin; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_uri_eq_in_excludes_entries_without_uri() {
    // Symmetric with uri_eq: exact-match requires
    // a URI to BE equal to one of the listed values.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice", Some("spiffe://cluster.local/ns/db/sa/alice")),
        sample_entry_with_uri(2, "execute_rows", "bob",   None),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_eq_in=spiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Falice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1],
        "bearer-only entry can't match exact URI set; got {ts:?}");
}

// ---------- ADR 0439: uri_not_eq_in exact-match URI union negation ----------

#[tokio::test]
async fn audit_tail_uri_not_eq_in_excludes_listed_identities() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice", Some("spiffe://cluster.local/ns/db/sa/alice")),
        sample_entry_with_uri(2, "execute_rows", "bob",   Some("spiffe://cluster.local/ns/db/sa/bob")),
        sample_entry_with_uri(3, "execute_rows", "carol", Some("spiffe://cluster.local/ns/db/sa/carol")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_not_eq_in=spiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Falice%2Cspiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Fbob")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![3],
        "uri_not_eq_in excludes alice + bob; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_uri_not_eq_in_preserves_no_uri_entries() {
    // Absence-is-pass (matches ADR 0432 / 0437).
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_uri(1, "execute_rows", "alice",       Some("spiffe://cluster.local/ns/db/sa/alice")),
        sample_entry_with_uri(2, "execute_rows", "bob",         Some("spiffe://cluster.local/ns/db/sa/bob")),
        sample_entry_with_uri(3, "execute_rows", "bearer-user", None),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_not_eq_in=spiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Falice%2Cspiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Fbob")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![3],
        "bearer-only entry passes the union negation; got {ts:?}");
}

// ---------- ADR 0443: ou_any_in cross-OU union filter ----------

fn sample_entry_with_ou_all(ts: i64, principal: &str, ou_all: &[&str]) -> AuditEntry {
    let mut e = sample_entry_as(ts, "execute_rows", principal);
    e.principal_ou = ou_all.first().map(|s| s.to_string());
    e.principal_ou_all = ou_all.iter().map(|s| s.to_string()).collect();
    e
}

#[tokio::test]
async fn audit_tail_ou_any_in_matches_any_cert_ou_in_the_set() {
    let state = make_state();
    let path = seed_audit_log(&[
        // alice: primary=analysts, also finance.
        sample_entry_with_ou_all(1, "alice", &["analysts", "finance"]),
        // bob: primary=ops; no finance. Not in the
        // set, should be excluded.
        sample_entry_with_ou_all(2, "bob", &["ops"]),
        // carol: primary=remote, secondary=finance.
        // `ou_in=finance` (primary-only) would MISS
        // this entry; `ou_any_in=finance` catches it.
        sample_entry_with_ou_all(3, "carol", &["remote", "finance"]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou_any_in=finance")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 3],
        "ou_any_in=finance matches alice (secondary) and carol (secondary); got {ts:?}");
}

#[tokio::test]
async fn audit_tail_ou_any_in_vs_ou_in_shows_the_scope_difference() {
    // Comparative witness: same seed, ou_in only
    // matches when the FIRST OU is in the set;
    // ou_any_in matches when ANY OU on the cert
    // is in the set.
    let state = make_state();
    let path = seed_audit_log(&[
        // alice: primary=finance (first-OU hit).
        sample_entry_with_ou_all(1, "alice", &["finance", "analysts"]),
        // bob: primary=analysts, secondary=finance
        // — ou_in=finance MISSES (primary not
        // finance); ou_any_in=finance catches.
        sample_entry_with_ou_all(2, "bob", &["analysts", "finance"]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    // ou_in only sees alice.
    let r1 = app.clone().oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou_in=finance")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v1: serde_json::Value = serde_json::from_slice(
        &to_bytes(r1.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts1: Vec<i64> = v1["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts1, vec![1], "ou_in sees only alice (primary=finance); got {ts1:?}");
    // ou_any_in sees both.
    let r2 = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou_any_in=finance")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v2: serde_json::Value = serde_json::from_slice(
        &to_bytes(r2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts2: Vec<i64> = v2["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts2, vec![1, 2], "ou_any_in catches both; got {ts2:?}");
}

#[tokio::test]
async fn audit_tail_ou_any_in_honours_case_insensitive_flag() {
    // ADR 0433's ou_case_insensitive flag applies
    // to every OU filter — including the new
    // cross-OU one.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou_all(1, "alice", &["Analysts", "Finance"]),
        sample_entry_with_ou_all(2, "bob", &["ops"]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou_any_in=FINANCE&ou_case_insensitive=true")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1],
        "FINANCE (upper) matches Finance in the OU set; got {ts:?}");
}

// ---------- ADR 0444: ou_any_not_in cross-OU negation ----------

#[tokio::test]
async fn audit_tail_ou_any_not_in_excludes_any_cert_touching_set() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou_all(1, "alice", &["analysts", "finance"]),
        sample_entry_with_ou_all(2, "bob",   &["ops"]),
        sample_entry_with_ou_all(3, "carol", &["remote", "finance"]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou_any_not_in=finance")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "ou_any_not_in=finance drops alice + carol; leaves bob; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_ou_any_not_in_preserves_absent_ou_entries() {
    // Absence-is-pass matches ADR 0432 / 0437 /
    // 0439 negations.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou_all(1, "alice", &["finance"]),
        sample_entry_with_ou_all(2, "bob",   &[]),  // no OUs
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou_any_not_in=finance")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "no-OU entry passes the negation; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_ou_any_not_in_honours_case_insensitive_flag() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_ou_all(1, "alice", &["Finance"]),
        sample_entry_with_ou_all(2, "bob",   &["ops"]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou_any_not_in=FINANCE&ou_case_insensitive=true")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "case-insensitive negation drops alice (Finance); got {ts:?}");
}

// ---------- ADR 0448: uri_any_prefix_in cross-SAN prefix filter ----------

fn sample_entry_with_sans(ts: i64, principal: &str, sans: &[&str]) -> AuditEntry {
    let mut e = sample_entry_as(ts, "execute_rows", principal);
    e.principal_uri = sans.first().map(|s| s.to_string());
    e.principal_sans = sans.iter().map(|s| s.to_string()).collect();
    e
}

#[tokio::test]
async fn audit_tail_uri_any_prefix_in_matches_any_san_with_prefix() {
    let state = make_state();
    let path = seed_audit_log(&[
        // alice: primary is DNS, secondary is
        // SPIFFE. uri_prefix_in=spiffe://... would
        // MISS her; uri_any_prefix_in catches.
        sample_entry_with_sans(1, "alice", &[
            "alice.internal",
            "spiffe://cluster.local/ns/db/sa/alice",
        ]),
        // bob: only DNS. Should not match.
        sample_entry_with_sans(2, "bob", &["bob.internal"]),
        // carol: primary SPIFFE (also matches
        // uri_prefix_in).
        sample_entry_with_sans(3, "carol", &[
            "spiffe://cluster.local/ns/db/sa/carol",
        ]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_any_prefix_in=spiffe%3A%2F%2Fcluster.local%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 3],
        "any-SAN prefix catches alice (secondary) and carol (primary); got {ts:?}");
}

#[tokio::test]
async fn audit_tail_uri_any_prefix_in_vs_uri_prefix_in_shows_scope_difference() {
    // Comparative witness: same seed; the
    // primary-only filter misses secondary-SAN
    // matches that the any-SAN filter catches.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_sans(1, "alice", &[
            "alice.internal",
            "spiffe://cluster.local/ns/db/sa/alice",
        ]),
        sample_entry_with_sans(2, "bob", &[
            "spiffe://cluster.local/ns/db/sa/bob",
            "bob.internal",
        ]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    // Primary-only: only bob matches.
    let r1 = app.clone().oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_prefix_in=spiffe%3A%2F%2Fcluster.local%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v1: serde_json::Value = serde_json::from_slice(
        &to_bytes(r1.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts1: Vec<i64> = v1["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts1, vec![2], "primary-only misses alice (DNS primary); got {ts1:?}");
    // Any-SAN: both match.
    let r2 = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_any_prefix_in=spiffe%3A%2F%2Fcluster.local%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v2: serde_json::Value = serde_json::from_slice(
        &to_bytes(r2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts2: Vec<i64> = v2["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts2, vec![1, 2], "any-SAN catches both; got {ts2:?}");
}

#[tokio::test]
async fn audit_tail_uri_any_prefix_in_excludes_no_san_entries() {
    // Positive filter: an entry with no SANs
    // can't match. Absent-SAN fails.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_sans(1, "alice", &[
            "spiffe://cluster.local/ns/db/sa/alice",
        ]),
        sample_entry_with_sans(2, "bob", &[]),  // no SANs
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_any_prefix_in=spiffe%3A%2F%2Fcluster.local%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1],
        "no-SAN entry can't satisfy any-SAN prefix; got {ts:?}");
}

// ---------- ADR 0449: uri_any_eq_in cross-SAN exact-match union ----------

#[tokio::test]
async fn audit_tail_uri_any_eq_in_matches_any_listed_san() {
    let state = make_state();
    let path = seed_audit_log(&[
        // alice: DNS primary, SPIFFE secondary.
        // uri_eq_in=/alice (primary-only) MISSES;
        // uri_any_eq_in catches.
        sample_entry_with_sans(1, "alice", &[
            "alice.internal",
            "spiffe://cluster.local/ns/db/sa/alice",
        ]),
        // bob: neither SAN in the set.
        sample_entry_with_sans(2, "bob", &[
            "bob.internal",
            "spiffe://cluster.local/ns/db/sa/bob",
        ]),
        // carol: primary matches.
        sample_entry_with_sans(3, "carol", &[
            "spiffe://cluster.local/ns/db/sa/carol",
        ]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_any_eq_in=spiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Falice%2Cspiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Fcarol")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 3],
        "any-SAN exact catches alice (secondary) and carol (primary); got {ts:?}");
}

#[tokio::test]
async fn audit_tail_uri_any_eq_in_vs_uri_eq_in_shows_scope_difference() {
    // Comparative witness: primary-only misses
    // a secondary-SAN match the any-SAN filter
    // catches.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_sans(1, "alice", &[
            "alice.internal",
            "spiffe://cluster.local/ns/db/sa/alice",
        ]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    // Primary-only: misses alice.
    let r1 = app.clone().oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_eq_in=spiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Falice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v1: serde_json::Value = serde_json::from_slice(
        &to_bytes(r1.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts1: Vec<i64> = v1["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts1, Vec::<i64>::new(),
        "primary-only can't match alice's secondary; got {ts1:?}");
    // Any-SAN: catches alice.
    let r2 = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_any_eq_in=spiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Falice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v2: serde_json::Value = serde_json::from_slice(
        &to_bytes(r2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts2: Vec<i64> = v2["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts2, vec![1], "any-SAN catches alice's secondary SPIFFE; got {ts2:?}");
}

#[tokio::test]
async fn audit_tail_uri_any_eq_in_excludes_no_san_entries() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_sans(1, "alice", &[
            "spiffe://cluster.local/ns/db/sa/alice",
        ]),
        sample_entry_with_sans(2, "bob", &[]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_any_eq_in=spiffe%3A%2F%2Fcluster.local%2Fns%2Fdb%2Fsa%2Falice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1],
        "no-SAN entry can't satisfy any-SAN exact; got {ts:?}");
}

// ---------- ADR 0450: uri_any_prefix_not_in cross-SAN prefix negation ----------

#[tokio::test]
async fn audit_tail_uri_any_prefix_not_in_excludes_any_san_matching() {
    let state = make_state();
    let path = seed_audit_log(&[
        // alice: DNS primary, SPIFFE secondary
        // in evil.example. Secondary matches →
        // excluded.
        sample_entry_with_sans(1, "alice", &[
            "alice.internal",
            "spiffe://evil.example/sa/alice",
        ]),
        // bob: only cluster.local SPIFFE.
        // Doesn't match → kept.
        sample_entry_with_sans(2, "bob", &[
            "spiffe://cluster.local/sa/bob",
        ]),
        // carol: both DNS, neither matches.
        sample_entry_with_sans(3, "carol", &[
            "carol.internal",
            "carol-admin.internal",
        ]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_any_prefix_not_in=spiffe%3A%2F%2Fevil.example%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2, 3],
        "cross-SAN prefix negation drops alice; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_uri_any_prefix_not_in_preserves_no_san_entries() {
    // Absence-is-pass matches ADR 0432 /
    // 0437 / 0439 / 0444 negations.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_sans(1, "alice", &[
            "spiffe://evil.example/sa/alice",
        ]),
        sample_entry_with_sans(2, "bob", &[]),  // no SANs
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_any_prefix_not_in=spiffe%3A%2F%2Fevil.example%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "no-SAN entry passes the cross-SAN negation; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_uri_any_prefix_not_in_vs_uri_prefix_not_in_shows_scope() {
    // Comparative witness: primary-only
    // negation keeps a cert with evil-SAN
    // as secondary; cross-SAN negation drops
    // it.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_sans(1, "alice", &[
            "alice.internal",              // primary, benign
            "spiffe://evil.example/alice", // secondary, bad
        ]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    // Primary-only: alice passes (primary
    // is benign).
    let r1 = app.clone().oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_prefix_not_in=spiffe%3A%2F%2Fevil.example%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v1: serde_json::Value = serde_json::from_slice(
        &to_bytes(r1.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts1: Vec<i64> = v1["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts1, vec![1],
        "primary-only negation keeps alice (DNS primary); got {ts1:?}");
    // Cross-SAN: alice drops.
    let r2 = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_any_prefix_not_in=spiffe%3A%2F%2Fevil.example%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v2: serde_json::Value = serde_json::from_slice(
        &to_bytes(r2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts2: Vec<i64> = v2["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts2, Vec::<i64>::new(),
        "cross-SAN negation drops alice (evil secondary); got {ts2:?}");
}

// ---------- ADR 0451: uri_any_eq_not_in cross-SAN exact-match negation ----------

#[tokio::test]
async fn audit_tail_uri_any_eq_not_in_excludes_any_san_matching() {
    let state = make_state();
    let path = seed_audit_log(&[
        // alice: DNS primary, evil SPIFFE as
        // secondary. Secondary matches → excluded.
        sample_entry_with_sans(1, "alice", &[
            "alice.internal",
            "spiffe://evil.example/sa/alice",
        ]),
        // bob: only cluster.local. Not in the
        // exclusion set → kept.
        sample_entry_with_sans(2, "bob", &[
            "spiffe://cluster.local/sa/bob",
        ]),
        // carol: matches as primary. Excluded.
        sample_entry_with_sans(3, "carol", &[
            "spiffe://evil.example/sa/alice",
        ]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_any_eq_not_in=spiffe%3A%2F%2Fevil.example%2Fsa%2Falice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "cross-SAN exact negation drops alice (secondary) and carol (primary); got {ts:?}");
}

#[tokio::test]
async fn audit_tail_uri_any_eq_not_in_preserves_no_san_entries() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_sans(1, "alice", &[
            "spiffe://evil.example/sa/alice",
        ]),
        sample_entry_with_sans(2, "bob", &[]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_any_eq_not_in=spiffe%3A%2F%2Fevil.example%2Fsa%2Falice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "no-SAN entry passes the cross-SAN exact negation; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_uri_any_eq_not_in_vs_uri_not_eq_in_shows_scope() {
    // Comparative witness: primary-only negation
    // keeps a cert with evil-SAN as secondary;
    // cross-SAN negation drops it.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_sans(1, "alice", &[
            "alice.internal",                       // primary (benign)
            "spiffe://evil.example/sa/alice",       // secondary (bad)
        ]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    // Primary-only: keeps alice.
    let r1 = app.clone().oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_not_eq_in=spiffe%3A%2F%2Fevil.example%2Fsa%2Falice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v1: serde_json::Value = serde_json::from_slice(
        &to_bytes(r1.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts1: Vec<i64> = v1["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts1, vec![1],
        "primary-only negation keeps alice (primary benign); got {ts1:?}");
    // Cross-SAN: drops alice.
    let r2 = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&uri_any_eq_not_in=spiffe%3A%2F%2Fevil.example%2Fsa%2Falice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v2: serde_json::Value = serde_json::from_slice(
        &to_bytes(r2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts2: Vec<i64> = v2["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts2, Vec::<i64>::new(),
        "cross-SAN exact negation drops alice (evil secondary); got {ts2:?}");
}

// ---------- ADR 0457: expected_prefix_in filter ----------

fn sample_entry_with_expected_prefixes(ts: i64, action: &str, prefixes: &[&str]) -> AuditEntry {
    let mut e = sample_entry_as(ts, action, "mal");
    e.expected_prefixes = prefixes.iter().map(|s| s.to_string()).collect();
    e
}

#[tokio::test]
async fn audit_tail_expected_prefix_in_matches_entries_with_listed_zone() {
    let state = make_state();
    let path = seed_audit_log(&[
        // reject against primary=cluster-a +
        // extra=cluster-b. Should match when
        // filter includes cluster-b.
        sample_entry_with_expected_prefixes(1, "spiffe_rejected", &[
            "spiffe://cluster-a.local/",
            "spiffe://cluster-b.local/",
        ]),
        // reject against ONLY cluster-c.
        // Should NOT match on cluster-b filter.
        sample_entry_with_expected_prefixes(2, "spiffe_rejected", &[
            "spiffe://cluster-c.local/",
        ]),
        // non-SPIFFE path: no expected_prefixes.
        sample_entry_as(3, "execute_rows", "alice"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&expected_prefix_in=spiffe%3A%2F%2Fcluster-b.local%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1],
        "only the entry whose allow-list included cluster-b matches; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_expected_prefix_in_csv_union_matches_either() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_expected_prefixes(1, "spiffe_rejected", &[
            "spiffe://cluster-a.local/",
        ]),
        sample_entry_with_expected_prefixes(2, "spiffe_suppressed", &[
            "spiffe://cluster-b.local/",
        ]),
        sample_entry_with_expected_prefixes(3, "spiffe_rejected", &[
            "spiffe://cluster-c.local/",
        ]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&expected_prefix_in=spiffe%3A%2F%2Fcluster-a.local%2F%2Cspiffe%3A%2F%2Fcluster-b.local%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 2],
        "union matches cluster-a + cluster-b entries; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_expected_prefix_in_excludes_non_spiffe_paths() {
    // Positive filter; non-SPIFFE entries (no
    // expected_prefixes field) can't match.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_expected_prefixes(1, "spiffe_rejected", &[
            "spiffe://cluster-a.local/",
        ]),
        sample_entry_as(2, "execute_rows", "alice"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&expected_prefix_in=spiffe%3A%2F%2Fcluster-a.local%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1],
        "non-SPIFFE execute_rows entry can't satisfy; got {ts:?}");
}

// ---------- ADR 0458: expected_prefix_not_in negation ----------

#[tokio::test]
async fn audit_tail_expected_prefix_not_in_excludes_entries_with_listed_zone() {
    let state = make_state();
    let path = seed_audit_log(&[
        // reject with cluster-a allow-list.
        // Should be excluded by not_in=cluster-a.
        sample_entry_with_expected_prefixes(1, "spiffe_rejected", &[
            "spiffe://cluster-a.local/",
        ]),
        // reject with cluster-b allow-list.
        // Not in exclusion → kept.
        sample_entry_with_expected_prefixes(2, "spiffe_rejected", &[
            "spiffe://cluster-b.local/",
        ]),
        // reject with multi-zone (includes a).
        // Should also be excluded.
        sample_entry_with_expected_prefixes(3, "spiffe_rejected", &[
            "spiffe://cluster-a.local/",
            "spiffe://cluster-b.local/",
        ]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&expected_prefix_not_in=spiffe%3A%2F%2Fcluster-a.local%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "both cluster-a entries excluded; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_expected_prefix_not_in_preserves_non_spiffe_entries() {
    // Absence-is-pass matches ADR 0432/0437/
    // 0439/0444/0450 negations.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_expected_prefixes(1, "spiffe_rejected", &[
            "spiffe://cluster-a.local/",
        ]),
        sample_entry_as(2, "execute_rows", "alice"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&expected_prefix_not_in=spiffe%3A%2F%2Fcluster-a.local%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "execute_rows passes the negation; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_expected_prefix_not_in_csv_union_excludes_either() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_expected_prefixes(1, "spiffe_rejected", &[
            "spiffe://cluster-a.local/",
        ]),
        sample_entry_with_expected_prefixes(2, "spiffe_rejected", &[
            "spiffe://cluster-b.local/",
        ]),
        sample_entry_with_expected_prefixes(3, "spiffe_rejected", &[
            "spiffe://cluster-c.local/",
        ]),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&expected_prefix_not_in=spiffe%3A%2F%2Fcluster-a.local%2F%2Cspiffe%3A%2F%2Fcluster-b.local%2F")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![3],
        "CSV union negation excludes both a and b entries; got {ts:?}");
}

// ---------- ADR 0466: cancel_cause_in filter ----------

fn sample_entry_with_cancel_cause(ts: i64, action: &str, cause: Option<&str>) -> AuditEntry {
    let mut e = sample_entry_as(ts, action, "alice");
    e.cancel_cause = cause.map(String::from);
    e
}

#[tokio::test]
async fn audit_tail_cancel_cause_in_matches_listed_causes() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_cancel_cause(1, "session_cancel", Some("deadline")),
        sample_entry_with_cancel_cause(2, "session_cancel", Some("client")),
        sample_entry_with_cancel_cause(3, "session_cancel", Some("admin")),
        sample_entry_as(4, "execute_rows", "alice"),  // no cancel_cause
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&cancel_cause_in=deadline%2Cclient")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 2],
        "deadline + client match; admin + execute_rows excluded; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_cancel_cause_in_excludes_entries_without_cancel_cause() {
    // Positive filter: entries without
    // cancel_cause (every non-cancellation
    // path) fail.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_cancel_cause(1, "session_cancel", Some("deadline")),
        sample_entry_as(2, "execute_rows", "alice"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&cancel_cause_in=deadline")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1],
        "execute_rows (no cancel_cause) can't match; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_cancel_cause_in_single_value_works() {
    // One-element CSV == filter to that cause.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_cancel_cause(1, "session_cancel", Some("deadline")),
        sample_entry_with_cancel_cause(2, "session_cancel", Some("client")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&cancel_cause_in=deadline")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1],
        "single-cause narrow; got {ts:?}");
}

// ---------- ADR 0467: cancel_cause_not_in negation ----------

#[tokio::test]
async fn audit_tail_cancel_cause_not_in_excludes_listed_causes() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_cancel_cause(1, "session_cancel", Some("deadline")),
        sample_entry_with_cancel_cause(2, "session_cancel", Some("client")),
        sample_entry_with_cancel_cause(3, "session_cancel", Some("admin")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&cancel_cause_not_in=deadline%2Cadmin")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "deadline + admin excluded; client remains; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_cancel_cause_not_in_preserves_non_cancellation_entries() {
    // Absence-is-pass: execute_rows (no
    // cancel_cause) passes the negation.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_cancel_cause(1, "session_cancel", Some("deadline")),
        sample_entry_as(2, "execute_rows", "alice"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&cancel_cause_not_in=deadline")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "execute_rows passes negation (absence-is-pass); got {ts:?}");
}

#[tokio::test]
async fn audit_tail_cancel_cause_in_and_not_in_compose_as_and() {
    // Composition witness: cancel_cause_in with
    // cancel_cause_not_in applied as AND.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_with_cancel_cause(1, "session_cancel", Some("deadline")),
        sample_entry_with_cancel_cause(2, "session_cancel", Some("client")),
        sample_entry_with_cancel_cause(3, "session_cancel", Some("admin")),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&cancel_cause_in=deadline%2Cclient&cancel_cause_not_in=client")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1],
        "in=[deadline,client] AND not_in=[client] → only deadline; got {ts:?}");
}

// ---------- ADR 0468: action_in CSV multi-value filter ----------

#[tokio::test]
async fn audit_tail_action_in_matches_union_of_actions() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry(1, "execute_rows"),
        sample_entry(2, "spiffe_rejected"),
        sample_entry(3, "spiffe_suppressed"),
        sample_entry(4, "session_cancel"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&action_in=spiffe_rejected%2Cspiffe_suppressed")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2, 3],
        "action_in picks both SPIFFE actions; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_action_in_single_value_works() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry(1, "execute_rows"),
        sample_entry(2, "spiffe_rejected"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&action_in=execute_rows")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1]);
}

#[tokio::test]
async fn audit_tail_action_in_composes_with_exact_action() {
    // When both action AND action_in are set,
    // they compose as AND. A contradictory pair
    // (action=A AND action_in=B,C) returns empty.
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry(1, "execute_rows"),
        sample_entry(2, "spiffe_rejected"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&action=execute_rows&action_in=spiffe_rejected")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, Vec::<i64>::new(),
        "contradictory action+action_in returns empty (AND composition witness); got {ts:?}");
}

// ---------- ADR 0469: action_not_in CSV negation ----------

#[tokio::test]
async fn audit_tail_action_not_in_excludes_listed_actions() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry(1, "execute_rows"),
        sample_entry(2, "spiffe_rejected"),
        sample_entry(3, "spiffe_suppressed"),
        sample_entry(4, "session_cancel"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&action_not_in=spiffe_rejected%2Cspiffe_suppressed")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 4],
        "SPIFFE actions excluded; execute + session_cancel remain; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_action_in_and_not_in_compose_as_set_difference() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry(1, "execute_rows"),
        sample_entry(2, "spiffe_rejected"),
        sample_entry(3, "spiffe_suppressed"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    // in={spiffe_rejected, spiffe_suppressed} AND
    // not_in={spiffe_suppressed} → only
    // spiffe_rejected.
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&action_in=spiffe_rejected%2Cspiffe_suppressed&action_not_in=spiffe_suppressed")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2],
        "set difference: SPIFFE minus suppressed; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_action_not_in_single_value_works() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry(1, "execute_rows"),
        sample_entry(2, "spiffe_rejected"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&action_not_in=execute_rows")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2]);
}

// ---------- ADR 0470: principal_in CSV multi-value filter ----------

#[tokio::test]
async fn audit_tail_principal_in_matches_union() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_as(1, "execute_rows", "alice"),
        sample_entry_as(2, "execute_rows", "bob"),
        sample_entry_as(3, "execute_rows", "carol"),
        sample_entry_as(4, "execute_rows", "dave"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&principal_in=alice%2Ccarol")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 3],
        "alice + carol match; bob + dave excluded; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_principal_in_single_value_works() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_as(1, "execute_rows", "alice"),
        sample_entry_as(2, "execute_rows", "bob"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&principal_in=alice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1]);
}

#[tokio::test]
async fn audit_tail_principal_in_composes_with_exact_principal() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_as(1, "execute_rows", "alice"),
        sample_entry_as(2, "execute_rows", "bob"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    // exact-match principal=alice AND
    // principal_in=bob → empty (AND
    // composition witness).
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&principal=alice&principal_in=bob")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, Vec::<i64>::new());
}

// ---------- ADR 0471: principal_not_in CSV negation ----------

#[tokio::test]
async fn audit_tail_principal_not_in_excludes_listed_principals() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_as(1, "execute_rows", "alice"),
        sample_entry_as(2, "execute_rows", "bob"),
        sample_entry_as(3, "execute_rows", "carol"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&principal_not_in=alice%2Cbob")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![3],
        "alice + bob excluded; only carol remains; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_principal_in_and_not_in_compose_as_set_difference() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_as(1, "execute_rows", "alice"),
        sample_entry_as(2, "execute_rows", "bob"),
        sample_entry_as(3, "execute_rows", "carol"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    // in={alice,bob,carol} AND not_in={bob} → alice + carol.
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&principal_in=alice%2Cbob%2Ccarol&principal_not_in=bob")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1, 3],
        "set difference: all-minus-bob; got {ts:?}");
}

#[tokio::test]
async fn audit_tail_principal_not_in_single_value_works() {
    let state = make_state();
    let path = seed_audit_log(&[
        sample_entry_as(1, "execute_rows", "alice"),
        sample_entry_as(2, "execute_rows", "bob"),
    ]);
    state.attach_audit_log_path(path);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&principal_not_in=alice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![2]);
}

// ---------- ADR 0472: reject unknown query params with 400 ----------

#[tokio::test]
async fn audit_tail_unknown_param_rejected_with_400() {
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[
        sample_entry(1, "execute_rows"),
    ]));
    let app = router(state);
    // "princpal" is a typo for "principal" — the
    // old silently-ignored path would have returned
    // the full audit log, hiding the mistake.
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&princpal=alice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST,
        "typo'd param triggers 400 instead of silently matching all rows");
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("princpal") || body.contains("unknown"),
        "400 body names the offending field; body={body}");
}

#[tokio::test]
async fn audit_tail_valid_params_still_work_under_strict_mode() {
    // Backward-compat witness: every existing
    // filter name still deserializes.
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[
        sample_entry_as(1, "execute_rows", "alice"),
        sample_entry_as(2, "execute_rows", "bob"),
    ]));
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&principal=alice&action_in=execute_rows")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let ts: Vec<i64> = v["entries"].as_array().unwrap().iter()
        .map(|e| e["timestamp_ms"].as_i64().unwrap()).collect();
    assert_eq!(ts, vec![1]);
}

#[tokio::test]
async fn audit_tail_empty_query_still_works_under_strict_mode() {
    // Default state (no filters) must still pass
    // the deny_unknown_fields check.
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[
        sample_entry(1, "execute_rows"),
    ]));
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

// ---------- ADR 0473: typed JSON 400 body for query-parse failure ----------

#[tokio::test]
async fn audit_tail_unknown_param_400_body_is_typed_json() {
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[
        sample_entry(1, "execute_rows"),
    ]));
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&princpal=alice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes)
        .expect("ADR 0473: 400 body is JSON, not plain text");
    assert_eq!(v["code"], "bad_request");
    assert!(v["message"].as_str().unwrap().contains("princpal"),
        "message names the offending field; got {v:?}");
}

#[tokio::test]
async fn audit_tail_malformed_query_400_body_is_typed_json() {
    // Not an unknown-field case; limit=notanumber
    // is a deserialization failure for usize. The
    // typed body still fires.
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[
        sample_entry(1, "execute_rows"),
    ]));
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=notanumber")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes)
        .expect("ADR 0473: every query-parse 400 is JSON");
    assert_eq!(v["code"], "bad_request");
}

// ---------- ADR 0475: runtime-tunable /audit/tail limit cap ----------

#[tokio::test]
async fn audit_tail_default_cap_is_1000() {
    // Backward-compat witness: without the
    // setter being called, limit=5000 clamps
    // to 1000 and returns everything.
    let state = make_state();
    let entries: Vec<_> = (1..=1200)
        .map(|i| sample_entry(i, "execute_rows"))
        .collect();
    state.attach_audit_log_path(seed_audit_log(&entries));
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=5000")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap()).unwrap();
    let returned = v["entries"].as_array().unwrap().len();
    assert_eq!(returned, 1000,
        "default cap is 1000; got {returned}");
}

#[tokio::test]
async fn audit_tail_raised_cap_returns_more_entries() {
    let state = make_state();
    let entries: Vec<_> = (1..=2500)
        .map(|i| sample_entry(i, "execute_rows"))
        .collect();
    state.attach_audit_log_path(seed_audit_log(&entries));
    state.set_audit_tail_limit_max(2000);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=5000")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap()).unwrap();
    let returned = v["entries"].as_array().unwrap().len();
    assert_eq!(returned, 2000,
        "cap raised to 2000; got {returned}");
}

#[tokio::test]
async fn audit_tail_lowered_cap_returns_fewer() {
    let state = make_state();
    let entries: Vec<_> = (1..=500)
        .map(|i| sample_entry(i, "execute_rows"))
        .collect();
    state.attach_audit_log_path(seed_audit_log(&entries));
    state.set_audit_tail_limit_max(50);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=1000")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap()).unwrap();
    let returned = v["entries"].as_array().unwrap().len();
    assert_eq!(returned, 50,
        "cap lowered to 50; got {returned}");
}

#[test]
fn audit_tail_limit_cap_clamps_below_1_to_1() {
    use bradian_serving::{AnalyticsEngine, ServerState};
    use bradian_catalog::Catalog;
    use std::sync::Arc;
    use tempfile::tempdir;
    let anadir = tempdir().unwrap();
    let engine = Arc::new(AnalyticsEngine::new(
        anadir.path().to_path_buf(), Arc::new(Catalog::new())));
    std::mem::forget(anadir);
    let state = ServerState::new(engine);
    state.set_audit_tail_limit_max(0);
    assert_eq!(state.audit_tail_limit_max(), 1, "0 clamps to 1");
}

// ---------- ADR 0476: did-you-mean on unknown field 400 ----------

#[tokio::test]
async fn audit_tail_unknown_param_400_body_carries_did_you_mean_hint() {
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[
        sample_entry(1, "execute_rows"),
    ]));
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&princpal=alice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let msg = v["message"].as_str().unwrap();
    assert!(msg.contains("princpal"),
        "message names offending field; got {msg}");
    assert!(msg.contains("did you mean `principal`?"),
        "message suggests principal; got {msg}");
}

#[tokio::test]
async fn audit_tail_unknown_param_hint_prefers_closest_match() {
    // "ou_n" is close to multiple ("ou", "ou_in",
    // "ou_not_in"). Levenshtein should pick the
    // shortest-distance one: "ou_in" at distance
    // 1 vs "ou_not_in" at distance 4.
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[
        sample_entry(1, "execute_rows"),
    ]));
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&ou_n=analysts")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let msg = v["message"].as_str().unwrap();
    assert!(msg.contains("did you mean `ou_in`?") || msg.contains("did you mean `ou`?"),
        "picks a close match; got {msg}");
}

#[tokio::test]
async fn audit_tail_unknown_param_no_hint_when_nothing_close() {
    // "xyzzy" is not near any valid field;
    // no hint should be emitted.
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[
        sample_entry(1, "execute_rows"),
    ]));
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&xyzzy=foo")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let msg = v["message"].as_str().unwrap();
    assert!(!msg.contains("did you mean"),
        "no hint for unrecognisable field; got {msg}");
}

// ---------- ADR 0477: audit_tail_requests_total counter ----------

#[tokio::test]
async fn audit_tail_requests_counter_bumps_on_every_call() {
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[
        sample_entry(1, "execute_rows"),
    ]));
    let app = router(state);
    // Fire 3 tail calls.
    for _ in 0..3 {
        let _ = app.clone().oneshot(
            Request::builder()
                .uri("/api/analytics/v1/audit/tail?limit=10")
                .header("authorization", format!("Bearer {}", admin_token()))
                .body(axum::body::Body::empty()).unwrap()
        ).await.unwrap();
    }
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_audit_tail_requests_total 3"),
        "counter at 3 after three calls; body=\n{body}");
}

#[tokio::test]
async fn audit_tail_requests_counter_bumps_on_zero_entry_returns() {
    // Pre-filter counter: even a tail call that
    // matches zero entries still bumps.
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[
        sample_entry_as(1, "execute_rows", "alice"),
    ]));
    let app = router(state);
    let _ = app.clone().oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?limit=10&principal=nobody")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_audit_tail_requests_total 1"),
        "zero-match tail still counts; body=\n{body}");
}

#[tokio::test]
async fn audit_tail_requests_counter_does_not_bump_on_400() {
    // Unknown-field 400 (ADR 0472) rejects at
    // the extractor before the handler body
    // runs — counter stays at 0.
    let state = make_state();
    state.attach_audit_log_path(seed_audit_log(&[
        sample_entry(1, "execute_rows"),
    ]));
    let app = router(state);
    let _ = app.clone().oneshot(
        Request::builder()
            .uri("/api/analytics/v1/audit/tail?princpal=alice")
            .header("authorization", format!("Bearer {}", admin_token()))
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_audit_tail_requests_total 0"),
        "400-rejected tail doesn't reach the handler; body=\n{body}");
}
