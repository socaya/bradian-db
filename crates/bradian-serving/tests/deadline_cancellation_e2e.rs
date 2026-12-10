//! ADR 0390 — end-to-end wire-level cancellation test.
//!
//! Closes top-10 gap-register item #2 — the shared
//! follow-up flagged by ADRs 0351 / 0357 / 0359 / 0362:
//!
//! > A deterministic wire-level cancellation integration
//! > test needs either sleep-based SQL (not in the G12
//! > profile) or a synthetic blocking scan harness
//! > threaded through the wire handler.
//!
//! The ADR 0362 harness proved the engine half at the
//! `SqlEngine::execute_with_control` boundary. This
//! test routes a slow scan through the full wire
//! protocol (TCP → Hello → Execute → RowSet-or-
//! ErrorMsg → audit JSONL) and asserts the shared-
//! cancel plumbing works end-to-end.
//!
//! The admin-cancel path exercised here uses the
//! SAME shared cancel flag that both deadline-
//! triggered (ADR 0357) and client-Cancel-triggered
//! (ADR 0346) cancellations use; only the cause
//! attribution differs. See ADR 0390 §Scope for the
//! explicit limitation around testing the deadline-
//! path's timer firing while the handler worker is
//! sync-blocked in `execute_with_control`.
//!
//! Gated by the `cancellation-test-hooks` feature so
//! the `WireServer::with_row_hook` builder is in
//! scope. Production builds compile out the hook
//! field entirely.
//!
//! Run with:
//!     cargo test -p bradian-serving --features
//!         cancellation-test-hooks --test
//!         deadline_cancellation_e2e

#![cfg(all(feature = "cancellation-test-hooks", feature = "test-helpers"))]

