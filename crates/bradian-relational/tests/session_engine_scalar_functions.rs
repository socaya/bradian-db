//! ADR 0376 — the three session engines (DomainSqlEngine,
//! MvccSqlEngine, HistorySqlEngine) now accept `SelectItem::Func`
//! in their SELECT shape. Each test here is a parity check
//! against the main SqlEngine's behaviour from ADR 0232/0350.
//!
//! Scope: scalar function returns the right value AND the
//! audit-visible `column_types` matches `func_result_type`
//! (ADR 0350).

use bradian_relational::domain_sql::DomainSqlEngine;
use bradian_relational::mvcc_sql::MvccSqlEngine;
use bradian_relational::sql::{SqlEngine, SqlResultSet};
use bradian_relational::typed_table::Value;
use bradian_relational::DataType;
use tempfile::tempdir;

fn seed_domain(root: &std::path::Path) -> DomainSqlEngine {
    // DDL goes through the legacy SqlEngine; row writes through
    // the domain session. Standard setup lifted from
    // tests/domain_sql.rs.
    let ddl = SqlEngine::open(root).unwrap();
    for stmt in [
        "CREATE DATABASE t",
        "CREATE SCHEMA t.public",
        "CREATE TABLE t.public.items (id BIGINT NOT NULL, name TEXT NOT NULL, PRIMARY KEY(id))",
    ] {
        ddl.execute(stmt).unwrap();
    }
    drop(ddl);
    let db = DomainSqlEngine::open(root).unwrap();
    db.register_catalog_table("t.public.items").unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute("INSERT INTO t.public.items(id, name) VALUES(1, 'alpha')")?;
        s.execute("INSERT INTO t.public.items(id, name) VALUES(2, 'bravo')")?;
        s.execute("COMMIT")?;
        Ok(())
    }).unwrap();
    db
}

#[test]
fn domain_sql_runs_upper_and_cast_with_engine_sourced_types() {
    let dir = tempdir().unwrap();
    let db = seed_domain(dir.path());
    db.with_session(|s| {
        s.execute("BEGIN")?;
        match s.execute("SELECT UPPER(name) FROM t.public.items WHERE id = 1")? {
            SqlResultSet::Rows { rows, column_types, .. } => {
                assert_eq!(rows, vec![vec![Value::String("ALPHA".into())]]);
                assert_eq!(column_types, vec![DataType::Text],
                    "ADR 0350 UPPER output is Text");
            }
            other => panic!("expected Rows, got {other:?}"),
        }
        match s.execute("SELECT CAST(id AS TEXT) FROM t.public.items WHERE id = 2")? {
            SqlResultSet::Rows { rows, column_types, .. } => {
                assert_eq!(rows, vec![vec![Value::String("2".into())]]);
                assert_eq!(column_types, vec![DataType::Text],
                    "CAST target is Text");
            }
            other => panic!("expected Rows, got {other:?}"),
        }
        // Function alongside a bare column.
        match s.execute("SELECT id, UPPER(name) FROM t.public.items WHERE id = 1")? {
            SqlResultSet::Rows { rows, column_types, .. } => {
                assert_eq!(rows, vec![vec![Value::Int64(1), Value::String("ALPHA".into())]]);
                assert_eq!(column_types, vec![DataType::Int64, DataType::Text]);
            }
            other => panic!("expected Rows, got {other:?}"),
        }
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn mvcc_sql_runs_length_with_engine_sourced_int64() {
    // MvccSqlEngine requires DDL via the main engine + an
    // explicit DomainSqlEngine registration before the MVCC
    // engine will open the root (see tests/base_group_by.rs).
    let dir = tempdir().unwrap();
    {
        let ddl = SqlEngine::open(dir.path()).unwrap();
        for stmt in [
            "CREATE DATABASE t",
            "CREATE SCHEMA t.public",
            "CREATE TABLE t.public.items (id BIGINT NOT NULL, name TEXT NOT NULL, PRIMARY KEY(id))",
        ] { ddl.execute(stmt).unwrap(); }
    }
    {
        let dom = DomainSqlEngine::open(dir.path()).unwrap();
        dom.register_catalog_table("t.public.items").unwrap();
    }
    let mvcc = MvccSqlEngine::open(dir.path()).unwrap();
    mvcc.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute("INSERT INTO t.public.items(id, name) VALUES(1, 'alpha')")?;
        s.execute("COMMIT")?;
        Ok(())
    }).unwrap();
    mvcc.with_session(|s| {
        s.execute("BEGIN")?;
        match s.execute("SELECT LENGTH(name) FROM t.public.items WHERE id = 1")? {
            SqlResultSet::Rows { rows, column_types, .. } => {
                assert_eq!(rows, vec![vec![Value::Int64(5)]],
                    "LENGTH(\"alpha\") is 5 chars");
                assert_eq!(column_types, vec![DataType::Int64],
                    "ADR 0350 LENGTH output is Int64");
            }
            other => panic!("expected Rows, got {other:?}"),
        }
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}
