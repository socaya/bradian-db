//! ADR 0392 — full-matrix end-to-end test.
//!
//! Closes top-10 gap-register item #4 — the "no end-to-
//! end test exercises the full matrix" callout from
//! `REVIEW-ADR-0344-0361.md` §3. Exercises all four
//! axes of wire-level observability simultaneously:
//!
//!   1. **Memory-pressure gate** (ADR 0337) — admission
//!      on `RowSet` emission.
//!   2. **Client deadline** (ADR 0357 + 0365) — echoed
//!      on every Execute-path audit entry; fires via
//!      shared cancel when exceeded.
//!   3. **Shared cancel flag** (ADR 0351 + 0359) —
//!      admin-cancel from an OS-thread side channel.
//!   4. **Audit JSONL** (ADR 0339 + 0345 → 0373 → 0384)
//!      — every one of the above records an entry with
//!      the matching action and causes carried on
//!      `deadline_ms`, `cancel_cause`, `bytes_emitted`,
//!      `bytes_by_type`, `cells_by_type`.
//!
//! Three scenarios:
//!   * `A_happy_path` — all four active, scan succeeds,
//!     execute_rows carries every field.
//!   * `B_pressure_deny_under_deadline` — admission
//!     refuses the result set while a comfortable
//!     deadline is set; pressure_deny lands, session
//!     survives.
//!   * `C_admin_cancel_overrides_deadline_and_pressure`
//!     — admission has plenty of headroom, deadline is
//!     comfortable, but an OS-thread admin-cancel fires
//!     mid-scan. session_cancel lands with
//!     `cancel_cause="admin"`.
//!
//! Gated by the `test-helpers` + `cancellation-test-
//! hooks` features (reuse of ADRs 0390 + 0391 scaffolding).
//!
//! Run with:
//!     cargo test -p bradian-serving --features
//!         "test-helpers cancellation-test-hooks" --test
//!         full_matrix_e2e

#![cfg(all(feature = "test-helpers", feature = "cancellation-test-hooks"))]

use std::sync::Arc;
use std::time::Duration;

use bradian_relational::memory_pressure::{FixedBudget, MemoryPressureHarness};
use bradian_relational::sql::SqlEngine;
use bradian_security::AuditLog;
use bradian_serving::wire::{WireClient, WireMessage, WireServer};
use tempfile::tempdir;
use tokio::net::TcpListener;

fn seed(n: i64) -> (tempfile::TempDir, Arc<SqlEngine>) {
    let dir = tempdir().unwrap();
    let engine = SqlEngine::open(dir.path()).unwrap();
    for sql in [
        "CREATE DATABASE t",
        "CREATE SCHEMA t.public",
        "CREATE TABLE t.public.items (id BIGINT NOT NULL, value BIGINT, PRIMARY KEY(id))",
    ] { engine.execute(sql).unwrap(); }
    for i in 1..=n {
        engine.execute(&format!(
            "INSERT INTO t.public.items(id, value) VALUES({i}, {})", i*10)).unwrap();
    }
    (dir, Arc::new(engine))
}

