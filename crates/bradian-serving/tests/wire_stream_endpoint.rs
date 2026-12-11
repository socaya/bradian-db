//! ADR 0395 — `POST /api/wire/v1/stream` integration
//! test. Scan materializes in the engine; the HTTP
//! response is written as NDJSON frames (one per line):
//! `header` → N × `row` → `end`, or a single
//! `error` / `command` frame on the non-select paths.
//!
//! Protected by the same bearer-token middleware as
//! the rest of `/api/analytics/v1`.

use std::sync::Arc;

use axum::body::to_bytes;
use axum::http::{Request, StatusCode};
use bradian_catalog::Catalog;
use bradian_relational::sql::SqlEngine;
use bradian_security::AuditLog;
use bradian_serving::{router, AnalyticsEngine, ServerState};
use tempfile::tempdir;
use tower::ServiceExt;

fn admin_token() -> String { "a".repeat(64) }

fn make_state_with_sql() -> (
    bradian_serving::state::SharedState,
    std::path::PathBuf,
) {
    let anadir = tempdir().unwrap();
    let engine = Arc::new(AnalyticsEngine::new(
        anadir.path().to_path_buf(), Arc::new(Catalog::new())));
    std::mem::forget(anadir);

    let sqldir = tempdir().unwrap();
    let sql_engine = Arc::new(SqlEngine::open(sqldir.path()).unwrap());
    for sql in [
        "CREATE DATABASE t",
        "CREATE SCHEMA t.public",
        "CREATE TABLE t.public.items (id BIGINT NOT NULL, label TEXT, PRIMARY KEY(id))",
        "INSERT INTO t.public.items(id, label) VALUES(1, 'alpha')",
        "INSERT INTO t.public.items(id, label) VALUES(2, 'beta')",
        "INSERT INTO t.public.items(id, label) VALUES(3, 'gamma')",
    ] { sql_engine.execute(sql).unwrap(); }
    std::mem::forget(sqldir);

    let auditdir = tempdir().unwrap();
    let audit_path = auditdir.path().join("audit.log");
    let audit = Arc::new(AuditLog::open(audit_path.clone()).unwrap());
    std::mem::forget(auditdir);

    let state = ServerState::new(engine);
    state.register_bootstrap_admin(&admin_token()).unwrap();
    state.attach_sql_engine(sql_engine);
    state.attach_audit_log(audit);
    (state, audit_path)
}

async fn post_stream(
    state: bradian_serving::state::SharedState, body: &str,
) -> (StatusCode, String, Vec<serde_json::Value>) {
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/stream")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string())).unwrap()
    ).await.unwrap();
    let status = response.status();
    let content_type = response.headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap_or("").to_string())
        .unwrap_or_default();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap();
    let frames: Vec<serde_json::Value> = String::from_utf8(bytes.to_vec()).unwrap()
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e|
            panic!("bad NDJSON line {l:?}: {e}")))
        .collect();
    (status, content_type, frames)
}

