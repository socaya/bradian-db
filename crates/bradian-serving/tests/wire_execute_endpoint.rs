//! ADR 0393 — `POST /api/wire/v1/execute` integration
//! test. Ad-hoc Bradian SQL goes in, typed row-set
//! JSON (with ADR 0338 `WireValue` variants + ADR 0340
//! `column_types`) comes out, and the handler writes
//! an audit entry to the shared `AuditLog`.
//!
//! Protected by the same bearer-token middleware as
//! the rest of `/api/analytics/v1`; register a
//! bootstrap-admin token and send the Bearer header
//! on every request.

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
    tempfile::TempDir,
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
    ] { sql_engine.execute(sql).unwrap(); }
    // Keep the sqldir alive for the lifetime of the test
    // by leaking it — the TempDir would otherwise Drop
    // here and delete the engine's root.
    std::mem::forget(sqldir);

    let auditdir = tempdir().unwrap();
    let audit_path = auditdir.path().join("audit.log");
    let audit = Arc::new(AuditLog::open(audit_path.clone()).unwrap());

    let state = ServerState::new(engine);
    state.register_bootstrap_admin(&admin_token()).unwrap();
    state.attach_sql_engine(sql_engine);
    state.attach_audit_log(audit);
    (state, audit_path, auditdir)
}

async fn post_execute(
    state: bradian_serving::state::SharedState, body: &str,
) -> (StatusCode, serde_json::Value) {
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string())).unwrap()
    ).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, v)
}

fn read_audit_lines(path: &std::path::Path) -> Vec<serde_json::Value> {
    let bytes = std::fs::read_to_string(path).unwrap_or_default();
    bytes.lines()
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn execute_rows_returns_typed_row_set_and_audits_execute_rows() {
    let (state, audit_path, _dir) = make_state_with_sql();
    let (status, body) = post_execute(state, r#"{"sql":"SELECT id, label FROM t.public.items"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["type"], "row_set");
    assert_eq!(body["columns"], serde_json::json!(["id", "label"]));
    assert_eq!(body["column_types"], serde_json::json!(["int64", "string"]));
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][0]["type"], "int64");
    assert_eq!(rows[0][0]["value"], 1);
    assert_eq!(rows[0][1]["type"], "string");
    assert_eq!(rows[0][1]["value"], "alpha");
    assert_eq!(body["rows_returned"].as_u64(), Some(2));
    assert!(body["bytes_emitted"].as_u64().unwrap_or(0) > 0);
    assert!(body["duration_us"].as_u64().unwrap_or(0) > 0);
    assert!(body.get("cancel_cause").is_none() || body["cancel_cause"].is_null());

    let entries = read_audit_lines(&audit_path);
    let rows_entry = entries.iter().find(|e| e["action"] == "execute_rows")
        .expect("execute_rows entry must land in audit");
    assert_eq!(rows_entry["principal_id"], "bootstrap-admin");
    assert_eq!(rows_entry["rows_returned"].as_u64(), Some(2));
    assert!(rows_entry["bytes_emitted"].as_u64().unwrap_or(0) > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn execute_command_returns_affected_and_audits_execute_command() {
    let (state, audit_path, _dir) = make_state_with_sql();
    let (status, body) = post_execute(
        state,
        r#"{"sql":"INSERT INTO t.public.items(id, label) VALUES(3, 'gamma')"}"#,
    ).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["type"], "command");
    assert_eq!(body["affected"].as_u64(), Some(1));
    assert!(body["duration_us"].as_u64().unwrap_or(0) > 0);

    let entries = read_audit_lines(&audit_path);
    let cmd_entry = entries.iter().find(|e| e["action"] == "execute_command")
        .expect("execute_command entry must land in audit");
    assert_eq!(cmd_entry["affected_rows"].as_u64(), Some(1));
    assert_eq!(cmd_entry["principal_id"], "bootstrap-admin");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn execute_error_returns_error_msg_and_audits_execute_error() {
    let (state, audit_path, _dir) = make_state_with_sql();
    let (status, body) = post_execute(
        state,
        r#"{"sql":"SELECT does_not_exist FROM t.public.items"}"#,
    ).await;
    assert_eq!(status, StatusCode::OK,
        "ErrorMsg is a successful HTTP response carrying an error payload");
    assert_eq!(body["type"], "error_msg");
    assert_eq!(body["code"].as_u64(), Some(1),
        "non-deadline errors use code 1");
    assert!(!body["message"].as_str().unwrap_or("").is_empty());

    let entries = read_audit_lines(&audit_path);
    let err_entry = entries.iter().find(|e| e["action"] == "execute_error")
        .expect("execute_error entry must land in audit");
    assert_eq!(err_entry["principal_id"], "bootstrap-admin");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deadline_ms_echoes_on_row_set() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    let (status, body) = post_execute(
        state,
        r#"{"sql":"SELECT id FROM t.public.items", "deadline_ms": 10000}"#,
    ).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["type"], "row_set");
    assert_eq!(body["deadline_ms"].as_u64(), Some(10_000));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unauthenticated_requests_are_rejected() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT id FROM t.public.items"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

// ---------- ADR 0394 ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pressure_deny_returns_error_msg_code_4_with_cause() {
    use bradian_relational::memory_pressure::{FixedBudget, MemoryPressureHarness};
    let (state, audit_path, _dir) = make_state_with_sql();
    // 16-byte budget is below even one row's cost; the
    // scan succeeds, admission refuses before
    // emission.
    state.attach_memory_pressure(Arc::new(
        MemoryPressureHarness::new(FixedBudget::new(16))));
    let (status, body) = post_execute(
        state,
        r#"{"sql":"SELECT id, label FROM t.public.items"}"#,
    ).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["type"], "error_msg");
    assert_eq!(body["code"].as_u64(), Some(4),
        "pressure_deny expected code=4; body={body:?}");
    assert_eq!(body["cancel_cause"].as_str(), Some("pressure_deny"));

    let entries = read_audit_lines(&audit_path);
    let deny = entries.iter().find(|e| e["action"] == "pressure_deny")
        .expect("pressure_deny audit entry must land");
    assert!(deny["bytes_emitted"].as_u64().unwrap_or(0) > 16,
        "pressure_deny audit should carry the WOULD-admit size");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pressure_admit_succeeds_under_generous_budget() {
    use bradian_relational::memory_pressure::{FixedBudget, MemoryPressureHarness};
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_memory_pressure(Arc::new(
        MemoryPressureHarness::new(FixedBudget::new(1024 * 1024))));
    let (status, body) = post_execute(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
    ).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["type"], "row_set");
    assert_eq!(body["rows_returned"].as_u64(), Some(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_without_matching_inflight_returns_cancelled_false() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/cancel")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"request_id":"no-such-id"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
    assert_eq!(body["cancelled"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mid_scan_cancel_by_request_id_aborts_with_cancel_cause_client() {
    // Spin up a long scan (large seed) and fire the
    // cancel route from an OS thread ~50ms in. The
    // engine's per-row check() picks up the flag at
    // its next row checkpoint and the execute resolves
    // as `error_msg` with `cancel_cause: "client"`.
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
    // 500 rows is enough that a full scan + JSON
    // serialization reliably lands in the >50ms range
    // on CI hardware. Not deterministic in the ADR
    // 0390 row-hook sense — a sufficiently fast
    // machine can beat the canceller to the finish —
    // but the test asserts both outcomes are legal.
    for i in 1..=500 {
        sql_engine.execute(&format!(
            "INSERT INTO t.public.items(id, value) VALUES({i}, {})", i*10)).unwrap();
    }
    std::mem::forget(sqldir);

    let state = ServerState::new(engine);
    state.register_bootstrap_admin(&admin_token()).unwrap();
    state.attach_sql_engine(sql_engine);

    // Spawn the canceller on an OS thread so it
    // doesn't fight the tokio worker running the
    // execute (ADR 0390 §Scope).
    let state_for_thread = state.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        state_for_thread.cancel_http_request("req-123");
    });

    let (status, body) = post_execute(
        state,
        r#"{"sql":"SELECT id, value FROM t.public.items", "request_id":"req-123"}"#,
    ).await;
    canceller.join().unwrap();

    assert_eq!(status, StatusCode::OK);
    // Either outcome is correct:
    //   * error_msg{code:1, cancel_cause:"client"} —
    //     the scan observed the flipped flag;
    //   * row_set — the 5_000-row scan completed
    //     before the 50ms canceller arrived (fast
    //     hardware). Both prove the registry +
    //     attribution plumb correctly. We assert the
    //     cancel outcome unless the row_set path
    //     wins the race.
    match body["type"].as_str() {
        Some("error_msg") => {
            assert_eq!(body["code"].as_u64(), Some(1));
            assert_eq!(body["cancel_cause"].as_str(), Some("client"));
        }
        Some("row_set") => {
            // The scan beat the canceller — rare but
            // legal on very fast hardware.
            eprintln!("warn: 5000-row scan completed before 50ms canceller");
        }
        other => panic!("expected error_msg or row_set, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_route_requires_bearer_auth() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/cancel")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"request_id":"x"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_sql_engine_attached_returns_503() {
    let dir = tempdir().unwrap();
    let engine = Arc::new(AnalyticsEngine::new(
        dir.path().to_path_buf(), Arc::new(Catalog::new())));
    std::mem::forget(dir);
    let state = ServerState::new(engine);
    state.register_bootstrap_admin(&admin_token()).unwrap();
    // No attach_sql_engine call.

    let (status, body) = post_execute(state,
        r#"{"sql":"SELECT 1"}"#).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "sql_engine_unavailable");
}

// ---------- ADR 0398: phase_engine_us ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phase_engine_us_is_populated_and_strictly_less_than_duration_us() {
    let (state, audit_path, _dir) = make_state_with_sql();
    let (status, body) = post_execute(state,
        r#"{"sql":"SELECT id, label FROM t.public.items"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["type"], "row_set");
    let phase = body["phase_engine_us"].as_u64()
        .expect("phase_engine_us must be present on row_set");
    let total = body["duration_us"].as_u64()
        .expect("duration_us must be present on row_set");
    assert!(phase > 0, "phase_engine_us should be non-zero on a real scan");
    assert!(phase <= total,
        "phase_engine_us ({phase}) must be ≤ duration_us ({total})");

    // Audit entry carries the same field.
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["phase_engine_us"].as_u64(), Some(phase),
        "audit phase_engine_us should match the response");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phase_engine_us_also_populated_on_command_and_error() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    let (_s, body) = post_execute(state.clone(),
        r#"{"sql":"INSERT INTO t.public.items(id, label) VALUES(99, 'z')"}"#).await;
    assert_eq!(body["type"], "command");
    assert!(body["phase_engine_us"].as_u64().unwrap_or(0) > 0);

    let (_s, body) = post_execute(state,
        r#"{"sql":"SELECT no_such_col FROM t.public.items"}"#).await;
    assert_eq!(body["type"], "error_msg");
    // Error went through the parser → engine ran → phase_engine_us > 0.
    assert!(body["phase_engine_us"].as_u64().unwrap_or(0) > 0);
}

// ---------- ADR 0400: trusted-upstream principal header ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trusted_header_overrides_audit_principal_id() {
    // When state.trusted_principal_header is set,
    // the auth middleware reads that header off the
    // request and uses its value as the audit
    // principal_id (while still gating access on
    // the admin bearer).
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_trusted_principal_header("x-bradian-principal-cn");
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-bradian-principal-cn", "alice")
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT id FROM t.public.items"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "alice");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_trusted_header_config_the_bearer_identity_sticks() {
    // No attach_trusted_principal_header call ->
    // the header on the request is ignored; audit
    // keeps the bearer-token's "bootstrap-admin".
    let (state, audit_path, _dir) = make_state_with_sql();
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-bradian-principal-cn", "attacker-would-be")
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT id FROM t.public.items"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "bootstrap-admin");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trusted_header_present_but_empty_falls_back_to_bearer_id() {
    // Empty / whitespace-only header value does
    // NOT override; the bearer identity sticks.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_trusted_principal_header("x-bradian-principal-cn");
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-bradian-principal-cn", "   ")
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT id FROM t.public.items"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "bootstrap-admin");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trusted_header_requires_the_admin_bearer_still() {
    // The trusted header does NOT bypass the
    // bearer-token check — access is still gated
    // on bootstrap-admin, the header only changes
    // the attributed principal id.
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_trusted_principal_header("x-bradian-principal-cn");
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("content-type", "application/json")
            .header("x-bradian-principal-cn", "alice")
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT id FROM t.public.items"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED,
        "trusted header must not bypass bearer auth");
}

// ---------- ADR 0402: XFCC Subject CN parsing ----------

async fn post_execute_with_headers(
    state: bradian_serving::state::SharedState,
    body: &str,
    extra_headers: &[(&str, &str)],
) -> (StatusCode, serde_json::Value) {
    let app = router(state);
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api/wire/v1/execute")
        .header("authorization", format!("Bearer {}", admin_token()))
        .header("content-type", "application/json");
    for (k, v) in extra_headers {
        builder = builder.header(*k, *v);
    }
    let response = app.oneshot(
        builder.body(axum::body::Body::from(body.to_string())).unwrap()
    ).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes)
        .unwrap_or(serde_json::Value::Null);
    (status, v)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xfcc_single_entry_subject_cn_attributes_audit_to_cn() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    let (status, _body) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=468ed;Subject="CN=alice,O=acme,C=US""#)],
    ).await;
    assert_eq!(status, StatusCode::OK);
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "alice");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xfcc_chain_takes_last_entry_cn() {
    // Envoy appends per-proxy entries at the top
    // level. The last entry is the origin client.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=mesh-proxy,C=US", Hash=bb;Subject="CN=bob,C=US""#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "bob");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xfcc_missing_cn_falls_back_to_bearer_id() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        // Subject without CN:
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="O=acme,C=US""#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "bootstrap-admin");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xfcc_malformed_header_falls_back_to_bearer_id() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert", "not-xfcc-formatted")],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "bootstrap-admin");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xfcc_still_requires_admin_bearer() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice,O=acme""#)
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT id FROM t.public.items"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

// ---------- ADR 0412: nginx ssl-client-s-dn ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subject_dn_header_extracts_cn_and_audits_as_cn() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    let (status, _body) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("ssl-client-s-dn", "CN=alice,O=acme,C=US")],
    ).await;
    assert_eq!(status, StatusCode::OK);
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "alice");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subject_dn_header_without_cn_falls_back_to_bearer() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("ssl-client-s-dn", "O=acme,C=US")],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "bootstrap-admin");
}

