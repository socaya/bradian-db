//! ADR 0391 — multi-principal session registry test.
//!
//! Closes top-10 gap-register item #3 (the follow-up
//! flagged by ADRs 0368 / 0379 / 0380 / 0382 that
//! asked for a concurrent-session test validating
//! per-principal stats, audit attribution, and FIFO
//! eviction end-to-end).
//!
//! Gated by the `test-helpers` cargo feature, which
//! exposes `WireServer::serve_one_as(listener,
//! principal)` — a plaintext wrapper that tags audit
//! entries and session-registry records with the
//! given identity without requiring a real mTLS
//! fixture.
//!
//! Run with:
//!     cargo test -p bradian-serving --features
//!         test-helpers --test
//!         multi_principal_registry

#![cfg(feature = "test-helpers")]

use std::sync::Arc;
use std::time::Duration;

use bradian_relational::sql::SqlEngine;
use bradian_security::AuditLog;
use bradian_serving::wire::{WireClient, WireMessage, WireServer};
use tempfile::tempdir;
use tokio::net::TcpListener;

fn fresh_engine() -> (tempfile::TempDir, Arc<SqlEngine>) {
    let dir = tempdir().unwrap();
    let engine = SqlEngine::open(dir.path()).unwrap();
    for sql in [
        "CREATE DATABASE t",
        "CREATE SCHEMA t.public",
        "CREATE TABLE t.public.items (id BIGINT NOT NULL, value BIGINT, PRIMARY KEY(id))",
        "INSERT INTO t.public.items(id, value) VALUES(1, 100)",
        "INSERT INTO t.public.items(id, value) VALUES(2, 200)",
    ] { engine.execute(sql).unwrap(); }
    (dir, Arc::new(engine))
}

