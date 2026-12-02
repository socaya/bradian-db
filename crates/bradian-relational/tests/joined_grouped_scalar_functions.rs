//! ADR 0378 — regression guard proving that ADR 0377's
//! grouped-scalar-function support works for free on
//! joined grouped SELECTs too. The dispatch:
//!
//! 1. `execute_join_grouped` builds composite rows whose
//!    columns are named `alias.col`.
//! 2. It passes `select_items` through to
//!    `evaluate_grouped` with the composite table.
//! 3. `evaluate_grouped` runs ADR 0377's `func_column_refs`
//!    check — which compares the function's `ColumnRef`
//!    names against `group_keys`. Both sides use the
//!    `alias.col` string form in a joined grouped SELECT,
//!    so the check passes without any changes.
//!
//! If this test passes, the ADR 0376 follow-up
//! "function projections in joined SELECT" is a no-op.
//! If it fails, we have a real bug to chase.

use bradian_relational::sql::{SqlEngine, SqlResultSet};
use bradian_relational::typed_table::Value;
use bradian_relational::DataType;
use tempfile::tempdir;

#[test]
fn joined_grouped_select_with_scalar_function_on_group_key_works() {
    let dir = tempdir().unwrap();
    let db = SqlEngine::open(dir.path()).unwrap();
    for stmt in [
        "CREATE DATABASE t",
        "CREATE SCHEMA t.public",
        "CREATE TABLE t.public.orders (id BIGINT NOT NULL, cat TEXT NOT NULL, PRIMARY KEY(id))",
        "CREATE TABLE t.public.items (id BIGINT NOT NULL, order_id BIGINT NOT NULL, qty BIGINT NOT NULL, PRIMARY KEY(id))",
        "INSERT INTO t.public.orders(id, cat) VALUES(1, 'alpha')",
        "INSERT INTO t.public.orders(id, cat) VALUES(2, 'alpha')",
        "INSERT INTO t.public.orders(id, cat) VALUES(3, 'bravo')",
        "INSERT INTO t.public.items(id, order_id, qty) VALUES(10, 1, 100)",
        "INSERT INTO t.public.items(id, order_id, qty) VALUES(11, 2, 200)",
        "INSERT INTO t.public.items(id, order_id, qty) VALUES(12, 3, 300)",
    ] { db.execute(stmt).unwrap(); }
    // UPPER(a.cat) alongside COUNT(*) over a two-table
    // inner join with GROUP BY a.cat. ADR 0377 already
    // handles the composite-table case; this test pins
    // the behaviour so a future refactor can't regress.
    let rs = db.execute(
        "SELECT UPPER(a.cat), COUNT(*) \
         FROM t.public.orders AS a \
         INNER JOIN t.public.items AS b ON a.id = b.order_id \
         GROUP BY a.cat"
    ).unwrap();
    match rs {
        SqlResultSet::Rows { mut rows, column_types, .. } => {
            rows.sort_by_key(|r| if let Value::String(s) = &r[0] { s.clone() } else { String::new() });
            assert_eq!(rows, vec![
                vec![Value::String("ALPHA".into()), Value::Int64(2)],
                vec![Value::String("BRAVO".into()), Value::Int64(1)],
            ]);
            assert_eq!(column_types, vec![DataType::Text, DataType::Int64]);
        }
        other => panic!("expected Rows, got {other:?}"),
    }
}

#[test]
fn joined_grouped_func_over_non_group_qualified_column_is_rejected() {
    // ADR 0378 — the non-group-column rejection in
    // evaluate_grouped triggers the same way for
    // qualified refs. ABS(b.qty) with GROUP BY a.cat
    // must fail because b.qty is not in the key list.
    let dir = tempdir().unwrap();
    let db = SqlEngine::open(dir.path()).unwrap();
    for stmt in [
        "CREATE DATABASE t",
        "CREATE SCHEMA t.public",
        "CREATE TABLE t.public.orders (id BIGINT NOT NULL, cat TEXT NOT NULL, PRIMARY KEY(id))",
        "CREATE TABLE t.public.items (id BIGINT NOT NULL, order_id BIGINT NOT NULL, qty BIGINT NOT NULL, PRIMARY KEY(id))",
        "INSERT INTO t.public.orders(id, cat) VALUES(1, 'alpha')",
        "INSERT INTO t.public.items(id, order_id, qty) VALUES(10, 1, 100)",
    ] { db.execute(stmt).unwrap(); }
    let err = db.execute(
        "SELECT ABS(b.qty) \
         FROM t.public.orders AS a \
         INNER JOIN t.public.items AS b ON a.id = b.order_id \
         GROUP BY a.cat"
    ).unwrap_err();
    let msg = format!("{err}");
    assert!(msg.contains("non-group column") && msg.contains("b.qty"),
        "expected non-group rejection naming b.qty, got {msg}");
}