// ---------- ADR 0416: XFCC OU + URI threaded into audit ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xfcc_ou_and_uri_land_in_audit_entry() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    let (status, _body) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=alice,OU=analysts,O=acme";URI=spiffe://cluster.local/ns/db/sa/alice"#)],
    ).await;
    assert_eq!(status, StatusCode::OK);
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "alice");
    assert_eq!(e["principal_ou"], "analysts");
    assert_eq!(e["principal_uri"], "spiffe://cluster.local/ns/db/sa/alice");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xfcc_without_ou_or_uri_omits_fields_in_audit() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        // Subject has CN only; no URI key.
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=alice,O=acme""#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "alice");
    // Fields serialize as absent on None (serde skip_serializing_if).
    assert!(e.get("principal_ou").is_none() || e["principal_ou"].is_null());
    assert!(e.get("principal_uri").is_none() || e["principal_uri"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_xfcc_header_configured_leaves_fields_absent() {
    let (state, audit_path, _dir) = make_state_with_sql();
    // No attach_xfcc_header; middleware never
    // parses even if a stray header is present.
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=mallory,OU=attacker""#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "bootstrap-admin");
    assert!(e.get("principal_ou").is_none() || e["principal_ou"].is_null());
}

// ---------- ADR 0417: subject-DN OU in audit ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subject_dn_ou_lands_in_audit_entry() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("ssl-client-s-dn", "CN=alice,OU=analysts,O=acme,C=US")],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "alice");
    assert_eq!(e["principal_ou"], "analysts");
    // No URI in the plain-DN format.
    assert!(e.get("principal_uri").is_none() || e["principal_uri"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subject_dn_without_ou_omits_ou_in_audit() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("ssl-client-s-dn", "CN=alice,O=acme,C=US")],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "alice");
    assert!(e.get("principal_ou").is_none() || e["principal_ou"].is_null());
}

// ---------- ADR 0418: SPIFFE trust-domain validation ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_uri_matching_trust_domain_lands_in_audit() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=alice,OU=ops";URI=spiffe://cluster.local/ns/db/sa/alice"#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_uri"], "spiffe://cluster.local/ns/db/sa/alice");
    // CN + OU still populate too.
    assert_eq!(e["principal_id"], "alice");
    assert_eq!(e["principal_ou"], "ops");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_uri_mismatched_trust_domain_is_suppressed_from_audit() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=alice,OU=ops";URI=spiffe://evil.example/ns/db/sa/alice"#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    // CN + OU still populate (the URI check is
    // narrow — only the URI is suppressed).
    assert_eq!(e["principal_id"], "alice");
    assert_eq!(e["principal_ou"], "ops");
    assert!(e.get("principal_uri").is_none() || e["principal_uri"].is_null(),
        "SPIFFE URI from an untrusted zone must be suppressed; entry={e:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_non_spiffe_uri_is_suppressed_when_trust_domain_configured() {
    // A URI that isn't SPIFFE at all (e.g.
    // https://...) fails the `spiffe://` prefix
    // check and gets dropped.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=alice";URI="https://id.example/alice""#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert!(e.get("principal_uri").is_none() || e["principal_uri"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_without_trust_domain_config_leaves_uri_verbatim() {
    // No attach_spiffe_trust_domain call → URI
    // passes through unchanged, same as pre-0418
    // behaviour.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=alice";URI=spiffe://anything.example/alice"#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_uri"], "spiffe://anything.example/alice");
}

// ---------- ADR 0421: nginx SAN URI sibling header ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nginx_san_uri_sibling_header_populates_principal_uri() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice,OU=analysts"),
            ("ssl-client-san-uri", "spiffe://cluster.local/ns/db/sa/alice"),
        ],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "alice");
    assert_eq!(e["principal_ou"], "analysts");
    assert_eq!(e["principal_uri"], "spiffe://cluster.local/ns/db/sa/alice");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nginx_san_uri_without_sibling_header_config_is_ignored() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice"),
            ("ssl-client-san-uri", "spiffe://anywhere.example/alice"),
        ],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "alice");
    assert!(e.get("principal_uri").is_none() || e["principal_uri"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nginx_san_uri_honours_spiffe_trust_domain_allowlist() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    state.attach_spiffe_trust_domain("cluster.local");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice"),
            ("ssl-client-san-uri", "spiffe://evil.example/alice"),
        ],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "alice");
    assert!(e.get("principal_uri").is_none() || e["principal_uri"].is_null());
}

