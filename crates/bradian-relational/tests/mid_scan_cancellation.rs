//! ADR 0362 — deterministic mid-scan cancellation test.
//!
//! Closes the shared follow-up flagged by ADRs 0351 (shared
//! cancel Arc between the wire handler and `ScanControl`),
//! 0357 (client-attached statement deadlines), and 0359
//! (cancel-cause attribution). All three said:
//!
//! > A deterministic "statement takes 50ms, deadline is
//! > 10ms, expect ErrorMsg(5)" test needs either sleep-based
//! > SQL (not in the G12 profile) or a synthetic blocking
//! > scan harness.
//!
//! This file is that harness, exercised directly against the
//! engine without routing through the wire layer — the wire
//! plumbing is already covered by the ADR 0346 / 0351 / 0360
//! unit tests.
//!
//! Run with:
//!     cargo test -p bradian-relational --features
//!         cancellation-test-hooks --test mid_scan_cancellation

#![cfg(feature = "cancellation-test-hooks")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bradian_relational::runtime_limits::ScanControl;
use bradian_relational::runtime_limits::ResourceError;
use bradian_relational::sql::{SqlEngine, SqlError};
use bradian_relational::typed_table::TableError;

/// A mid-scan cancellation surfaces at the engine's
/// result boundary as either `SqlError::Resource(Cancelled)`
/// (when the scan error propagated through the SQL layer
/// directly) or `SqlError::Table(TableError::Resource(Cancelled))`
/// (when the table-level scan wrapped it before the SQL
/// layer saw it). Both are legitimate "scan was cancelled"
/// outcomes; match either.
fn is_cancelled(err: &SqlError) -> bool {
    matches!(err,
        SqlError::Resource(ResourceError::Cancelled)
      | SqlError::Table(TableError::Resource(ResourceError::Cancelled)))
}
use tempfile::tempdir;

/// Seed a table with `n` rows of BIGINT data, return the
/// engine.
fn seed(dir: &std::path::Path, n: i64) -> SqlEngine {
    let db = SqlEngine::open(dir).unwrap();
    for sql in [
        "CREATE DATABASE t",
        "CREATE SCHEMA t.public",
        "CREATE TABLE t.public.items (id BIGINT NOT NULL, value BIGINT NOT NULL, PRIMARY KEY(id))",
    ] {
        db.execute(sql).unwrap();
    }
    for i in 1..=n {
        db.execute(&format!(
            "INSERT INTO t.public.items(id, value) VALUES({i}, {})",
            i * 10
        ))
        .unwrap();
    }
    db
}

#[test]
fn full_scan_cancellation_fires_at_exactly_the_hook_row() {
    // 10 rows seeded. The hook flips the shared cancel
    // flag when the scan reaches row index 3; the SELECT
    // must return `SqlError::Resource(ResourceError::Cancelled)`,
    // NOT a partial RowSet.
    let dir = tempdir().unwrap();
    let db = seed(dir.path(), 10);

    let cancel = Arc::new(AtomicBool::new(false));
    let mut control = ScanControl::with_shared_cancel(Arc::clone(&cancel));
    let flip = Arc::clone(&cancel);
    control.install_row_hook(move |row_idx| {
        // Flip exactly once, at row index 3. Subsequent
        // rows don't re-fire — the first `check()` call
        // after row 3 picks up the flag and aborts.
        if row_idx == 3 {
            flip.store(true, Ordering::SeqCst);
        }
    });

    let err = db
        .execute_with_control("SELECT id, value FROM t.public.items", &control)
        .unwrap_err();
    assert!(is_cancelled(&err), "expected a Cancelled resource error, got {err:?}");
    // And the shared Arc that the hook flipped is observable
    // by the caller — exactly how the wire handler's
    // top-of-loop check inherits the state.
    assert!(cancel.load(Ordering::SeqCst),
        "the shared cancel flag must be set after the hook ran");
}

#[test]
fn hook_that_never_flips_lets_the_scan_run_to_completion() {
    // Regression guard: the hook's mere presence must
    // not cancel the scan. Only flipping the flag does.
    let dir = tempdir().unwrap();
    let db = seed(dir.path(), 5);

    let observed = Arc::new(AtomicBool::new(false));
    let cancel = Arc::new(AtomicBool::new(false));
    let mut control = ScanControl::with_shared_cancel(Arc::clone(&cancel));
    let mark = Arc::clone(&observed);
    control.install_row_hook(move |_row_idx| {
        // Read-only observation; doesn't flip the flag.
        mark.store(true, Ordering::SeqCst);
    });

    let rs = db
        .execute_with_control("SELECT id FROM t.public.items", &control)
        .unwrap();
    match rs {
        bradian_relational::sql::SqlResultSet::Rows { rows, .. } => {
            assert_eq!(rows.len(), 5);
        }
        other => panic!("expected Rows, got {other:?}"),
    }
    assert!(observed.load(Ordering::SeqCst),
        "the hook must have been called at least once");
    assert!(!cancel.load(Ordering::SeqCst),
        "the cancel flag must NOT have been set");
}

#[test]
fn cancellation_at_row_zero_aborts_before_emitting_any_row() {
    // Edge case: flipping the flag at the FIRST row
    // (index 0) still aborts correctly — the hook runs
    // before the check, then the check sees the flag
    // and bails out before any row is counted.
    let dir = tempdir().unwrap();
    let db = seed(dir.path(), 10);

    let cancel = Arc::new(AtomicBool::new(false));
    let mut control = ScanControl::with_shared_cancel(Arc::clone(&cancel));
    let flip = Arc::clone(&cancel);
    control.install_row_hook(move |row_idx| {
        if row_idx == 0 {
            flip.store(true, Ordering::SeqCst);
        }
    });

    let err = db
        .execute_with_control("SELECT id FROM t.public.items", &control)
        .unwrap_err();
    assert!(is_cancelled(&err), "expected a Cancelled resource error, got {err:?}");
}