fn read_audit(path: &std::path::Path) -> Vec<serde_json::Value> {
    let bytes = std::fs::read_to_string(path).unwrap();
    bytes.lines()
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Wait until `predicate(&server)` returns true or
/// 2 s elapses. The handler's audit writes and per-
/// principal counter bumps happen AFTER the response
/// is flushed to the client, so a client whose
/// `bye().await` returned may still be racing the
/// handler's bookkeeping.
async fn wait_until<F: Fn(&WireServer) -> bool>(
    server: &WireServer, predicate: F,
) {
    for _ in 0..200 {
        if predicate(server) { return; }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("predicate never held within 2 s");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stats_by_principal_accumulates_independently_across_concurrent_sessions() {
    // ADR 0391 — four clients, four principals, each
    // runs a distinct number of executes. Per-principal
    // stats must record each principal's counts
    // independently.
    let (_dir, engine) = fresh_engine();
    let logdir = tempdir().unwrap();
    let log_path = logdir.path().join("audit.log");
    let audit = Arc::new(AuditLog::open(log_path.clone()).unwrap());
    let server = WireServer::new(engine).with_audit_log(audit);

    // (principal, execute_count) pairs.
    let plan = [("alice", 3usize), ("bob", 1), ("carol", 2), ("dave", 4)];

    let mut handles = Vec::new();
    for (principal, count) in plan {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let s = server.clone();
        let p = principal.to_string();
        let server_handle = tokio::spawn(async move {
            s.serve_one_as(&listener, p).await
        });

        let mut client = WireClient::connect(addr, principal).await.unwrap();
        for _ in 0..count {
            let reply = client.execute(
                "SELECT id, value FROM t.public.items WHERE id = 1").await.unwrap();
            assert!(matches!(reply, WireMessage::RowSet { .. }),
                "{principal}: {reply:?}");
        }
        client.bye().await.unwrap();
        handles.push(server_handle);
    }
    for h in handles { let _ = h.await.unwrap(); }

    // The handler writes the per-principal bump AFTER
    // write_frame returns, which is after the client's
    // read_frame picks up the response. So the client
    // may have moved on while the server finishes
    // bookkeeping. Wait until the registry sees 4
    // principals with the expected counts.
    wait_until(&server, |s| {
        let g = s.stats_by_principal();
        g.len() == 4 && g.values().all(|st| st.executes_ok >= 1)
    }).await;

    let by_principal = server.stats_by_principal();
    assert_eq!(by_principal.len(), 4,
        "expected 4 principals, got {:?}", by_principal.keys().collect::<Vec<_>>());
    for (principal, count) in plan {
        let st = by_principal.get(principal)
            .unwrap_or_else(|| panic!("no stats for {principal}; got {by_principal:?}"));
        assert_eq!(st.executes_ok, count as u64,
            "{principal}: expected {count} executes_ok, got {}", st.executes_ok);
        assert!(st.rows_returned_total >= count as u64,
            "{principal}: rows_returned_total={} below {count}", st.rows_returned_total);
        assert_eq!(st.executes_err, 0,
            "{principal}: unexpected executes_err={}", st.executes_err);
    }

    // Global stats are the sum of per-principal.
    let total: u64 = plan.iter().map(|(_, c)| *c as u64).sum();
    let global = server.stats();
    assert_eq!(global.executes_ok, total,
        "global executes_ok {} != sum of per-principal {total}",
        global.executes_ok);

    // Audit JSONL carries the correct principal_id on
    // every execute_rows entry.
    let entries = read_audit(&log_path);
    let mut rows_by_principal: std::collections::BTreeMap<String, usize>
        = std::collections::BTreeMap::new();
    for e in &entries {
        if e["action"] == "execute_rows" {
            *rows_by_principal
                .entry(e["principal_id"].as_str().unwrap().to_string())
                .or_default() += 1;
        }
    }
    for (principal, count) in plan {
        assert_eq!(rows_by_principal.get(principal).copied(), Some(count),
            "{principal}: audit execute_rows count mismatch; map={rows_by_principal:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn principal_lru_eviction_fires_once_cap_is_exceeded_under_live_traffic() {
    // ADR 0391 + 0406 — cap=3 principals; drive 4
    // distinct principals through live Execute traffic.
    // Each principal makes ONE Execute and goes
    // quiet, so the least-recently-used entry (ADR
    // 0406) coincides with the oldest-inserted (ADR
    // 0380). Either policy evicts alice; this test
    // continues to hold after the ADR 0406 switch.
    let (_dir, engine) = fresh_engine();
    let server = WireServer::new(engine).with_max_tracked_principals(3);
    assert_eq!(server.max_tracked_principals(), 3);
    assert_eq!(server.principal_evictions(), 0);

    let plan = ["alice", "bob", "carol", "dave"];
    let mut handles = Vec::new();
    for principal in plan {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let s = server.clone();
        let p = principal.to_string();
        let server_handle = tokio::spawn(async move {
            s.serve_one_as(&listener, p).await
        });

        let mut client = WireClient::connect(addr, principal).await.unwrap();
        let reply = client.execute(
            "SELECT id FROM t.public.items WHERE id = 1").await.unwrap();
        assert!(matches!(reply, WireMessage::RowSet { .. }));
        client.bye().await.unwrap();
        // Wait for the handler to finish its per-principal
        // bump before moving to the next principal; keeps
        // access order deterministic for the LRU
        // assertion below (ADR 0406).
        let p_check = principal.to_string();
        wait_until(&server, move |s| {
            s.stats_by_principal().contains_key(&p_check)
                || s.principal_evictions() > 0
        }).await;
        handles.push(server_handle);
    }
    for h in handles { let _ = h.await.unwrap(); }

    // Settle: exactly one eviction, registry at cap.
    wait_until(&server, |s| s.principal_evictions() == 1).await;
    assert_eq!(server.principal_evictions(), 1,
        "expected exactly one LRU eviction");

    let by_principal = server.stats_by_principal();
    assert_eq!(by_principal.len(), 3,
        "registry should still be at cap=3; got {:?}",
        by_principal.keys().collect::<Vec<_>>());
    // Alice is both oldest-inserted and least-
    // recently-used in this scenario; LRU evicts
    // her.
    assert!(!by_principal.contains_key("alice"),
        "alice should have been LRU-evicted; registry: {:?}",
        by_principal.keys().collect::<Vec<_>>());
    for still_tracked in ["bob", "carol", "dave"] {
        assert!(by_principal.contains_key(still_tracked),
            "{still_tracked} should still be tracked; registry: {:?}",
            by_principal.keys().collect::<Vec<_>>());
    }

    // Global stats accumulate across ALL 4 executes —
    // eviction only affects per-principal visibility,
    // never the global counter.
    assert_eq!(server.stats().executes_ok, 4,
        "global executes_ok should count all 4 even after eviction");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn audit_principal_id_matches_session_authenticated_identity() {
    // ADR 0391 — direct audit-attribution check: two
    // sessions, each with its own principal; verify
    // each session's full audit entries (session_open,
    // execute_rows, session_close) carry the matching
    // principal_id with no cross-contamination.
    let (_dir, engine) = fresh_engine();
    let logdir = tempdir().unwrap();
    let log_path = logdir.path().join("audit.log");
    let audit = Arc::new(AuditLog::open(log_path.clone()).unwrap());
    let server = WireServer::new(engine).with_audit_log(audit);

    let mut session_ids: std::collections::BTreeMap<u64, String>
        = std::collections::BTreeMap::new();
    let mut handles = Vec::new();
    for principal in ["alice", "bob"] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let s = server.clone();
        let p = principal.to_string();
        let server_handle = tokio::spawn(async move {
            s.serve_one_as(&listener, p).await
        });

        let mut client = WireClient::connect(addr, principal).await.unwrap();
        session_ids.insert(client.session(), principal.to_string());
        client.execute("SELECT id FROM t.public.items WHERE id = 1").await.unwrap();
        client.bye().await.unwrap();
        handles.push(server_handle);
    }
    for h in handles { let _ = h.await.unwrap(); }

    // Wait until both session-close entries land.
    let mut tries = 0;
    loop {
        let entries = read_audit(&log_path);
        let closes = entries.iter()
            .filter(|e| e["action"] == "session_close")
            .count();
        if closes >= 2 { break; }
        tries += 1;
        if tries > 200 { panic!("timed out waiting for both session_close entries"); }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let entries = read_audit(&log_path);
    // Group audit entries by session (parsed out of the
    // `target` field: "session=N").
    let mut by_session: std::collections::BTreeMap<u64, Vec<&serde_json::Value>>
        = std::collections::BTreeMap::new();
    for e in &entries {
        let target = e["target"].as_str().unwrap_or("");
        if let Some(sid_str) = target.strip_prefix("session=") {
            if let Ok(sid) = sid_str.parse::<u64>() {
                by_session.entry(sid).or_default().push(e);
            }
        }
    }
    for (sid, expected_principal) in &session_ids {
        let session_entries = by_session.get(sid)
            .unwrap_or_else(|| panic!("no audit entries for session {sid}"));
        assert!(!session_entries.is_empty());
        for e in session_entries {
            assert_eq!(e["principal_id"].as_str(), Some(expected_principal.as_str()),
                "session {sid} ({expected_principal}) has audit entry with wrong \
                 principal: {e:?}");
        }
    }
}

// ---------- ADR 0410: principal_evicted audit entry ----------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lru_eviction_writes_principal_evicted_audit_entry() {
    // cap=2; insert alice, bob, carol; alice must be
    // evicted AND an audit `principal_evicted`
    // entry with cause=lru must appear under
    // principal_id="alice".
    let (_dir, _engine) = fresh_engine();
    let logdir = tempdir().unwrap();
    let log_path = logdir.path().join("audit.log");
    let audit = Arc::new(AuditLog::open(log_path.clone()).unwrap());
    let server = {
        let (_d, e) = fresh_engine();
        std::mem::forget(_d);
        WireServer::new(e)
            .with_audit_log(audit)
            .with_max_tracked_principals(2)
    };
    // Drive each principal through a live Execute so
    // the per-principal counters get real values
    // (executes_ok = 1 each).
    for principal in ["alice", "bob", "carol"] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let s = server.clone();
        let p = principal.to_string();
        let server_handle = tokio::spawn(async move {
            s.serve_one_as(&listener, p).await
        });
        let mut client = WireClient::connect(addr, principal).await.unwrap();
        let _ = client.execute("SELECT id FROM t.public.items WHERE id = 1").await.unwrap();
        client.bye().await.unwrap();
        let _ = server_handle.await.unwrap();
    }
    wait_until(&server, |s| s.principal_evictions() == 1).await;

    let entries = read_audit(&log_path);
    let evicted = entries.iter()
        .find(|e| e["action"] == "principal_evicted"
             && e["principal_id"] == "alice")
        .unwrap_or_else(|| panic!(
            "expected a principal_evicted audit entry for alice; got {:#?}",
            entries.iter().map(|e| (
                e["action"].as_str().unwrap_or(""),
                e["principal_id"].as_str().unwrap_or(""),
            )).collect::<Vec<_>>()));
    assert_eq!(evicted["target"], "cause=lru");
    let detail = evicted["detail"].as_str().unwrap_or("");
    assert!(detail.contains("executes_ok=1"),
        "detail should carry final counters; got {detail}");
    // ADR 0414 — richer detail: duration/bytes/rows totals.
    assert!(detail.contains("duration_us_total="),
        "detail should carry duration_us_total; got {detail}");
    assert!(detail.contains("bytes_emitted_total="),
        "detail should carry bytes_emitted_total; got {detail}");
    assert!(detail.contains("rows_returned_total="),
        "detail should carry rows_returned_total; got {detail}");
}