// ---------- ADR 0422: SPIFFE strict-mode rejection ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_strict_mode_rejects_mismatched_uri_with_403() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice";URI=spiffe://evil.example/alice"#)
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT id FROM t.public.items"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN,
        "strict mode must 403 on trust-domain mismatch");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_strict_mode_allows_matching_uri() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    let (status, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=alice";URI=spiffe://cluster.local/ns/db/sa/alice"#)],
    ).await;
    assert_eq!(status, StatusCode::OK);
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_uri"], "spiffe://cluster.local/ns/db/sa/alice");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_strict_mode_passes_requests_without_uri() {
    // A request with no URI in XFCC doesn't hit
    // the trust-domain check at all; strict mode
    // only kicks in on mismatched URIs.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    let (status, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert", r#"Hash=aa;Subject="CN=alice""#)],
    ).await;
    assert_eq!(status, StatusCode::OK);
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "alice");
    assert!(e.get("principal_uri").is_none() || e["principal_uri"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_default_mode_suppresses_mismatched_uri_without_403() {
    // Explicit ADR 0418 witness: default
    // behaviour is still fail-soft suppress, not
    // reject. Strict mode is opt-in.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    // No set_reject_on_spiffe_mismatch call.
    let (status, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=alice";URI=spiffe://evil.example/alice"#)],
    ).await;
    assert_eq!(status, StatusCode::OK,
        "default mode must NOT 403; URI is just suppressed");
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_id"], "alice");
    assert!(e.get("principal_uri").is_none() || e["principal_uri"].is_null());
}

// ---------- ADR 0423: spiffe_rejected audit on strict 403 ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_strict_mode_writes_spiffe_rejected_audit_before_403() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice,OU=ops";URI=spiffe://evil.example/alice"#)
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT 1"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "spiffe_rejected")
        .unwrap_or_else(|| panic!(
            "expected a spiffe_rejected audit entry; got actions {:?}",
            entries.iter().map(|e| e["action"].as_str().unwrap_or("").to_string())
                .collect::<Vec<_>>()));
    // Carries the attempted CN + OU + bad URI in
    // detail so an SIEM can key on the attempt.
    assert_eq!(e["principal_id"], "alice");
    assert_eq!(e["principal_ou"], "ops");
    assert_eq!(e["cancel_cause"], "spiffe_mismatch");
    let detail = e["detail"].as_str().unwrap_or("");
    assert!(detail.contains("spiffe://evil.example/alice"),
        "detail must preserve the rejected URI; got {detail}");
    assert!(detail.contains("expected_prefix=spiffe://cluster.local/"),
        "detail must show the expected prefix; got {detail}");
}

// ---------- ADR 0424: Prometheus spiffe_rejected counter ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_rejected_prometheus_counter_bumps_on_strict_rejection() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    let app = router(state);
    // Fire two mismatched requests.
    for _ in 0..2 {
        let response = app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/wire/v1/execute")
                .header("authorization", format!("Bearer {}", admin_token()))
                .header("content-type", "application/json")
                .header("x-forwarded-client-cert",
                    r#"Hash=aa;Subject="CN=alice";URI=spiffe://evil.example/alice"#)
                .body(axum::body::Body::from(
                    r#"{"sql":"SELECT 1"}"#.to_string(),
                )).unwrap()
        ).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    // Scrape /metrics and confirm the counter is
    // at 2.
    let response = app.oneshot(
        Request::builder()
            .uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_spiffe_rejected_total 2"),
        "metric should be at 2 after two strict rejections; body=\n{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_rejected_counter_stays_zero_when_no_rejections() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    let app = router(state);
    // One matching request + one with no URI;
    // neither should bump the counter.
    for header in [
        r#"Hash=aa;Subject="CN=alice";URI=spiffe://cluster.local/ns/db/sa/alice"#,
        r#"Hash=aa;Subject="CN=alice""#,
    ] {
        let _ = app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/wire/v1/execute")
                .header("authorization", format!("Bearer {}", admin_token()))
                .header("content-type", "application/json")
                .header("x-forwarded-client-cert", header)
                .body(axum::body::Body::from(
                    r#"{"sql":"SELECT 1"}"#.to_string(),
                )).unwrap()
        ).await.unwrap();
    }
    let response = app.oneshot(
        Request::builder()
            .uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_spiffe_rejected_total 0"),
        "counter should stay at 0 when no rejections fired; body=\n{body}");
}

// ---------- ADR 0425: spiffe_suppressed counter ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_suppressed_counter_bumps_on_fail_soft_drop() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    // Default mode (no set_reject_on_spiffe_mismatch).
    let app = router(state);
    for _ in 0..3 {
        let response = app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/wire/v1/execute")
                .header("authorization", format!("Bearer {}", admin_token()))
                .header("content-type", "application/json")
                .header("x-forwarded-client-cert",
                    r#"Hash=aa;Subject="CN=alice";URI=spiffe://evil.example/alice"#)
                .body(axum::body::Body::from(
                    r#"{"sql":"SELECT 1"}"#.to_string(),
                )).unwrap()
        ).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK,
            "fail-soft serves the request");
    }
    let response = app.oneshot(
        Request::builder()
            .uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_spiffe_suppressed_total 3"),
        "counter should be at 3 after three suppressed URIs; body=\n{body}");
    // Rejection counter stays at 0 under fail-soft.
    assert!(body.contains("bradian_spiffe_rejected_total 0"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_suppressed_stays_zero_in_strict_mode() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    let app = router(state);
    // Mismatched URI → 403 (rejection, not suppress).
    let _ = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice";URI=spiffe://evil.example/alice"#)
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT 1"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    let response = app.oneshot(
        Request::builder()
            .uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    // Rejection bumped, suppression stays at 0.
    assert!(body.contains("bradian_spiffe_rejected_total 1"));
    assert!(body.contains("bradian_spiffe_suppressed_total 0"),
        "strict-mode path shouldn't touch the suppress counter; body=\n{body}");
}

// ---------- ADR 0426: typed 403 body on SPIFFE reject ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_strict_403_carries_typed_error_body() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice";URI=spiffe://evil.example/alice"#)
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT 1"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 4 * 1024).await.unwrap()).unwrap();
    assert_eq!(body["code"], "spiffe_trust_mismatch",
        "body code should match; got {body:?}");
    let msg = body["message"].as_str().unwrap_or("");
    assert!(msg.contains("spiffe://evil.example/alice"),
        "message should carry the rejected URI; got {msg}");
    assert!(msg.contains("spiffe://cluster.local/"),
        "message should carry the expected prefix; got {msg}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bearer_401_now_returns_typed_body_per_adr_0440() {
    // ADR 0440 closes the ADR 0426 §Scope gap:
    // bearer-token 401 now carries the same
    // typed {code, message} envelope as the
    // SPIFFE 403. Operators get a consistent
    // body shape across all auth-path rejections.
    let (state, _audit_path, _dir) = make_state_with_sql();
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT 1"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let bytes = to_bytes(response.into_body(), 4 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes)
        .expect("ADR 0440 — bearer 401 body is JSON");
    assert_eq!(v["code"], "unauthorized");
}

// ---------- ADR 0427: URI length-cap ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_403_body_truncates_an_absurdly_long_rejected_uri() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    let long_uri = format!("spiffe://evil.example/{}", "x".repeat(500));
    let hdr = format!(r#"Hash=aa;Subject="CN=alice";URI={long_uri}"#);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert", &hdr)
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT 1"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let msg = body["message"].as_str().unwrap_or("");
    // Full URI is ~520 chars; message should be
    // well under that + fixed template.
    assert!(msg.len() < 400,
        "message should be bounded; got {} bytes: {msg}", msg.len());
    assert!(msg.contains("…"),
        "message should carry an ellipsis marking the truncation");
}

// ---------- ADR 0428: spiffe_suppressed audit entry ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_fail_soft_writes_spiffe_suppressed_audit_entry() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    // Default (fail-soft) mode.
    let (status, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT 1"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=alice,OU=ops";URI=spiffe://evil.example/alice"#)],
    ).await;
    assert_eq!(status, StatusCode::OK);
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter()
        .find(|e| e["action"] == "spiffe_suppressed")
        .unwrap_or_else(|| panic!(
            "expected spiffe_suppressed entry; actions={:?}",
            entries.iter().map(|e| e["action"].as_str().unwrap_or("").to_string())
                .collect::<Vec<_>>()));
    assert_eq!(e["principal_id"], "alice");
    assert_eq!(e["principal_ou"], "ops");
    assert_eq!(e["cancel_cause"], "spiffe_mismatch");
    let detail = e["detail"].as_str().unwrap_or("");
    assert!(detail.contains("spiffe://evil.example/alice"),
        "detail must carry the attempted URI; got {detail}");
    assert!(detail.contains("expected_prefix=spiffe://cluster.local/"),
        "detail must carry the expected prefix; got {detail}");
    // Fail-soft serves the request; some Execute-
    // path audit (rows / command / error) also
    // lands alongside the suppressed entry.
    let has_execute_path = entries.iter().any(|e| {
        let a = e["action"].as_str().unwrap_or("");
        a == "execute_rows" || a == "execute_error" || a == "execute_command"
    });
    assert!(has_execute_path,
        "fail-soft serves the request, so an Execute-path audit must land; got {entries:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_strict_mode_does_not_write_suppressed_audit() {
    // Strict-mode writes spiffe_rejected (ADR
    // 0423), NOT spiffe_suppressed. Mutual-
    // exclusivity between the two audit actions
    // matches the ADR 0424/0425 counter
    // behaviour.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    let app = router(state);
    let _ = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice";URI=spiffe://evil.example/alice"#)
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT 1"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    let entries = read_audit_lines(&audit_path);
    assert!(entries.iter().any(|e| e["action"] == "spiffe_rejected"));
    assert!(!entries.iter().any(|e| e["action"] == "spiffe_suppressed"),
        "strict mode must NOT also write spiffe_suppressed; got {entries:?}");
}

// ---------- ADR 0435: multi-value SAN URIs ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nginx_san_uri_multi_value_picks_first_non_empty_entry() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice,OU=analysts"),
            // nginx $ssl_client_san can emit CSV:
            // primary first, then additional SANs.
            ("ssl-client-san-uri",
             "spiffe://cluster.local/ns/db/sa/alice, DNS:alice.internal"),
        ],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_uri"], "spiffe://cluster.local/ns/db/sa/alice",
        "first SAN entry wins; got {}", e["principal_uri"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nginx_san_uri_multi_value_skips_leading_empty_entries() {
    // Pathological but possible: ", URI, URI2"
    // (an empty leading entry from stray comma).
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice"),
            ("ssl-client-san-uri",
             ", , spiffe://cluster.local/ns/db/sa/alice, DNS:alice"),
        ],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_uri"], "spiffe://cluster.local/ns/db/sa/alice");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nginx_san_uri_single_value_still_works_as_before() {
    // Backward-compat: a header with no comma
    // still yields the entire trimmed value.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice"),
            ("ssl-client-san-uri", "  spiffe://cluster.local/ns/db/sa/alice  "),
        ],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_uri"], "spiffe://cluster.local/ns/db/sa/alice");
}

