//! ADR 0377 — `SelectItem::Func` in a grouped SELECT.
//! Standard-SQL semantics: the function may reference
//! only columns that appear in the GROUP BY key.

use bradian_relational::sql::{SqlEngine, SqlResultSet, SqlError};
use bradian_relational::typed_table::Value;
use bradian_relational::DataType;
use tempfile::tempdir;

fn seed() -> (tempfile::TempDir, SqlEngine) {
    let dir = tempdir().unwrap();
    let db = SqlEngine::open(dir.path()).unwrap();
    for stmt in [
        "CREATE DATABASE t",
        "CREATE SCHEMA t.public",
        "CREATE TABLE t.public.items (id BIGINT NOT NULL, cat TEXT NOT NULL, qty BIGINT NOT NULL, PRIMARY KEY(id))",
        "INSERT INTO t.public.items(id, cat, qty) VALUES(1, 'alpha', 10)",
        "INSERT INTO t.public.items(id, cat, qty) VALUES(2, 'alpha', 20)",
        "INSERT INTO t.public.items(id, cat, qty) VALUES(3, 'bravo', 30)",
    ] { db.execute(stmt).unwrap(); }
    (dir, db)
}

#[test]
fn grouped_upper_over_group_key_returns_one_value_per_bucket() {
    // ADR 0377 — UPPER(cat) alongside COUNT(*) where
    // cat is the GROUP BY key. The result is one row
    // per bucket with UPPER applied to the key value.
    let (_dir, db) = seed();
    let rs = db.execute(
        "SELECT UPPER(cat), COUNT(*) FROM t.public.items GROUP BY cat"
    ).unwrap();
    match rs {
        SqlResultSet::Rows { mut rows, column_types, .. } => {
            // Sorted by key tuple (ADR 0217 convention).
            rows.sort_by_key(|r| if let Value::String(s) = &r[0] { s.clone() } else { String::new() });
            assert_eq!(rows, vec![
                vec![Value::String("ALPHA".into()), Value::Int64(2)],
                vec![Value::String("BRAVO".into()), Value::Int64(1)],
            ]);
            assert_eq!(column_types, vec![DataType::Text, DataType::Int64],
                "ADR 0350 UPPER -> Text; ADR 0348 COUNT(*) -> Int64");
        }
        other => panic!("expected Rows, got {other:?}"),
    }
}

#[test]
fn grouped_length_over_group_key_also_works() {
    // ADR 0377 — LENGTH is a different FuncExpr variant
    // and produces Int64 (not the source column's type).
    let (_dir, db) = seed();
    let rs = db.execute(
        "SELECT LENGTH(cat) FROM t.public.items GROUP BY cat"
    ).unwrap();
    match rs {
        SqlResultSet::Rows { rows, column_types, .. } => {
            // Both "alpha" and "bravo" have 5 chars, so
            // each bucket yields Int64(5). The engine
            // emits in group-key order (alpha, bravo) —
            // same rows either way.
            assert_eq!(rows, vec![
                vec![Value::Int64(5)],
                vec![Value::Int64(5)],
            ]);
            assert_eq!(column_types, vec![DataType::Int64]);
        }
        other => panic!("expected Rows, got {other:?}"),
    }
}

#[test]
fn grouped_func_over_non_group_column_is_rejected() {
    // ADR 0377 — a function referencing a non-group
    // column produces non-deterministic results across
    // a bucket; Postgres rejects, and so do we.
    let (_dir, db) = seed();
    let err = db.execute(
        "SELECT ABS(qty) FROM t.public.items GROUP BY cat"
    ).unwrap_err();
    assert!(matches!(err, SqlError::Unsupported(ref msg)
        if msg.contains("non-group column") && msg.contains("qty")),
        "expected non-group rejection, got {err:?}");
}

#[test]
fn grouped_binop_over_group_key_literal_works() {
    // ADR 0377 — a BinOp whose only column ref is a
    // group key and whose other operand is a literal is
    // accepted. Each bucket evaluates the arithmetic on
    // its key value.
    let (_dir, db) = seed();
    let dir2 = tempdir().unwrap();
    let db2 = SqlEngine::open(dir2.path()).unwrap();
    for stmt in [
        "CREATE DATABASE t",
        "CREATE SCHEMA t.public",
        "CREATE TABLE t.public.items (bucket BIGINT NOT NULL, qty BIGINT NOT NULL, PRIMARY KEY(bucket, qty))",
        "INSERT INTO t.public.items(bucket, qty) VALUES(10, 1)",
        "INSERT INTO t.public.items(bucket, qty) VALUES(10, 2)",
        "INSERT INTO t.public.items(bucket, qty) VALUES(20, 5)",
    ] { db2.execute(stmt).unwrap(); }
    // Unused first `db` from `seed()` kept in scope just so
    // the tempdir lives; this test needs a different
    // schema.
    let _ = db;
    let rs = db2.execute(
        "SELECT bucket + 1, COUNT(*) FROM t.public.items GROUP BY bucket"
    ).unwrap();
    match rs {
        SqlResultSet::Rows { mut rows, column_types, .. } => {
            rows.sort_by_key(|r| if let Value::Int64(n) = &r[0] { *n } else { 0 });
            assert_eq!(rows, vec![
                vec![Value::Int64(11), Value::Int64(2)],
                vec![Value::Int64(21), Value::Int64(1)],
            ]);
            // BinOp over Int64+literal integer → Int64.
            assert_eq!(column_types, vec![DataType::Int64, DataType::Int64]);
        }
        other => panic!("expected Rows, got {other:?}"),
    }
}