use std::sync::Arc;
use std::time::Duration;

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
    ] {
        engine.execute(sql).unwrap();
    }
    for i in 1..=n {
        engine.execute(&format!(
            "INSERT INTO t.public.items(id, value) VALUES({i}, {})",
            i * 10
        )).unwrap();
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn admin_cancel_fires_mid_scan_and_audits_cause_admin() {
    // ADR 0390 — true end-to-end plumbing. A dedicated
    // OS thread calls `WireServer::cancel_session(sid)`
    // ~50ms into the slow scan; the handler shares the
    // session's cancel flag with the scan's
    // `ScanControl`, so the flip propagates mid-row.
    // The scan returns `ResourceError::Cancelled`, the
    // wire loop writes `ErrorMsg(5) + Bye` on the next
    // loop tick, and the audit JSONL carries
    // `cancel_cause="admin"` end-to-end.
    //
    // We deliberately use `std::thread::spawn` (not
    // `tokio::spawn`) for the canceller: a tokio task
    // queued while the handler worker is sync-blocked
    // in `execute_with_control` sits in the handler
    // worker's local LIFO slot and is NOT picked up by
    // work-stealing, so a tokio-task canceller would
    // never fire. See ADR 0390 §Scope.
    let (_dir, engine) = seed(50);
    let logdir = tempdir().unwrap();
    let log_path = logdir.path().join("audit.log");
    let audit = Arc::new(AuditLog::open(log_path.clone()).unwrap());

    // 50 rows × 20ms/row = ~1 s of scan wall-time;
    // the canceller fires at ~50ms, so cancellation
    // lands around row 2–3.
    let server = WireServer::new(engine)
        .with_audit_log(audit)
        .with_row_hook(|_idx| std::thread::sleep(Duration::from_millis(20)));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn({
        let s = server.clone();
        async move { s.serve_one(&listener).await }
    });

    let mut client = WireClient::connect(addr, "alice").await.unwrap();
    let session_id = client.session();

    let canceller = {
        let s = server.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            assert!(s.cancel_session(session_id),
                "cancel_session should return true for a live session");
        })
    };

    let reply = tokio::time::timeout(
        Duration::from_secs(10),
        client.execute("SELECT id, value FROM t.public.items"),
    ).await.expect("test must complete within 10s").unwrap();

    // Either kind of error is a correct cancellation
    // outcome end-to-end:
    //   * ErrorMsg(1) when the scan's Cancelled error
    //     surfaces in the `execute_error` branch;
    //   * ErrorMsg(5) when the top-of-loop cancel
    //     check tears the session down first.
    // Both close the connection.
    match reply {
        WireMessage::ErrorMsg { code, .. } => {
            assert!(code == 1 || code == 5,
                "expected ErrorMsg code 1 or 5, got {code}");
        }
        other => panic!("expected ErrorMsg, got {other:?}"),
    }

    canceller.join().unwrap();
    let _ = server_handle.await.unwrap();

    let entries = read_audit(&log_path);
    let has_admin_cause = entries.iter().any(|e|
        e.get("cancel_cause")
            .and_then(|v| v.as_str())
            == Some("admin"));
    assert!(has_admin_cause,
        "no audit entry carried cancel_cause=\"admin\"; entries={entries:?}");

    // The session_cancel entry (at the top-of-loop
    // cancel check) is the one that always records the
    // cause. session_open is always present too.
    let actions: Vec<&str> = entries.iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert!(actions.contains(&"session_open"),
        "missing session_open in audit; got {actions:?}");
    assert!(actions.contains(&"session_cancel"),
        "missing session_cancel in audit; got {actions:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_scan_without_cancel_completes_and_audits_execute_rows() {
    // ADR 0390 — negative control. Same slow scan,
    // no canceller: the Execute path runs to
    // completion and the audit JSONL carries an
    // `execute_rows` entry with rows=10 — no
    // `cancel_cause` on any entry.
    let (_dir, engine) = seed(10);
    let logdir = tempdir().unwrap();
    let log_path = logdir.path().join("audit.log");
    let audit = Arc::new(AuditLog::open(log_path.clone()).unwrap());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = WireServer::new(engine)
        .with_audit_log(audit)
        .with_row_hook(|_idx| std::thread::sleep(Duration::from_millis(1)));
    let server_handle = tokio::spawn({
        let s = server.clone();
        async move { s.serve_one(&listener).await }
    });

    let mut client = WireClient::connect(addr, "alice").await.unwrap();
    let reply = client.execute("SELECT id FROM t.public.items").await.unwrap();
    match reply {
        WireMessage::RowSet { rows, .. } => assert_eq!(rows.len(), 10),
        other => panic!("expected RowSet, got {other:?}"),
    }
    client.bye().await.unwrap();
    let _ = server_handle.await.unwrap();

    let entries = read_audit(&log_path);
    for entry in &entries {
        assert!(entry.get("cancel_cause").is_none()
            || entry["cancel_cause"].is_null(),
            "unexpected cancel_cause on uncancelled scan: {entry:?}");
    }
    let rows_entry = entries.iter()
        .find(|e| e["action"] == "execute_rows")
        .expect("execute_rows entry should be present");
    assert_eq!(rows_entry["rows_returned"].as_u64(), Some(10));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn comfortable_deadline_completes_and_audits_deadline_ms() {
    // ADR 0390 — second negative control. A
    // comfortable deadline (10_000ms) on a modest
    // scan completes normally. The `deadline_ms` echo
    // lands on `execute_rows` per ADR 0357 even when
    // the deadline didn't fire. No audit entry
    // carries `cancel_cause`.
    let (_dir, engine) = seed(10);
    let logdir = tempdir().unwrap();
    let log_path = logdir.path().join("audit.log");
    let audit = Arc::new(AuditLog::open(log_path.clone()).unwrap());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = WireServer::new(engine)
        .with_audit_log(audit)
        .with_row_hook(|_idx| std::thread::sleep(Duration::from_millis(1)));
    let server_handle = tokio::spawn({
        let s = server.clone();
        async move { s.serve_one(&listener).await }
    });

    let mut client = WireClient::connect(addr, "alice").await.unwrap();
    let reply = client.execute_with_deadline(
        "SELECT id FROM t.public.items", 10_000).await.unwrap();
    match reply {
        WireMessage::RowSet { rows, .. } => assert_eq!(rows.len(), 10),
        other => panic!("expected RowSet, got {other:?}"),
    }
    client.bye().await.unwrap();
    let _ = server_handle.await.unwrap();

    let entries = read_audit(&log_path);
    for entry in &entries {
        assert!(entry.get("cancel_cause").is_none()
            || entry["cancel_cause"].is_null(),
            "unexpected cancel_cause on comfortable deadline: {entry:?}");
    }
    let rows_entry = entries.iter()
        .find(|e| e["action"] == "execute_rows")
        .expect("execute_rows entry should be present");
    assert_eq!(rows_entry["deadline_ms"].as_u64(), Some(10_000));
}

// ---------- ADR 0403: statement-scoped cancel preserves the session ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn statement_cancel_from_os_thread_lets_session_run_another_execute() {
    // Mirrors admin_cancel_fires_mid_scan but uses a
    // DEADLINE-cause flip instead of admin. After the
    // cancel lands the session MUST accept a fresh
    // Execute — ADR 0403 statement-scoped cancel.
    //
    // We can't use the ADR 0357 deadline watcher
    // because its tokio task doesn't fire while the
    // worker is sync-blocked in execute_with_control
    // (ADR 0390 §Scope). Instead we spawn an OS
    // thread that reaches into the session registry
    // and flips the flag with cause="deadline"
    // ourselves — same end state the ADR 0357
    // watcher aims for.
    let (_dir, engine) = seed(50);
    let logdir = tempdir().unwrap();
    let log_path = logdir.path().join("audit.log");
    let audit = Arc::new(AuditLog::open(log_path.clone()).unwrap());
    let server = WireServer::new(engine)
        .with_audit_log(audit)
        .with_row_hook(|_idx| std::thread::sleep(Duration::from_millis(20)));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // `serve_one` only handles ONE connection. For a
    // post-cancel follow-up Execute we need to serve
    // multiple frames on the SAME connection — which
    // serve_one does once accepted. So a single
    // serve_one is fine.
    let server_handle = tokio::spawn({
        let s = server.clone();
        async move { s.serve_one(&listener).await }
    });

    let mut client = WireClient::connect(addr, "alice").await.unwrap();
    let session_id = client.session();

    // OS-thread deadline flip at ~50ms into the slow
    // scan.
    let server_for_thread = server.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        server_for_thread.cancel_session_with_cause_for_test(session_id, 3 /* deadline */);
    });

    let reply = tokio::time::timeout(
        Duration::from_secs(10),
        client.execute("SELECT id, value FROM t.public.items"),
    ).await.expect("test must complete within 10s").unwrap();
    canceller.join().unwrap();

    // The cancelled scan surfaces as either an
    // ErrorMsg(1) via execute_error OR an
    // ErrorMsg(5) via the top-of-loop check that
    // fired BEFORE the reset; both are legal.
    match reply {
        WireMessage::ErrorMsg { code, .. } => {
            assert!(code == 1 || code == 5,
                "expected ErrorMsg code 1 or 5, got {code}");
        }
        other => panic!("expected ErrorMsg, got {other:?}"),
    }

    // Statement-scoped claim: the session is STILL
    // ALIVE. A second Execute on the same
    // connection must succeed.
    let follow_up = tokio::time::timeout(
        Duration::from_secs(10),
        client.execute("SELECT id FROM t.public.items WHERE id = 1"),
    ).await.expect("follow-up must complete within 10s").unwrap();
    match follow_up {
        WireMessage::RowSet { rows, .. } => {
            assert_eq!(rows.len(), 1,
                "follow-up Execute should return the id=1 row");
        }
        other => panic!("expected RowSet on follow-up, got {other:?}"),
    }
    client.bye().await.unwrap();
    let _ = server_handle.await.unwrap();

    let entries = read_audit(&log_path);
    let has_statement_cancel = entries.iter().any(|e|
        e["action"] == "statement_cancel"
        && e.get("cancel_cause").and_then(|v| v.as_str()) == Some("deadline"));
    assert!(has_statement_cancel,
        "expected a statement_cancel audit entry with cancel_cause=deadline; \
         got {entries:#?}");
    let has_session_cancel = entries.iter().any(|e|
        e["action"] == "session_cancel");
    assert!(!has_session_cancel,
        "statement-scoped cancel must NOT produce a session_cancel entry; \
         entries={entries:#?}");
}