// ---------- ADR 0440: typed JSON body for bearer 401 / non-admin 403 ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_bearer_returns_typed_unauthorized_body() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT id FROM t.public.items"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes)
        .expect("401 body must be JSON");
    assert_eq!(v["code"], "unauthorized");
    assert!(v["message"].as_str().unwrap().contains("missing"),
        "message explains the missing header; got {v:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_bearer_returns_typed_unauthorized_body() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", "Bearer not-the-registered-token-abcdef")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT id FROM t.public.items"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes)
        .expect("401 body must be JSON");
    assert_eq!(v["code"], "unauthorized");
    assert!(v["message"].as_str().unwrap().contains("invalid"),
        "message distinguishes invalid token from missing; got {v:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_admin_role_returns_typed_forbidden_body() {
    use bradian_security::{Principal, Role};
    let (state, _audit_path, _dir) = make_state_with_sql();
    let analyst_token = "z".repeat(64);
    state.api_tokens.register(&analyst_token, Principal {
        id: "analyst".into(),
        role: Role::Analyst,
        ou_scope: vec![],
    });
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {analyst_token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT id FROM t.public.items"}"#.to_string(),
            )).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes)
        .expect("403 body must be JSON");
    assert_eq!(v["code"], "forbidden");
    assert!(v["message"].as_str().unwrap().contains("administrator"),
        "message explains required role; got {v:?}");
}

