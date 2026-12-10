use bradian_relational::sql::{SqlEngine, StreamSummary};
use bradian_relational::runtime_limits::ScanControl;
use bradian_relational::typed_table::Value;
use tempfile::tempdir;

fn seed() -> (tempfile::TempDir, SqlEngine) {
    let dir = tempdir().unwrap();
    let db = SqlEngine::open(dir.path()).unwrap();
    for sql in [
        "CREATE DATABASE t",
        "CREATE SCHEMA t.public",
        "CREATE TABLE t.public.items (id BIGINT NOT NULL, label TEXT, PRIMARY KEY(id))",
        "INSERT INTO t.public.items(id, label) VALUES(1, 'alpha')",
        "INSERT INTO t.public.items(id, label) VALUES(2, 'beta')",
    ] { db.execute(sql).unwrap(); }
    (dir, db)
}

#[test]
fn execute_streaming_select_delivers_rows_and_summary() {
    let (_dir, db) = seed();
    let mut header_cols: Vec<String> = Vec::new();
    let mut collected: Vec<Vec<Value>> = Vec::new();
    let s = db.execute_streaming(
        "SELECT id, label FROM t.public.items",
        &ScanControl::default(),
        |cols, _types| header_cols = cols.to_vec(),
        |row| { collected.push(row); Ok(()) },
    ).unwrap();
    assert_eq!(header_cols, vec!["id".to_string(), "label".into()]);
    assert_eq!(collected.len(), 2);
    assert_eq!(collected[0][0], Value::Int64(1));
    assert_eq!(collected[0][1], Value::String("alpha".into()));
    assert_eq!(s, StreamSummary::Rows { rows_returned: 2 });
}

#[test]
fn execute_streaming_insert_returns_command_summary_without_header_or_rows() {
    let (_dir, db) = seed();
    let mut header_fired = false;
    let mut row_count = 0;
    let s = db.execute_streaming(
        "INSERT INTO t.public.items(id, label) VALUES(3, 'gamma')",
        &ScanControl::default(),
        |_, _| header_fired = true,
        |_| { row_count += 1; Ok(()) },
    ).unwrap();
    assert!(!header_fired, "command path must not fire the header callback");
    assert_eq!(row_count, 0, "command path must not fire row callbacks");
    assert_eq!(s, StreamSummary::Command { affected: 1 });
}

#[test]
fn execute_streaming_row_callback_error_aborts_the_stream() {
    let (_dir, db) = seed();
    let mut delivered = 0;
    let result = db.execute_streaming(
        "SELECT id FROM t.public.items",
        &ScanControl::default(),
        |_, _| {},
        |_| {
            delivered += 1;
            if delivered == 1 {
                Err(bradian_relational::sql::SqlError::Unsupported("stop".into()))
            } else {
                Ok(())
            }
        },
    );
    assert!(result.is_err(), "row callback error must surface");
    assert_eq!(delivered, 1, "subsequent rows must not fire after a callback error");
}

#[test]
fn execute_streaming_parse_error_surfaces_before_any_callback() {
    let (_dir, db) = seed();
    let mut header_fired = false;
    let mut row_fired = false;
    let result = db.execute_streaming(
        "SELECT no_such_col FROM t.public.items",
        &ScanControl::default(),
        |_, _| header_fired = true,
        |_| { row_fired = true; Ok(()) },
    );
    assert!(result.is_err());
    assert!(!header_fired);
    assert!(!row_fired);
}