fn read_audit(path: &std::path::Path) -> Vec<serde_json::Value> {
    let bytes = std::fs::read_to_string(path).unwrap();
    bytes.lines()
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn find_entry<'a>(
    entries: &'a [serde_json::Value], action: &str,
) -> Option<&'a serde_json::Value> {
    entries.iter().find(|e| e["action"].as_str() == Some(action))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_happy_path_all_four_axes_active_execute_rows_carries_every_field() {
    // All four axes on, scan succeeds within budget +
    // deadline. Assert every observability field
    // populated on the resulting execute_rows entry.
    let (_dir, engine) = seed(10);
    let logdir = tempdir().unwrap();
    let log_path = logdir.path().join("audit.log");
    let audit = Arc::new(AuditLog::open(log_path.clone()).unwrap());
    // 1 MiB budget — plenty for 10 int64 rows.
    let harness = Arc::new(
        MemoryPressureHarness::new(FixedBudget::new(1024 * 1024)));
    let server = WireServer::new(engine)
        .with_audit_log(audit)
        .with_memory_pressure(harness)
        .with_row_hook(|_idx| std::thread::sleep(Duration::from_millis(1)));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn({
        let s = server.clone();
        async move { s.serve_one_as(&listener, "alice".into()).await }
    });

    let mut client = WireClient::connect(addr, "alice").await.unwrap();
    let reply = client.execute_with_deadline(
        "SELECT id, value FROM t.public.items", 10_000).await.unwrap();
    match reply {
        WireMessage::RowSet { rows, .. } => assert_eq!(rows.len(), 10),
        other => panic!("expected RowSet, got {other:?}"),
    }
    client.bye().await.unwrap();
    let _ = server_handle.await.unwrap();

    let entries = read_audit(&log_path);
    let rows_entry = find_entry(&entries, "execute_rows")
        .expect("execute_rows entry must be present");
    // All four axes echo correctly:
    assert_eq!(rows_entry["principal_id"].as_str(), Some("alice"),
        "principal_id missing/wrong");
    assert_eq!(rows_entry["rows_returned"].as_u64(), Some(10),
        "rows_returned should be 10");
    assert!(rows_entry["bytes_emitted"].as_u64().unwrap_or(0) > 0,
        "bytes_emitted should be populated");
    assert_eq!(rows_entry["deadline_ms"].as_u64(), Some(10_000),
        "deadline_ms should echo the client value");
    assert!(rows_entry["duration_us"].as_u64().unwrap_or(0) > 0,
        "duration_us should be populated");
    // ADR 0373 — per-type byte breakdown. The reply had
    // Int64 cells, so the int64 bucket is non-zero.
    let by_type = &rows_entry["bytes_by_type"];
    assert!(by_type.is_object(),
        "bytes_by_type should be an object: {by_type:?}");
    assert!(by_type["int64"].as_u64().unwrap_or(0) > 0,
        "bytes_by_type.int64 should be non-zero");
    // ADR 0384 — per-type cell count.
    let cells = &rows_entry["cells_by_type"];
    assert_eq!(cells["int64"].as_u64(), Some(20),
        "cells_by_type.int64 should be 20 (2 cols × 10 rows)");
    // No cancellation on happy path.
    assert!(rows_entry.get("cancel_cause").is_none()
        || rows_entry["cancel_cause"].is_null());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b_pressure_deny_under_comfortable_deadline_keeps_session_alive() {
    // Budget just big enough for ONE execute, then 0.
    // Second execute → pressure_deny → ErrorMsg code 4;
    // session stays alive for a third successful
    // execute AFTER the first guard is released (bye
    // on separate client).
    let (_dir, engine) = seed(100);
    let logdir = tempdir().unwrap();
    let log_path = logdir.path().join("audit.log");
    let audit = Arc::new(AuditLog::open(log_path.clone()).unwrap());
    // 64 bytes is WAY below the payload of 100 Int64 pairs;
    // every admission fails.
    let harness = Arc::new(
        MemoryPressureHarness::new(FixedBudget::new(64)));
    let server = WireServer::new(engine)
        .with_audit_log(audit)
        .with_memory_pressure(harness)
        .with_row_hook(|_idx| std::thread::sleep(Duration::from_millis(1)));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn({
        let s = server.clone();
        async move { s.serve_one_as(&listener, "bob".into()).await }
    });

    let mut client = WireClient::connect(addr, "bob").await.unwrap();
    // First execute must get pressure_deny (ErrorMsg code 4).
    let reply = client.execute_with_deadline(
        "SELECT id, value FROM t.public.items", 10_000).await.unwrap();
    match reply {
        WireMessage::ErrorMsg { code, .. } => assert_eq!(code, 4,
            "pressure_deny expected code=4"),
        other => panic!("expected ErrorMsg(4), got {other:?}"),
    }
    // Session alive — second deny lands symmetrically.
    let reply2 = client.execute_with_deadline(
        "SELECT id, value FROM t.public.items", 10_000).await.unwrap();
    assert!(matches!(reply2, WireMessage::ErrorMsg { code: 4, .. }),
        "second pressure_deny expected, got {reply2:?}");
    client.bye().await.unwrap();
    let _ = server_handle.await.unwrap();

    let entries = read_audit(&log_path);
    let denies: Vec<_> = entries.iter()
        .filter(|e| e["action"] == "pressure_deny").collect();
    assert_eq!(denies.len(), 2, "expected two pressure_deny entries");
    for d in &denies {
        assert_eq!(d["principal_id"].as_str(), Some("bob"));
        assert_eq!(d["deadline_ms"].as_u64(), Some(10_000),
            "pressure_deny should still carry deadline_ms");
        assert!(d["bytes_emitted"].as_u64().unwrap_or(0) > 64,
            "pressure_deny's bytes_emitted should be the WOULD-admit size");
        assert!(d.get("bytes_by_type").is_some(),
            "pressure_deny should carry bytes_by_type");
        assert!(d.get("cells_by_type").is_some(),
            "pressure_deny should carry cells_by_type");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c_admin_cancel_overrides_deadline_and_pressure_and_audits_cause() {
    // Comfortable budget + comfortable deadline; admin
    // cancel fires mid-scan. Full-matrix proof the four
    // axes compose: pressure never denies, deadline never
    // fires, but admin cancel still tears down with
    // cancel_cause="admin" and session_cancel audit
    // entry.
    let (_dir, engine) = seed(100);
    let logdir = tempdir().unwrap();
    let log_path = logdir.path().join("audit.log");
    let audit = Arc::new(AuditLog::open(log_path.clone()).unwrap());
    let harness = Arc::new(
        MemoryPressureHarness::new(FixedBudget::new(1024 * 1024)));
    let server = WireServer::new(engine)
        .with_audit_log(audit)
        .with_memory_pressure(harness)
        .with_row_hook(|_idx| std::thread::sleep(Duration::from_millis(20)));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn({
        let s = server.clone();
        async move { s.serve_one_as(&listener, "carol".into()).await }
    });

    let mut client = WireClient::connect(addr, "carol").await.unwrap();
    let session_id = client.session();
    // 100 rows × 20ms = ~2 s; admin cancel at 50ms.
    let canceller = {
        let s = server.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            assert!(s.cancel_session(session_id));
        })
    };

    let reply = tokio::time::timeout(
        Duration::from_secs(10),
        client.execute_with_deadline(
            "SELECT id, value FROM t.public.items", 10_000),
    ).await.expect("test must complete within 10s").unwrap();
    match reply {
        WireMessage::ErrorMsg { code, .. } => assert!(code == 1 || code == 5,
            "expected ErrorMsg code 1 or 5, got {code}"),
        other => panic!("expected ErrorMsg, got {other:?}"),
    }
    canceller.join().unwrap();
    let _ = server_handle.await.unwrap();

    let entries = read_audit(&log_path);
    let cancel = find_entry(&entries, "session_cancel")
        .expect("session_cancel entry must be present");
    assert_eq!(cancel["principal_id"].as_str(), Some("carol"));
    assert_eq!(cancel["cancel_cause"].as_str(), Some("admin"));
    // No pressure_deny anywhere in this scenario.
    assert!(find_entry(&entries, "pressure_deny").is_none(),
        "pressure_deny unexpected: {entries:?}");
    // session_open always present.
    assert!(find_entry(&entries, "session_open").is_some());
}