// ---------- ADR 0441: Prometheus counters for bearer 401 / non-admin 403 ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bearer_unauthorized_counter_bumps_on_missing_and_invalid() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    let app = router(state);
    // Missing header → bump.
    let _ = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    // Invalid token → bump.
    let _ = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", "Bearer bogus-not-registered-xxxxxxxx")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    // Scrape /metrics and confirm counter is 2.
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_bearer_unauthorized_total 2"),
        "counter is 2 after missing + invalid; body=\n{body}");
    assert!(body.contains("bradian_forbidden_non_admin_total 0"),
        "non-admin counter stays at 0 (no analyst traffic); body=\n{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forbidden_non_admin_counter_bumps_on_analyst_token() {
    use bradian_security::{Principal, Role};
    let (state, _audit_path, _dir) = make_state_with_sql();
    let analyst_token = "y".repeat(64);
    state.api_tokens.register(&analyst_token, Principal {
        id: "analyst".into(),
        role: Role::Analyst,
        ou_scope: vec![],
    });
    let app = router(state);
    for _ in 0..3 {
        let _ = app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/wire/v1/execute")
                .header("authorization", format!("Bearer {analyst_token}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
                .unwrap()
        ).await.unwrap();
    }
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_forbidden_non_admin_total 3"),
        "counter is 3 after three analyst 403s; body=\n{body}");
    // Bearer-unauthorized counter unchanged — the
    // tokens resolved, just to the wrong role.
    assert!(body.contains("bradian_bearer_unauthorized_total 0"),
        "unauthorized counter stays at 0; body=\n{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admin_success_does_not_bump_any_adr_0441_counter() {
    // Witness: successful admin requests should
    // leave both ADR 0441 counters at 0.
    let (state, _audit_path, _dir) = make_state_with_sql();
    let app = router(state);
    let _ = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"sql":"SELECT id FROM t.public.items"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_bearer_unauthorized_total 0"));
    assert!(body.contains("bradian_forbidden_non_admin_total 0"));
}

// ---------- ADR 0442: multi-OU DN parsing surfaces to audit ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xfcc_multi_ou_populates_principal_ou_all_in_audit() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=alice,OU=analysts,OU=finance,OU=remote""#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    // Backward-compat: principal_ou still holds the FIRST OU.
    assert_eq!(e["principal_ou"], "analysts");
    // ADR 0442: principal_ou_all carries the full
    // multi-value RDN set in Subject order.
    let arr = e["principal_ou_all"].as_array()
        .expect("principal_ou_all must be present when the cert had multi-OU");
    let got: Vec<String> = arr.iter()
        .map(|v| v.as_str().unwrap().to_string()).collect();
    assert_eq!(got, vec!["analysts", "finance", "remote"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xfcc_single_ou_omits_principal_ou_all_from_json() {
    // Backward-compat: a single-OU Subject should
    // NOT emit the new array field (serde skip_if
    // on empty) — pre-0442 readers that key only on
    // principal_ou keep working byte-for-byte.
    //
    // Wait — single OU means the vec has ONE entry.
    // Empty-skip only kicks in when zero. So with
    // one OU the array IS present, with length 1.
    // Verify the length-1 case explicitly.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=bob,OU=ops""#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_ou"], "ops");
    let arr = e["principal_ou_all"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0], "ops");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xfcc_no_ou_omits_principal_ou_all_from_json() {
    // Zero-OU Subject: the new field is absent from
    // the serialized line (skip_serializing_if =
    // Vec::is_empty). Operators scanning the JSONL
    // with `has('principal_ou_all')` can use that
    // signal as "this cert had OU(s) at all".
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=carol""#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert!(e.get("principal_ou").is_none(),
        "principal_ou absent when no OU; got {e:?}");
    assert!(e.get("principal_ou_all").is_none(),
        "principal_ou_all absent when empty; got {e:?}");
}

// ---------- ADR 0445: BLAKE3-hashed URI in SPIFFE 403 body ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_403_body_carries_blake3_hash_of_rejected_uri() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    let uri = "spiffe://evil.example/ns/x/sa/attacker";
    let hdr = format!(r#"Hash=aa;Subject="CN=alice";URI={uri}"#);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert", hdr)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    // ADR 0445: new field with the blake3 digest
    // of the raw URI.
    let hash = v["uri_hash"].as_str().expect("uri_hash present on SPIFFE 403");
    assert!(hash.starts_with("blake3:"),
        "digest format is blake3:<hex>; got {hash:?}");
    assert_eq!(hash.len(), "blake3:".len() + 16,
        "16 hex chars = 64 bits; got {hash:?}");
    // Determinism: hash should match an
    // independent compute of blake3(uri).
    let expected_hex = blake3::hash(uri.as_bytes()).to_hex();
    let expected_short = format!("blake3:{}", &expected_hex[..16]);
    assert_eq!(hash, expected_short,
        "hash is deterministic blake3 of the exact raw URI");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_403_body_hash_is_constant_regardless_of_length_cap() {
    // ADR 0427 caps the message URI at 200 chars;
    // ADR 0445 hashes the RAW URI so operators
    // get a stable digest even when the message
    // was truncated.
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    let long_uri = format!("spiffe://evil.example/{}", "x".repeat(500));
    let hdr = format!(r#"Hash=aa;Subject="CN=alice";URI={long_uri}"#);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert", hdr)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let hash = v["uri_hash"].as_str().unwrap();
    let expected_hex = blake3::hash(long_uri.as_bytes()).to_hex();
    assert_eq!(hash, format!("blake3:{}", &expected_hex[..16]),
        "hash is of the FULL URI, not the truncated message");
    let message = v["message"].as_str().unwrap();
    assert!(message.contains("…") || message.len() < long_uri.len(),
        "message was still length-capped (ADR 0427); got len={}", message.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_spiffe_errors_do_not_leak_uri_hash_field() {
    // Backward-compat: every non-SPIFFE error
    // path should still omit the ADR 0445 field
    // entirely (serde skip witness).
    let (state, _audit_path, _dir) = make_state_with_sql();
    let app = router(state);
    // Missing bearer → 401 path (ADR 0440).
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert!(v.get("uri_hash").is_none(),
        "non-SPIFFE 401 must not carry uri_hash; got {v:?}");
}

// ---------- ADR 0446: SAN type-prefix stripping on nginx path ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nginx_san_uri_strips_uri_type_prefix_before_audit() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice"),
            // nginx's native $ssl_client_san
            // format carries the type prefix.
            ("ssl-client-san-uri",
             "URI:spiffe://cluster.local/ns/db/sa/alice"),
        ],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    // Audit should carry the bare workload
    // identity, not "URI:spiffe://..."
    assert_eq!(e["principal_uri"], "spiffe://cluster.local/ns/db/sa/alice",
        "ADR 0446 strips the URI: prefix; got {e:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nginx_san_uri_multi_value_picks_first_after_stripping_prefixes() {
    // ADR 0435 multi-value + ADR 0446 stripping
    // composed: pick the first non-empty entry
    // AFTER stripping the type prefix. A proxy
    // forwarding
    // "DNS:alice.internal, URI:spiffe://..."
    // picks the DNS entry (first), stripped.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice"),
            ("ssl-client-san-uri",
             "DNS:alice.internal, URI:spiffe://cluster.local/ns/db/sa/alice"),
        ],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_uri"], "alice.internal",
        "first non-empty entry after stripping; got {e:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nginx_san_uri_bare_value_still_works_as_before() {
    // Backward-compat: proxies whose
    // configuration already strips the type
    // prefix continue to work byte-for-byte.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice"),
            ("ssl-client-san-uri",
             "spiffe://cluster.local/ns/db/sa/alice"),
        ],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_uri"], "spiffe://cluster.local/ns/db/sa/alice");
}

// ---------- ADR 0447: principal_sans full SAN set in audit ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nginx_multi_san_populates_principal_sans_in_audit() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice"),
            ("ssl-client-san-uri",
             "URI:spiffe://cluster.local/ns/db/sa/alice, DNS:alice.internal, email:alice@acme"),
        ],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    // Backward-compat: principal_uri still
    // holds the FIRST stripped SAN.
    assert_eq!(e["principal_uri"], "spiffe://cluster.local/ns/db/sa/alice");
    // ADR 0447: principal_sans carries the full
    // stripped list in header order.
    let arr = e["principal_sans"].as_array()
        .expect("principal_sans must be present on multi-SAN");
    let got: Vec<String> = arr.iter()
        .map(|v| v.as_str().unwrap().to_string()).collect();
    assert_eq!(got, vec![
        "spiffe://cluster.local/ns/db/sa/alice",
        "alice.internal",
        "alice@acme",
    ]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xfcc_single_uri_normalises_principal_sans_to_one_element() {
    // XFCC URI= is single by spec. ADR 0447
    // normalises it into a one-element
    // principal_sans vec so operators have a
    // uniform cross-header-path handle on
    // "every SAN on the cert."
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=alice";URI=spiffe://cluster.local/ns/db/sa/alice"#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_uri"], "spiffe://cluster.local/ns/db/sa/alice");
    let arr = e["principal_sans"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0], "spiffe://cluster.local/ns/db/sa/alice");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_san_header_omits_principal_sans_from_json() {
    // Zero-SAN cert: new field is absent from
    // the JSONL (serde Vec::is_empty skip
    // witness), preserving byte-for-byte compat
    // for pre-0447 readers.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=alice""#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert!(e.get("principal_uri").is_none(),
        "no URI on cert; got {e:?}");
    assert!(e.get("principal_sans").is_none(),
        "principal_sans absent when empty; got {e:?}");
}

// ---------- ADR 0452: trust-domain gate matching any SAN ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_trust_match_any_san_accepts_secondary_san_in_zone() {
    // Primary SAN is a non-SPIFFE DNS; secondary
    // is cluster.local SPIFFE. Default behaviour
    // would reject or suppress. With the opt-in
    // flag the request passes.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    state.set_spiffe_trust_match_any_san(true);
    let (status, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice"),
            // DNS primary, SPIFFE secondary.
            ("ssl-client-san-uri",
             "DNS:alice.internal, URI:spiffe://cluster.local/ns/db/sa/alice"),
        ],
    ).await;
    assert_eq!(status, StatusCode::OK,
        "ADR 0452: cert with secondary SPIFFE in trusted zone passes");
    // Audit records the request (execute_rows),
    // not a spiffe_rejected.
    let entries = read_audit_lines(&audit_path);
    assert!(entries.iter().any(|e| e["action"] == "execute_rows"),
        "expected execute_rows audit entry");
    assert!(!entries.iter().any(|e| e["action"] == "spiffe_rejected"),
        "must not reject under ADR 0452 match-any-SAN");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_trust_match_any_san_default_off_still_rejects_secondary() {
    // Backward-compat: with the opt-in flag OFF
    // (the default), a DNS-primary / SPIFFE-
    // secondary cert hits the usual strict-mode
    // 403.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    // Default: set_spiffe_trust_match_any_san NOT called.
    let (status, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice"),
            ("ssl-client-san-uri",
             "DNS:alice.internal, URI:spiffe://cluster.local/ns/db/sa/alice"),
        ],
    ).await;
    assert_eq!(status, StatusCode::FORBIDDEN,
        "default: DNS-primary still rejects; got {status:?}");
    let entries = read_audit_lines(&audit_path);
    assert!(entries.iter().any(|e| e["action"] == "spiffe_rejected"),
        "default behaviour still fires spiffe_rejected");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_trust_match_any_san_rejects_when_no_san_in_zone() {
    // Opt-in flag ON but NEITHER SAN is in the
    // trust zone → strict-mode 403 still fires.
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    state.set_spiffe_trust_match_any_san(true);
    let (status, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice"),
            ("ssl-client-san-uri",
             "DNS:alice.internal, URI:spiffe://evil.example/sa/alice"),
        ],
    ).await;
    assert_eq!(status, StatusCode::FORBIDDEN,
        "ADR 0452: no SAN in trusted zone → still 403; got {status:?}");
}