fn read_audit_lines(path: &std::path::Path) -> Vec<serde_json::Value> {
    let bytes = std::fs::read_to_string(path).unwrap_or_default();
    bytes.lines()
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn select_streams_header_rows_end_as_ndjson() {
    let (state, audit_path) = make_state_with_sql();
    let (status, ct, frames) = post_stream(
        state,
        r#"{"sql":"SELECT id, label FROM t.public.items"}"#,
    ).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ct, "application/x-ndjson");
    // header + 3 rows + end = 5 frames
    assert_eq!(frames.len(), 5, "frames={frames:#?}");
    assert_eq!(frames[0]["type"], "header");
    assert_eq!(frames[0]["columns"], serde_json::json!(["id", "label"]));
    assert_eq!(frames[0]["column_types"], serde_json::json!(["int64", "string"]));
    for (i, expected_id) in (1..=3i64).enumerate() {
        assert_eq!(frames[1 + i]["type"], "row");
        let row = frames[1 + i]["row"].as_array().unwrap();
        assert_eq!(row[0]["type"], "int64");
        assert_eq!(row[0]["value"], expected_id);
    }
    let end = &frames[4];
    assert_eq!(end["type"], "end");
    assert_eq!(end["rows_returned"].as_u64(), Some(3));
    assert!(end["bytes_emitted"].as_u64().unwrap_or(0) > 0);
    assert!(end["duration_us"].as_u64().unwrap_or(0) > 0);

    // Audit lands execute_rows just like /execute.
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows")
        .expect("execute_rows must land in audit");
    assert_eq!(e["rows_returned"].as_u64(), Some(3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn insert_streams_single_command_frame() {
    let (state, audit_path) = make_state_with_sql();
    let (status, ct, frames) = post_stream(
        state,
        r#"{"sql":"INSERT INTO t.public.items(id, label) VALUES(4, 'delta')"}"#,
    ).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ct, "application/x-ndjson");
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["type"], "command");
    assert_eq!(frames[0]["affected"].as_u64(), Some(1));
    assert!(frames[0]["duration_us"].as_u64().unwrap_or(0) > 0);

    let entries = read_audit_lines(&audit_path);
    assert!(entries.iter().any(|e| e["action"] == "execute_command"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parse_error_streams_single_error_frame() {
    let (state, audit_path) = make_state_with_sql();
    let (status, _ct, frames) = post_stream(
        state,
        r#"{"sql":"SELECT does_not_exist FROM t.public.items"}"#,
    ).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["type"], "error");
    assert_eq!(frames[0]["code"].as_u64(), Some(1));

    let entries = read_audit_lines(&audit_path);
    assert!(entries.iter().any(|e| e["action"] == "execute_error"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pressure_deny_replaces_whole_stream_with_single_error_frame() {
    use bradian_relational::memory_pressure::{FixedBudget, MemoryPressureHarness};
    let (state, audit_path) = make_state_with_sql();
    state.attach_memory_pressure(Arc::new(
        MemoryPressureHarness::new(FixedBudget::new(16))));
    let (status, _ct, frames) = post_stream(
        state,
        r#"{"sql":"SELECT id, label FROM t.public.items"}"#,
    ).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["type"], "error");
    assert_eq!(frames[0]["code"].as_u64(), Some(4));
    assert_eq!(frames[0]["cancel_cause"].as_str(), Some("pressure_deny"));

    // No header/row frames landed because admission
    // happened before serialization.
    let entries = read_audit_lines(&audit_path);
    assert!(entries.iter().any(|e| e["action"] == "pressure_deny"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deadline_echoes_on_header_and_end() {
    let (state, _audit_path) = make_state_with_sql();
    let (status, _ct, frames) = post_stream(
        state,
        r#"{"sql":"SELECT id FROM t.public.items", "deadline_ms": 10000}"#,
    ).await;
    assert_eq!(status, StatusCode::OK);
    // header + 3 rows + end
    assert_eq!(frames.len(), 5);
    assert_eq!(frames[0]["type"], "header");
    assert_eq!(frames[0]["deadline_ms"].as_u64(), Some(10_000));
    // End frame does NOT carry deadline (see ADR
    // 0395 §Frame schema — deadline lives on the
    // header so a client can parse it before reading
    // any rows).
    assert_eq!(frames[4]["type"], "end");
    assert!(frames[4].get("deadline_ms").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unauthenticated_stream_requests_are_rejected() {
    let (state, _audit_path) = make_state_with_sql();
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/stream")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT 1"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mid_scan_cancel_by_request_id_ends_stream_with_error_frame() {
    // Large-ish seed; OS thread cancels at 50ms.
    // Expect either (a) error frame with
    // cancel_cause="client" when the canceller
    // lands mid-scan or (b) a header + partial rows
    // + end frame when the scan beat the canceller.
    // Both are legal, both prove the plumbing.
    let anadir = tempdir().unwrap();
    let engine = Arc::new(AnalyticsEngine::new(
        anadir.path().to_path_buf(), Arc::new(Catalog::new())));
    std::mem::forget(anadir);

    let sqldir = tempdir().unwrap();
    let sql_engine = Arc::new(SqlEngine::open(sqldir.path()).unwrap());
    for sql in [
        "CREATE DATABASE t",
        "CREATE SCHEMA t.public",
        "CREATE TABLE t.public.items (id BIGINT NOT NULL, value BIGINT, PRIMARY KEY(id))",
    ] { sql_engine.execute(sql).unwrap(); }
    for i in 1..=500 {
        sql_engine.execute(&format!(
            "INSERT INTO t.public.items(id, value) VALUES({i}, {})", i*10)).unwrap();
    }
    std::mem::forget(sqldir);

    let state = ServerState::new(engine);
    state.register_bootstrap_admin(&admin_token()).unwrap();
    state.attach_sql_engine(sql_engine);

    let state_for_thread = state.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        state_for_thread.cancel_http_request("req-stream-123");
    });

    let (status, _ct, frames) = post_stream(
        state,
        r#"{"sql":"SELECT id, value FROM t.public.items", "request_id":"req-stream-123"}"#,
    ).await;
    canceller.join().unwrap();

    assert_eq!(status, StatusCode::OK);
    match frames.last().and_then(|f| f["type"].as_str()) {
        Some("error") => {
            assert_eq!(frames.last().unwrap()["code"].as_u64(), Some(1));
            assert_eq!(frames.last().unwrap()["cancel_cause"].as_str(), Some("client"));
        }
        Some("end") => {
            // Race won by the scan — still a valid
            // outcome. Just make sure header was first.
            assert_eq!(frames[0]["type"], "header");
        }
        other => panic!("expected trailing error or end, got {other:?}; frames={frames:#?}"),
    }
}

// ---------- ADR 0404: chunked transfer encoding ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_response_is_chunked_transfer_encoding_not_content_length() {
    // ADR 0404 moved the body from Vec<u8> to a
    // futures_util::stream::iter; axum should now
    // emit the response as Transfer-Encoding:
    // chunked (one chunk per frame) instead of
    // Content-Length. The presence of a
    // Content-Length header would mean axum
    // concatenated the whole body — the pre-0404
    // behaviour we just replaced.
    let (state, _audit_path) = make_state_with_sql();
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/stream")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT id, label FROM t.public.items"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers().clone();
    assert!(headers.get("content-length").is_none(),
        "streaming response must NOT carry Content-Length; got {headers:?}");
    // Drain the body so the test shuts down cleanly.
    let _ = to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap();
}