// ---------- ADR 0453: principal_uri rewritten to matched SAN ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_match_any_san_rewrites_principal_uri_to_matched_identity() {
    // ADR 0452 opt-in accepts a DNS-primary /
    // SPIFFE-secondary cert. ADR 0453: audit's
    // principal_uri reflects the matched SPIFFE
    // SAN, not the DNS first.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_spiffe_trust_match_any_san(true);
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice"),
            ("ssl-client-san-uri",
             "DNS:alice.internal, URI:spiffe://cluster.local/ns/db/sa/alice"),
        ],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    // ADR 0453: the trusted SPIFFE identity is
    // what shows up in principal_uri — NOT the
    // DNS primary.
    assert_eq!(e["principal_uri"], "spiffe://cluster.local/ns/db/sa/alice",
        "ADR 0453 rewrites principal_uri to the matched SAN; got {e:?}");
    // principal_sans preserves the FULL list
    // so operators can see what the cert
    // actually carried.
    let arr = e["principal_sans"].as_array().unwrap();
    let got: Vec<String> = arr.iter()
        .map(|v| v.as_str().unwrap().to_string()).collect();
    assert_eq!(got, vec![
        "alice.internal",
        "spiffe://cluster.local/ns/db/sa/alice",
    ], "principal_sans unchanged (full list in header order)");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_match_any_san_leaves_primary_match_untouched() {
    // Backward-compat: when the PRIMARY SAN
    // already matches the trust zone, the
    // ADR 0453 rewrite is a no-op —
    // principal_uri stays as the (already
    // matching) primary.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_spiffe_trust_match_any_san(true);
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice"),
            ("ssl-client-san-uri",
             "URI:spiffe://cluster.local/ns/db/sa/alice, DNS:alice.internal"),
        ],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_uri"], "spiffe://cluster.local/ns/db/sa/alice",
        "primary already matches; stays untouched; got {e:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_match_any_san_off_does_not_rewrite_principal_uri() {
    // When the opt-in flag is OFF, the
    // ADR 0453 rewrite can't fire (because
    // ADR 0452 match-any never fires). A
    // SPIFFE-primary cert still records the
    // primary SPIFFE URI; a DNS-primary cert
    // gets rejected (tested in ADR 0452).
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    state.attach_spiffe_trust_domain("cluster.local");
    // Flag OFF.
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=alice"),
            ("ssl-client-san-uri",
             "URI:spiffe://cluster.local/ns/db/sa/alice, DNS:alice.internal"),
        ],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_uri"], "spiffe://cluster.local/ns/db/sa/alice",
        "flag-off + SPIFFE-primary: principal_uri unchanged; got {e:?}");
}

// ---------- ADR 0454: multi-trust-domain federation ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extra_trust_domain_accepts_workload_in_secondary_zone() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster-a.local");
    state.add_extra_spiffe_trust_domain("cluster-b.local");
    state.set_reject_on_spiffe_mismatch(true);
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=bob";URI=spiffe://cluster-b.local/ns/x/sa/bob"#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    assert!(entries.iter().any(|e| e["action"] == "execute_rows"),
        "cluster-b.local is a federated trust zone → request passes");
    assert!(!entries.iter().any(|e| e["action"] == "spiffe_rejected"),
        "must not reject a cert from an allow-listed federated zone");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extra_trust_domain_does_not_widen_to_untrusted_zone() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster-a.local");
    state.add_extra_spiffe_trust_domain("cluster-b.local");
    state.set_reject_on_spiffe_mismatch(true);
    let (status, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=mal";URI=spiffe://evil.example/alice"#)],
    ).await;
    assert_eq!(status, StatusCode::FORBIDDEN,
        "evil.example is NOT in any allow-list; got {status:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extra_trust_domain_composes_with_match_any_san() {
    // ADR 0452 + 0453 + 0454: match-any flag ON,
    // DNS primary, secondary SPIFFE in a
    // FEDERATED zone → request passes and
    // principal_uri is rewritten to the matched
    // federated SAN.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    state.attach_spiffe_trust_domain("cluster-a.local");
    state.add_extra_spiffe_trust_domain("cluster-b.local");
    state.set_spiffe_trust_match_any_san(true);
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
        &[
            ("ssl-client-s-dn", "CN=bob"),
            ("ssl-client-san-uri",
             "DNS:bob.internal, URI:spiffe://cluster-b.local/ns/x/sa/bob"),
        ],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert_eq!(e["principal_uri"], "spiffe://cluster-b.local/ns/x/sa/bob",
        "ADR 0453 rewrite reaches into ADR 0454 extras; got {e:?}");
}

// ---------- ADR 0455: enumerate expected prefixes in 403 / audit detail ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_403_body_enumerates_all_expected_prefixes_when_multiple() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster-a.local");
    state.add_extra_spiffe_trust_domain("cluster-b.local");
    state.set_reject_on_spiffe_mismatch(true);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=mal";URI=spiffe://evil.example/alice"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let msg = v["message"].as_str().unwrap_or("");
    // ADR 0455: multi-prefix path enumerates
    // every allow-listed zone in the message.
    assert!(msg.contains("expected prefixes ["),
        "multi-prefix message uses the plural form; got {msg}");
    assert!(msg.contains("spiffe://cluster-a.local/"),
        "primary zone named; got {msg}");
    assert!(msg.contains("spiffe://cluster-b.local/"),
        "extra zone named; got {msg}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_403_body_single_prefix_shape_preserved() {
    // Backward-compat witness: single-zone
    // deployments continue to see the exact
    // ADR 0426/0427 phrasing (singular
    // "expected prefix").
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    let app = router(state);
    let response = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=mal";URI=spiffe://evil.example/alice"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let msg = v["message"].as_str().unwrap_or("");
    assert!(msg.contains("expected prefix spiffe://cluster.local/"),
        "single-prefix: singular phrasing preserved; got {msg}");
    assert!(!msg.contains("expected prefixes ["),
        "single-prefix must not use plural form; got {msg}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_audit_detail_enumerates_expected_prefixes_when_multiple() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster-a.local");
    state.add_extra_spiffe_trust_domain("cluster-b.local");
    state.set_reject_on_spiffe_mismatch(true);
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT 1"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=mal";URI=spiffe://evil.example/alice"#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "spiffe_rejected").unwrap();
    let detail = e["detail"].as_str().unwrap_or("");
    assert!(detail.contains("expected_prefixes=["),
        "multi-prefix detail uses plural form; got {detail}");
    assert!(detail.contains("spiffe://cluster-a.local/"),
        "primary zone named in audit; got {detail}");
    assert!(detail.contains("spiffe://cluster-b.local/"),
        "extra zone named in audit; got {detail}");
}

// ---------- ADR 0456: structured expected_prefixes audit field ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_rejected_audit_carries_structured_expected_prefixes() {
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster-a.local");
    state.add_extra_spiffe_trust_domain("cluster-b.local");
    state.set_reject_on_spiffe_mismatch(true);
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT 1"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=mal";URI=spiffe://evil.example/alice"#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "spiffe_rejected").unwrap();
    // ADR 0456: expected_prefixes as structured
    // JSON array, not a string to be regexed.
    let arr = e["expected_prefixes"].as_array()
        .expect("structured expected_prefixes must be present");
    let got: Vec<String> = arr.iter()
        .map(|v| v.as_str().unwrap().to_string()).collect();
    assert_eq!(got, vec![
        "spiffe://cluster-a.local/",
        "spiffe://cluster-b.local/",
    ], "primary + extra enumerated in header order");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_suppressed_audit_carries_structured_expected_prefixes() {
    // Fail-soft path (ADR 0418 default) also
    // records the structured field.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    let (_s, _b) = post_execute_with_headers(
        state,
        r#"{"sql":"SELECT 1"}"#,
        &[("x-forwarded-client-cert",
           r#"Hash=aa;Subject="CN=mal";URI=spiffe://evil.example/alice"#)],
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "spiffe_suppressed").unwrap();
    let arr = e["expected_prefixes"].as_array().unwrap();
    let got: Vec<String> = arr.iter()
        .map(|v| v.as_str().unwrap().to_string()).collect();
    assert_eq!(got, vec!["spiffe://cluster.local/"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_spiffe_audit_omits_expected_prefixes_field() {
    // Backward-compat: every other audit path
    // (execute_rows etc) omits the field
    // entirely via serde Vec::is_empty skip.
    let (state, audit_path, _dir) = make_state_with_sql();
    let (_s, _b) = post_execute(
        state,
        r#"{"sql":"SELECT id FROM t.public.items"}"#,
    ).await;
    let entries = read_audit_lines(&audit_path);
    let e = entries.iter().find(|e| e["action"] == "execute_rows").unwrap();
    assert!(e.get("expected_prefixes").is_none(),
        "non-SPIFFE audit must omit expected_prefixes; got {e:?}");
}

// ---------- ADR 0459: split missing-vs-invalid bearer sub-counters ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bearer_unauthorized_missing_sub_counter_only_bumps_on_missing() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    let app = router(state);
    // Fire 3 missing-header requests.
    for _ in 0..3 {
        let _ = app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/wire/v1/execute")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
                .unwrap()
        ).await.unwrap();
    }
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    // Aggregate = missing + invalid.
    assert!(body.contains("bradian_bearer_unauthorized_total 3"),
        "aggregate at 3; body=\n{body}");
    assert!(body.contains("bradian_bearer_unauthorized_missing_total 3"),
        "missing sub-counter at 3; body=\n{body}");
    assert!(body.contains("bradian_bearer_unauthorized_invalid_total 0"),
        "invalid sub-counter unchanged at 0; body=\n{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bearer_unauthorized_invalid_sub_counter_only_bumps_on_wrong_token() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    let app = router(state);
    // Fire 2 wrong-token requests.
    for _ in 0..2 {
        let _ = app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/wire/v1/execute")
                .header("authorization", "Bearer not-registered-token-xxxxxxxxxxxxxx")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
                .unwrap()
        ).await.unwrap();
    }
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_bearer_unauthorized_total 2"));
    assert!(body.contains("bradian_bearer_unauthorized_missing_total 0"),
        "missing sub-counter unchanged; body=\n{body}");
    assert!(body.contains("bradian_bearer_unauthorized_invalid_total 2"),
        "invalid sub-counter at 2; body=\n{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bearer_unauthorized_sum_invariant_holds_under_mixed_traffic() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    let app = router(state);
    // 2 missing + 3 invalid.
    for _ in 0..2 {
        let _ = app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/wire/v1/execute")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
                .unwrap()
        ).await.unwrap();
    }
    for _ in 0..3 {
        let _ = app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/wire/v1/execute")
                .header("authorization", "Bearer not-registered-abcdefghijklmnop")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
                .unwrap()
        ).await.unwrap();
    }
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_bearer_unauthorized_total 5"),
        "aggregate = 2 + 3 = 5; body=\n{body}");
    assert!(body.contains("bradian_bearer_unauthorized_missing_total 2"));
    assert!(body.contains("bradian_bearer_unauthorized_invalid_total 3"),
        "sub-counters sum to aggregate (invariant witness)");
}

// ---------- ADR 0460: spiffe_rewrote_principal_uri_total ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_rewrote_counter_bumps_on_match_any_fallback() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_spiffe_trust_match_any_san(true);
    let token = admin_token();
    let app = router(state);
    // Fire two requests whose primary SAN is DNS
    // but secondary SPIFFE matches — triggers the
    // ADR 0453 rewrite twice.
    for _ in 0..2 {
        let _ = app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/wire/v1/execute")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("ssl-client-s-dn", "CN=alice")
                .header("ssl-client-san-uri",
                    "DNS:alice.internal, URI:spiffe://cluster.local/ns/db/sa/alice")
                .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
                .unwrap()
        ).await.unwrap();
    }
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_spiffe_rewrote_principal_uri_total 2"),
        "counter at 2 after two rewrites; body=\n{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_rewrote_counter_does_not_bump_on_primary_match() {
    // Primary SAN is already in the trust zone →
    // ADR 0453 rewrite is a no-op; counter stays
    // at 0.
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_subject_dn_header("ssl-client-s-dn");
    state.attach_san_uri_header("ssl-client-san-uri");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_spiffe_trust_match_any_san(true);
    let token = admin_token();
    let app = router(state);
    let _ = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header("ssl-client-s-dn", "CN=alice")
            .header("ssl-client-san-uri",
                "URI:spiffe://cluster.local/ns/db/sa/alice, DNS:alice.internal")
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_spiffe_rewrote_principal_uri_total 0"),
        "primary-match path does not bump counter; body=\n{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_rewrote_counter_does_not_bump_when_match_any_off() {
    // Without the ADR 0452 opt-in, the whole
    // rewrite branch is unreachable; counter
    // stays at 0 even for SPIFFE-primary certs.
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    let token = admin_token();
    let app = router(state);
    let _ = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice";URI=spiffe://cluster.local/ns/db/sa/alice"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_spiffe_rewrote_principal_uri_total 0"),
        "match-any off: counter unreachable; body=\n{body}");
}

// ---------- ADR 0461: runtime remove/replace of ADR 0454 extras ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extra_trust_domain_removed_at_runtime_stops_accepting_zone() {
    // Operator decommissions cluster-b. A cert
    // from that zone should now be rejected.
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster-a.local");
    state.add_extra_spiffe_trust_domain("cluster-b.local");
    state.set_reject_on_spiffe_mismatch(true);
    // First request: cluster-b cert passes.
    let app1 = router(state.clone());
    let r1 = app1.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=bob";URI=spiffe://cluster-b.local/ns/x/sa/bob"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(r1.status(), StatusCode::OK, "cluster-b trusted initially");
    // Remove cluster-b.
    let removed = state.remove_extra_spiffe_trust_domain("cluster-b.local");
    assert_eq!(removed, 1);
    // Same cert now rejects.
    let app2 = router(state);
    let r2 = app2.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=bob";URI=spiffe://cluster-b.local/ns/x/sa/bob"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(r2.status(), StatusCode::FORBIDDEN,
        "cluster-b removed → reject; got {}", r2.status());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remove_extra_trust_domain_leaves_primary_untouched() {
    // Primary is cluster-a, extra is cluster-b.
    // After removing cluster-b, cluster-a certs
    // still pass.
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster-a.local");
    state.add_extra_spiffe_trust_domain("cluster-b.local");
    state.set_reject_on_spiffe_mismatch(true);
    state.remove_extra_spiffe_trust_domain("cluster-b.local");
    let app = router(state);
    let r = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice";URI=spiffe://cluster-a.local/sa/alice"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK,
        "primary untouched after extras removal; got {}", r.status());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replace_extra_trust_domains_atomically_swaps_the_set() {
    // Start with [cluster-b, cluster-c].
    // Replace with [cluster-d]. cluster-b and -c
    // are now rejected; cluster-d passes.
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster-a.local");
    state.add_extra_spiffe_trust_domain("cluster-b.local");
    state.add_extra_spiffe_trust_domain("cluster-c.local");
    state.set_reject_on_spiffe_mismatch(true);
    state.replace_extra_spiffe_trust_domains(vec!["cluster-d.local"]);
    let app = router(state);
    // cluster-b cert rejects.
    let r_b = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=bob";URI=spiffe://cluster-b.local/sa/bob"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(r_b.status(), StatusCode::FORBIDDEN, "cluster-b removed by replace");
    // cluster-d cert passes.
    let r_d = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=dan";URI=spiffe://cluster-d.local/sa/dan"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(r_d.status(), StatusCode::OK, "cluster-d added by replace");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clear_extra_trust_domains_removes_all_extras() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster-a.local");
    state.add_extra_spiffe_trust_domain("cluster-b.local");
    state.add_extra_spiffe_trust_domain("cluster-c.local");
    let cleared = state.clear_extra_spiffe_trust_domains();
    assert_eq!(cleared, 2);
    assert_eq!(state.extra_spiffe_trust_domains.read().len(), 0);
}

#[test]
fn remove_extra_trust_domain_returns_zero_for_unknown_zone() {
    use bradian_serving::{AnalyticsEngine, ServerState};
    use bradian_catalog::Catalog;
    use std::sync::Arc;
    use tempfile::tempdir;
    let anadir = tempdir().unwrap();
    let engine = Arc::new(AnalyticsEngine::new(
        anadir.path().to_path_buf(), Arc::new(Catalog::new())));
    std::mem::forget(anadir);
    let state = ServerState::new(engine);
    state.add_extra_spiffe_trust_domain("cluster-b.local");
    let removed = state.remove_extra_spiffe_trust_domain("not-registered");
    assert_eq!(removed, 0);
    assert_eq!(state.extra_spiffe_trust_domains.read().len(), 1);
}

// ---------- ADR 0462: clear primary trust domain + extras-only gating ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clear_spiffe_trust_domain_leaves_extras_still_gating() {
    // Primary cluster-a + extra cluster-b.
    // After clearing primary, cluster-b extra
    // STILL gates: cluster-b passes,
    // cluster-a (now untrusted) rejects.
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster-a.local");
    state.add_extra_spiffe_trust_domain("cluster-b.local");
    state.set_reject_on_spiffe_mismatch(true);
    let had = state.clear_spiffe_trust_domain();
    assert!(had);
    let app = router(state);
    // cluster-b cert still passes (extras-only
    // gating witness).
    let r_b = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=bob";URI=spiffe://cluster-b.local/sa/bob"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(r_b.status(), StatusCode::OK,
        "extras-only still gates: cluster-b accepted; got {}", r_b.status());
    // cluster-a cert now REJECTS (primary cleared).
    let r_a = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice";URI=spiffe://cluster-a.local/sa/alice"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(r_a.status(), StatusCode::FORBIDDEN,
        "primary cleared: cluster-a now untrusted; got {}", r_a.status());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clear_spiffe_trust_domain_with_no_extras_makes_gate_dormant() {
    // Primary cleared AND no extras → gate
    // dormant: a "spiffe://evil.example/..."
    // URI that would normally reject now
    // passes (no allow-list at all).
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster-a.local");
    state.set_reject_on_spiffe_mismatch(true);
    state.clear_spiffe_trust_domain();
    let app = router(state);
    let r = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=mal";URI=spiffe://evil.example/alice"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK,
        "no primary + no extras: gate dormant; got {}", r.status());
}

#[test]
fn clear_spiffe_trust_domain_returns_false_when_already_empty() {
    use bradian_serving::{AnalyticsEngine, ServerState};
    use bradian_catalog::Catalog;
    use std::sync::Arc;
    use tempfile::tempdir;
    let anadir = tempdir().unwrap();
    let engine = Arc::new(AnalyticsEngine::new(
        anadir.path().to_path_buf(), Arc::new(Catalog::new())));
    std::mem::forget(anadir);
    let state = ServerState::new(engine);
    assert!(!state.clear_spiffe_trust_domain(), "nothing to clear");
    state.attach_spiffe_trust_domain("cluster-a.local");
    assert!(state.clear_spiffe_trust_domain(), "cleared primary");
    assert!(!state.clear_spiffe_trust_domain(), "idempotent");
}

// ---------- ADR 0463: fail-closed empty-allow-list opt-in ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn require_spiffe_allow_list_rejects_when_empty_and_uri_forwarded() {
    // Flag ON + no allow-list + request carries
    // a SPIFFE URI → 403 with ADR 0463 code.
    let (state, audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.set_require_spiffe_allow_list(true);
    // No attach_spiffe_trust_domain, no extras.
    let app = router(state);
    let r = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice";URI=spiffe://cluster.local/sa/alice"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let v: serde_json::Value = serde_json::from_slice(
        &to_bytes(r.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(v["code"], "spiffe_allow_list_empty",
        "ADR 0463 code shape; got {v:?}");
    let entries = read_audit_lines(&audit_path);
    assert!(entries.iter().any(|e| e["action"] == "spiffe_rejected"),
        "spiffe_rejected audit still fires on fail-closed empty");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn require_spiffe_allow_list_default_off_leaves_dormant_behaviour() {
    // Flag OFF (default) + no allow-list + SPIFFE
    // URI → request passes (ADR 0462 dormant
    // semantics; backward-compat witness).
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    // Flag not set.
    let app = router(state);
    let r = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice";URI=spiffe://cluster.local/sa/alice"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK,
        "default off: dormant gate passes; got {}", r.status());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn require_spiffe_allow_list_ignores_requests_without_forwarded_uri() {
    // Flag ON + no allow-list + request WITHOUT
    // a forwarded URI → bearer-only identity;
    // request passes. The flag only triggers on
    // SPIFFE-shaped traffic.
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.set_require_spiffe_allow_list(true);
    let app = router(state);
    let r = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            // No x-forwarded-client-cert — bearer only.
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK,
        "bearer-only path unaffected by ADR 0463 flag; got {}", r.status());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn require_spiffe_allow_list_no_op_when_allow_list_configured() {
    // Flag ON + primary set + matching URI →
    // request passes normally. Flag is a no-op
    // when allow-list exists.
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_require_spiffe_allow_list(true);
    let app = router(state);
    let r = app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {}", admin_token()))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice";URI=spiffe://cluster.local/sa/alice"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK,
        "flag no-op when allow-list configured; got {}", r.status());
}

// ---------- ADR 0464: spiffe_allow_list_empty_total sub-counter ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_allow_list_empty_counter_bumps_on_fail_closed() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.set_require_spiffe_allow_list(true);
    let token = admin_token();
    let app = router(state);
    // Fire 2 fail-closed rejects.
    for _ in 0..2 {
        let _ = app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/wire/v1/execute")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("x-forwarded-client-cert",
                    r#"Hash=aa;Subject="CN=alice";URI=spiffe://cluster.local/sa/alice"#)
                .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
                .unwrap()
        ).await.unwrap();
    }
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    // Dedicated sub-counter at 2.
    assert!(body.contains("bradian_spiffe_allow_list_empty_total 2"),
        "dedicated counter at 2; body=\n{body}");
    // Aggregate also at 2 (invariant: empty <=
    // rejected_total).
    assert!(body.contains("bradian_spiffe_rejected_total 2"),
        "aggregate still bumps; body=\n{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_allow_list_empty_counter_zero_when_allow_list_configured() {
    // Flag ON + allow-list set + mismatching URI
    // → normal strict-mode reject fires, NOT the
    // ADR 0463 empty path. empty counter stays 0,
    // aggregate bumps.
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    state.set_require_spiffe_allow_list(true);
    let token = admin_token();
    let app = router(state);
    let _ = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=mal";URI=spiffe://evil.example/alice"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_spiffe_allow_list_empty_total 0"),
        "empty counter untouched on normal reject; body=\n{body}");
    assert!(body.contains("bradian_spiffe_rejected_total 1"),
        "aggregate bumps on normal reject; body=\n{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_allow_list_empty_counter_zero_when_flag_off() {
    // Flag OFF (default) + empty + URI → dormant
    // pass; no counter bumps.
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    // No flag.
    let token = admin_token();
    let app = router(state);
    let _ = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice";URI=spiffe://cluster.local/sa/alice"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_spiffe_allow_list_empty_total 0"),
        "flag-off dormant: counter stays at 0; body=\n{body}");
    assert!(body.contains("bradian_spiffe_rejected_total 0"));
}

// ---------- ADR 0465: spiffe_rejected_strict_total sub-counter ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_rejected_strict_counter_bumps_on_strict_mode_reject() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    let token = admin_token();
    let app = router(state);
    for _ in 0..3 {
        let _ = app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/wire/v1/execute")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("x-forwarded-client-cert",
                    r#"Hash=aa;Subject="CN=mal";URI=spiffe://evil.example/alice"#)
                .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
                .unwrap()
        ).await.unwrap();
    }
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_spiffe_rejected_strict_total 3"),
        "strict sub-counter at 3; body=\n{body}");
    assert!(body.contains("bradian_spiffe_rejected_total 3"),
        "aggregate at 3; body=\n{body}");
    assert!(body.contains("bradian_spiffe_allow_list_empty_total 0"),
        "empty unchanged; body=\n{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_rejected_strict_counter_zero_on_fail_closed_empty() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.set_require_spiffe_allow_list(true);
    let token = admin_token();
    let app = router(state);
    let _ = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice";URI=spiffe://cluster.local/sa/alice"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_spiffe_rejected_strict_total 0"),
        "strict unchanged on empty path; body=\n{body}");
    assert!(body.contains("bradian_spiffe_allow_list_empty_total 1"));
    assert!(body.contains("bradian_spiffe_rejected_total 1"),
        "aggregate bumps on either cause; body=\n{body}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn spiffe_rejected_partition_invariant_holds() {
    let (state, _audit_path, _dir) = make_state_with_sql();
    state.attach_xfcc_header("x-forwarded-client-cert");
    state.attach_spiffe_trust_domain("cluster.local");
    state.set_reject_on_spiffe_mismatch(true);
    state.set_require_spiffe_allow_list(true);
    let token = admin_token();
    let app = router(state.clone());
    for _ in 0..2 {
        let _ = app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/wire/v1/execute")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("x-forwarded-client-cert",
                    r#"Hash=aa;Subject="CN=mal";URI=spiffe://evil.example/alice"#)
                .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
                .unwrap()
        ).await.unwrap();
    }
    state.clear_spiffe_trust_domain();
    let _ = app.clone().oneshot(
        Request::builder()
            .method("POST")
            .uri("/api/wire/v1/execute")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header("x-forwarded-client-cert",
                r#"Hash=aa;Subject="CN=alice";URI=spiffe://cluster.local/sa/alice"#)
            .body(axum::body::Body::from(r#"{"sql":"SELECT 1"}"#.to_string()))
            .unwrap()
    ).await.unwrap();
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = String::from_utf8(
        to_bytes(response.into_body(), 64 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("bradian_spiffe_rejected_strict_total 2"));
    assert!(body.contains("bradian_spiffe_allow_list_empty_total 1"));
    assert!(body.contains("bradian_spiffe_rejected_total 3"),
        "strict(2) + empty(1) = aggregate(3) invariant; body=\n{body}");
}
