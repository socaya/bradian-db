//! Documented SQL subset conformance corpus (ADR 0055).
//!
//! Each test proves exactly one row of `docs/reference/BRADIAN_SQL_SUBSET.md`.
//! Tests use only the three public engine APIs; no engine internals are reached.

use bradian_relational::domain_sql::DomainSqlEngine;
use bradian_relational::history_migration::migrate_shared_to_history;
use bradian_relational::history_sql::HistorySqlEngine;
use bradian_relational::sql::{SqlEngine, SqlError, SqlResultSet};
use bradian_relational::typed_table::Value;
use bradian_relational::DataType;
use tempfile::tempdir;

// ---------- test fixtures ----------

fn sql_engine(root: &std::path::Path) -> SqlEngine {
    SqlEngine::open(root).unwrap()
}

fn seed_single_table(engine: &SqlEngine) {
    for sql in [
        "CREATE DATABASE test",
        "CREATE SCHEMA test.public",
        "CREATE TABLE test.public.items (id BIGINT NOT NULL, amount BIGINT NOT NULL, PRIMARY KEY(id))",
    ] {
        assert_eq!(engine.execute(sql).unwrap(), SqlResultSet::Command { affected: 0 });
    }
}

fn seed_history() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempdir().unwrap();
    let source = dir.path().join("legacy-shared");
    let history = dir.path().join("durable-history");
    {
        let ddl = SqlEngine::open(&source).unwrap();
        for sql in [
            "CREATE DATABASE bank",
            "CREATE SCHEMA bank.public",
            "CREATE TABLE bank.public.accounts (id BIGINT NOT NULL, balance BIGINT NOT NULL, PRIMARY KEY(id))",
            "CREATE TABLE bank.public.movements (id BIGINT NOT NULL, amount BIGINT NOT NULL, PRIMARY KEY(id))",
        ] { ddl.execute(sql).unwrap(); }
    }
    {
        let db = DomainSqlEngine::open(&source).unwrap();
        db.register_catalog_table("bank.public.accounts").unwrap();
        db.register_catalog_table("bank.public.movements").unwrap();
        db.with_session(|s| {
            s.execute("BEGIN")?;
            s.execute("INSERT INTO bank.public.accounts(id,balance) VALUES(1,1000)")?;
            s.execute("INSERT INTO bank.public.accounts(id,balance) VALUES(2,600)")?;
            s.execute("INSERT INTO bank.public.movements(id,amount) VALUES(10,25)")?;
            s.execute("COMMIT")?;
            Ok(())
        }).unwrap();
    }
    migrate_shared_to_history(&source, &history).unwrap();
    (dir, history)
}

// ---------- §2. literal syntax ----------

#[test]
fn literal_integer_positive() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    seed_single_table(&db);
    db.execute("INSERT INTO test.public.items (id,amount) VALUES (1,42)").unwrap();
    let rows = db.execute("SELECT amount FROM test.public.items WHERE id=1").unwrap();
    assert_eq!(rows, SqlResultSet::Rows {
        columns: vec!["amount".into()],
        rows: vec![vec![Value::Int64(42)]], column_types: vec![DataType::Int64],
    });
}

#[test]
fn literal_integer_negative() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    seed_single_table(&db);
    db.execute("INSERT INTO test.public.items (id,amount) VALUES (1,-100)").unwrap();
    assert_eq!(
        db.execute("SELECT amount FROM test.public.items WHERE id=1").unwrap(),
        SqlResultSet::Rows {
            columns: vec!["amount".into()],
            rows: vec![vec![Value::Int64(-100)]], column_types: vec![DataType::Int64],
        },
    );
}

#[test]
fn literal_text_empty_and_escaped_and_utf8() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    for sql in [
        "CREATE DATABASE test",
        "CREATE SCHEMA test.public",
        "CREATE TABLE test.public.notes (id BIGINT NOT NULL, body TEXT NULL, PRIMARY KEY(id))",
    ] { db.execute(sql).unwrap(); }
    db.execute("INSERT INTO test.public.notes (id,body) VALUES (1,'')").unwrap();
    db.execute("INSERT INTO test.public.notes (id,body) VALUES (2,'it''s ok')").unwrap();
    db.execute("INSERT INTO test.public.notes (id,body) VALUES (3,'é')").unwrap();
    assert_eq!(
        db.execute("SELECT body FROM test.public.notes WHERE id=1").unwrap(),
        SqlResultSet::Rows { columns: vec!["body".into()], rows: vec![vec![Value::String(String::new())]], column_types: vec![DataType::Text] },
    );
    assert_eq!(
        db.execute("SELECT body FROM test.public.notes WHERE id=2").unwrap(),
        SqlResultSet::Rows { columns: vec!["body".into()], rows: vec![vec![Value::String("it's ok".into())]], column_types: vec![DataType::Text] },
    );
    assert_eq!(
        db.execute("SELECT body FROM test.public.notes WHERE id=3").unwrap(),
        SqlResultSet::Rows { columns: vec!["body".into()], rows: vec![vec![Value::String("é".into())]], column_types: vec![DataType::Text] },
    );
}

#[test]
fn literal_boolean_and_null_case_insensitive() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    for sql in [
        "CREATE DATABASE test",
        "CREATE SCHEMA test.public",
        "CREATE TABLE test.public.flags (id BIGINT NOT NULL, flag BOOLEAN NULL, PRIMARY KEY(id))",
    ] { db.execute(sql).unwrap(); }
    db.execute("INSERT INTO test.public.flags (id,flag) VALUES (1,TRUE)").unwrap();
    db.execute("INSERT INTO test.public.flags (id,flag) VALUES (2,false)").unwrap();
    db.execute("INSERT INTO test.public.flags (id,flag) VALUES (3,null)").unwrap();
    assert_eq!(
        db.execute("SELECT flag FROM test.public.flags WHERE id=1").unwrap(),
        SqlResultSet::Rows { columns: vec!["flag".into()], rows: vec![vec![Value::Boolean(true)]], column_types: vec![DataType::Boolean] },
    );
    assert_eq!(
        db.execute("SELECT flag FROM test.public.flags WHERE id=2").unwrap(),
        SqlResultSet::Rows { columns: vec!["flag".into()], rows: vec![vec![Value::Boolean(false)]], column_types: vec![DataType::Boolean] },
    );
    assert_eq!(
        db.execute("SELECT flag FROM test.public.flags WHERE id=3").unwrap(),
        SqlResultSet::Rows { columns: vec!["flag".into()], rows: vec![vec![Value::Null]], column_types: vec![DataType::Boolean] },
    );
}

// ---------- §1. data types ----------

#[test]
fn type_int32_and_int64_and_varchar_and_decimal_round_trip() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    for sql in [
        "CREATE DATABASE test",
        "CREATE SCHEMA test.public",
        "CREATE TABLE test.public.catalog (
            id INT NOT NULL,
            big BIGINT NOT NULL,
            label VARCHAR(16) NOT NULL,
            price DECIMAL(6,2) NOT NULL,
            PRIMARY KEY(id)
        )",
    ] { db.execute(sql).unwrap(); }
    db.execute(
        "INSERT INTO test.public.catalog (id,big,label,price) VALUES (1,9000000000,'widget',12.34)",
    ).unwrap();
    let rows = db.execute("SELECT id,big,label,price FROM test.public.catalog WHERE id=1").unwrap();
    match rows {
        SqlResultSet::Rows { columns, rows, .. } => {
            assert_eq!(columns, vec!["id", "big", "label", "price"]);
            assert_eq!(rows.len(), 1);
            assert!(matches!(rows[0][0], Value::Int32(1)));
            assert!(matches!(rows[0][1], Value::Int64(9_000_000_000)));
            match &rows[0][2] {
                Value::String(s) => assert_eq!(s, "widget"),
                other => panic!("expected String for VARCHAR, got {other:?}"),
            }
            // DECIMAL(6,2) stores raw units scaled to the column's declared scale.
            assert!(matches!(rows[0][3], Value::Decimal(1234)));
        }
        _ => panic!("expected rows"),
    }
}

// ---------- §3-§4. DDL + DML on SqlEngine ----------

#[test]
fn ddl_create_and_insert_select_update_delete_cycle() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    seed_single_table(&db);
    assert_eq!(
        db.execute("INSERT INTO test.public.items (id,amount) VALUES (1,10)").unwrap(),
        SqlResultSet::Command { affected: 1 },
    );
    assert_eq!(
        db.execute("INSERT INTO test.public.items (amount,id) VALUES (20,2)").unwrap(),
        SqlResultSet::Command { affected: 1 },
    );
    assert_eq!(
        db.execute("UPDATE test.public.items SET amount=30 WHERE id=1").unwrap(),
        SqlResultSet::Command { affected: 1 },
    );
    assert_eq!(
        db.execute("DELETE FROM test.public.items WHERE id=2").unwrap(),
        SqlResultSet::Command { affected: 1 },
    );
    assert_eq!(
        db.execute("SELECT * FROM test.public.items").unwrap(),
        SqlResultSet::Rows {
            columns: vec!["id".into(), "amount".into()],
            rows: vec![vec![Value::Int64(1), Value::Int64(30)]], column_types: vec![DataType::Int64, DataType::Int64],
        },
    );
}

// ---------- §4. rejections common to all engines ----------

fn is_unsupported(err: SqlError) -> bool {
    matches!(err, SqlError::Unsupported(_) | SqlError::Syntax(_))
}

#[test]
fn rejects_sql_comments_dash_and_block() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    seed_single_table(&db);
    assert!(is_unsupported(db.execute("-- note\nSELECT * FROM test.public.items").unwrap_err()));
    assert!(is_unsupported(db.execute("/* note */ SELECT * FROM test.public.items").unwrap_err()));
}

#[test]
fn rejects_multi_statement_in_a_single_execute() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    seed_single_table(&db);
    // Trailing content after the first terminator is not accepted by execute().
    let err = db.execute(
        "INSERT INTO test.public.items (id,amount) VALUES (1,1); INSERT INTO test.public.items (id,amount) VALUES (2,2)",
    ).unwrap_err();
    assert!(matches!(err, SqlError::Syntax(_) | SqlError::Unsupported(_)));
}

#[test]
fn rejects_partial_primary_key_predicate() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    for sql in [
        "CREATE DATABASE test",
        "CREATE SCHEMA test.public",
        "CREATE TABLE test.public.composite (
            a BIGINT NOT NULL, b BIGINT NOT NULL, v BIGINT NOT NULL,
            PRIMARY KEY(a,b)
        )",
    ] { db.execute(sql).unwrap(); }
    db.execute("INSERT INTO test.public.composite (a,b,v) VALUES (1,1,99)").unwrap();
    let err = db.execute("DELETE FROM test.public.composite WHERE a=1").unwrap_err();
    assert!(is_unsupported(err));
}

#[test]
fn rejects_join_aggregate_and_or_and_range_and_alias() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    seed_single_table(&db);
    for sql in [
        "SELECT i.* FROM test.public.items i JOIN test.public.items j ON i.id=j.id",
        "SELECT COUNT(*) FROM test.public.items",
        "SELECT * FROM test.public.items WHERE id=1 OR id=2",
        "SELECT * FROM test.public.items WHERE id>1",
        "SELECT amount AS total FROM test.public.items",
        "SELECT DISTINCT amount FROM test.public.items",
        "SELECT * FROM test.public.items UNION SELECT * FROM test.public.items",
    ] {
        let err = db.execute(sql).unwrap_err();
        assert!(is_unsupported(err), "statement should be rejected: {sql}");
    }
}

// ---------- §5. SqlEngine transactions ----------

#[test]
fn sql_engine_session_commit_publishes_single_wal_batch() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    seed_single_table(&db);
    db.with_sql_session("test.public.items", |s| {
        s.execute("BEGIN")?;
        s.execute("INSERT INTO test.public.items (id,amount) VALUES (1,10)")?;
        s.execute("INSERT INTO test.public.items (id,amount) VALUES (2,20)")?;
        s.execute("COMMIT")?;
        Ok(())
    }).unwrap();
    assert_eq!(
        db.execute("SELECT amount FROM test.public.items WHERE id=1").unwrap(),
        SqlResultSet::Rows { columns: vec!["amount".into()], rows: vec![vec![Value::Int64(10)]], column_types: vec![DataType::Int64] },
    );
}

#[test]
fn sql_engine_session_rollback_discards_staged_changes() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    seed_single_table(&db);
    db.execute("INSERT INTO test.public.items (id,amount) VALUES (1,10)").unwrap();
    db.with_sql_session("test.public.items", |s| {
        s.execute("BEGIN")?;
        s.execute("UPDATE test.public.items SET amount=99 WHERE id=1")?;
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
    assert_eq!(
        db.execute("SELECT amount FROM test.public.items WHERE id=1").unwrap(),
        SqlResultSet::Rows { columns: vec!["amount".into()], rows: vec![vec![Value::Int64(10)]], column_types: vec![DataType::Int64] },
    );
}

// ---------- §6. DomainSqlEngine transactions ----------

#[test]
fn domain_cross_table_commit_publishes_atomically() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    {
        let ddl = SqlEngine::open(&source).unwrap();
        for sql in [
            "CREATE DATABASE bank",
            "CREATE SCHEMA bank.public",
            "CREATE TABLE bank.public.accounts (id BIGINT NOT NULL, balance BIGINT NOT NULL, PRIMARY KEY(id))",
            "CREATE TABLE bank.public.movements (id BIGINT NOT NULL, amount BIGINT NOT NULL, PRIMARY KEY(id))",
        ] { ddl.execute(sql).unwrap(); }
    }
    let db = DomainSqlEngine::open(&source).unwrap();
    db.register_catalog_table("bank.public.accounts").unwrap();
    db.register_catalog_table("bank.public.movements").unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute("INSERT INTO bank.public.accounts (id,balance) VALUES (1,100)")?;
        s.execute("INSERT INTO bank.public.movements (id,amount) VALUES (7,25)")?;
        s.execute("COMMIT")?;
        Ok(())
    }).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        assert_eq!(
            s.execute("SELECT balance FROM bank.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(100)]], column_types: vec![DataType::Int64] },
        );
        assert_eq!(
            s.execute("SELECT amount FROM bank.public.movements WHERE id=7")?,
            SqlResultSet::Rows { columns: vec!["amount".into()], rows: vec![vec![Value::Int64(25)]], column_types: vec![DataType::Int64] },
        );
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn domain_rollback_discards_cross_table_changes() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("src");
    {
        let ddl = SqlEngine::open(&source).unwrap();
        for sql in [
            "CREATE DATABASE bank",
            "CREATE SCHEMA bank.public",
            "CREATE TABLE bank.public.accounts (id BIGINT NOT NULL, balance BIGINT NOT NULL, PRIMARY KEY(id))",
        ] { ddl.execute(sql).unwrap(); }
    }
    let db = DomainSqlEngine::open(&source).unwrap();
    db.register_catalog_table("bank.public.accounts").unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute("INSERT INTO bank.public.accounts (id,balance) VALUES (1,100)")?;
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        assert_eq!(
            s.execute("SELECT balance FROM bank.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![], column_types: vec![DataType::Int64] },
        );
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

// ---------- §7. HistorySqlEngine sessions ----------

#[test]
fn history_begin_commit_round_trip() {
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        assert_eq!(
            s.execute("SELECT balance FROM bank.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(1000)]], column_types: vec![DataType::Int64] },
        );
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn history_savepoint_rollback_to_discards_only_post_marker_work() {
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute("UPDATE bank.public.accounts SET balance=1100 WHERE id=1")?;
        s.execute("SAVEPOINT after_first")?;
        s.execute("UPDATE bank.public.accounts SET balance=9999 WHERE id=1")?;
        s.execute("ROLLBACK TO after_first")?;
        s.execute("COMMIT")?;
        Ok(())
    }).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        assert_eq!(
            s.execute("SELECT balance FROM bank.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(1100)]], column_types: vec![DataType::Int64] },
        );
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn history_begin_with_read_validation_is_accepted() {
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN TRANSACTION WITH READ VALIDATION")?;
        assert_eq!(
            s.execute("SELECT balance FROM bank.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(1000)]], column_types: vec![DataType::Int64] },
        );
        s.execute("COMMIT")?;
        Ok(())
    }).unwrap();
}

// ---------- §8. UPDATE expressions on HistorySqlEngine ----------

#[test]
fn update_expression_arithmetic_on_bigint() {
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute("UPDATE bank.public.accounts SET balance = balance + 25 WHERE id=1")?;
        assert_eq!(
            s.execute("SELECT balance FROM bank.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(1025)]], column_types: vec![DataType::Int64] },
        );
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn update_expression_parentheses_override_precedence() {
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute("UPDATE bank.public.accounts SET balance = (balance + 10) * 2 WHERE id=1")?;
        assert_eq!(
            s.execute("SELECT balance FROM bank.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(2020)]], column_types: vec![DataType::Int64] },
        );
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

// ---------- §10. Ordered historical queries ----------

#[test]
fn ordered_order_by_limit_offset() {
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    let rows = db.with_session(|s| {
        s.execute("BEGIN")?;
        let r = s.execute("SELECT id FROM bank.public.accounts ORDER BY id DESC LIMIT 2 OFFSET 0")?;
        s.execute("ROLLBACK")?;
        Ok(r)
    }).unwrap();
    assert_eq!(
        rows,
        SqlResultSet::Rows {
            columns: vec!["id".into()],
            rows: vec![vec![Value::Int64(2)], vec![Value::Int64(1)]], column_types: vec![DataType::Int64],
        },
    );
}

#[test]
fn ordered_rejects_oversized_limit() {
    // A LIMIT above the configured ceiling is refused by the parser; the
    // statement error aborts the enclosing session automatically. We capture
    // the inner result and let the session unwind without a trailing ROLLBACK,
    // which would itself fail with "ROLLBACK without BEGIN" after the abort.
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    let outcome = db.with_session(|s| {
        s.execute("BEGIN")?;
        Ok(s.execute("SELECT id FROM bank.public.accounts LIMIT 999999999"))
    }).unwrap();
    assert!(outcome.is_err(), "oversized LIMIT must be refused");
}

// ---------- §11. AS OF ----------

#[test]
fn as_of_returns_committed_rows_at_lsn() {
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    // Capture a snapshot LSN, then mutate, then query AS OF the snapshot LSN.
    let snapshot_lsn = db.with_session(|s| {
        s.execute("BEGIN")?;
        let before = s.execute("SELECT balance FROM bank.public.accounts WHERE id=1")?;
        assert!(matches!(before, SqlResultSet::Rows { .. }));
        s.execute("ROLLBACK")?;
        Ok(db.last_lsn())
    }).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute("UPDATE bank.public.accounts SET balance=5000 WHERE id=1")?;
        s.execute("COMMIT")?;
        Ok(())
    }).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        let now = s.execute("SELECT balance FROM bank.public.accounts WHERE id=1")?;
        assert_eq!(now, SqlResultSet::Rows {
            columns: vec!["balance".into()],
            rows: vec![vec![Value::Int64(5000)]], column_types: vec![DataType::Int64],
        });
        let historical = s.execute(&format!(
            "SELECT balance FROM bank.public.accounts AS OF {snapshot_lsn} WHERE id=1"
        ))?;
        assert_eq!(historical, SqlResultSet::Rows {
            columns: vec!["balance".into()],
            rows: vec![vec![Value::Int64(1000)]], column_types: vec![DataType::Int64],
        });
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn as_of_is_rejected_in_a_read_validation_session() {
    // AS OF reads in a read-validation session are refused. The statement
    // error aborts the enclosing session; no trailing ROLLBACK is issued.
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    let outcome = db.with_session(|s| {
        s.execute("BEGIN TRANSACTION WITH READ VALIDATION")?;
        Ok(s.execute("SELECT balance FROM bank.public.accounts AS OF 1 WHERE id=1"))
    }).unwrap();
    assert!(outcome.is_err(), "AS OF with read validation must be refused");
}

// ---------- §9. Schema evolution ----------

#[test]
fn alter_add_nullable_column_lets_old_rows_read_null_when_epoch_writes_enabled() {
    // ALTER requires epoch-tagged rows (G35+). A freshly migrated G23 history
    // domain must explicitly opt in to epoch encoding before ALTER is accepted.
    let (_dir, history) = seed_history();
    let mut db = HistorySqlEngine::open(&history).unwrap();
    db.enable_epoch_row_writes().unwrap();
    db.execute_ddl(
        "ALTER TABLE bank.public.accounts ADD COLUMN memo TEXT NULL",
    ).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        assert_eq!(
            s.execute("SELECT memo FROM bank.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["memo".into()], rows: vec![vec![Value::Null]], column_types: vec![DataType::Text] },
        );
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn alter_without_epoch_encoding_is_refused_on_a_migrated_history_domain() {
    // ADR 0055 captures the concrete engine behavior: without an explicit
    // `enable_epoch_row_writes` opt-in, the migrated history domain refuses
    // ALTER rather than silently rewriting legacy rows.
    let (_dir, history) = seed_history();
    let mut db = HistorySqlEngine::open(&history).unwrap();
    assert!(db
        .execute_ddl("ALTER TABLE bank.public.accounts ADD COLUMN memo TEXT NULL")
        .is_err());
}

#[test]
fn alter_rejects_drop_column_rename_and_type_change() {
    let (_dir, history) = seed_history();
    let mut db = HistorySqlEngine::open(&history).unwrap();
    for ddl in [
        "ALTER TABLE bank.public.accounts DROP COLUMN balance",
        "ALTER TABLE bank.public.accounts RENAME COLUMN balance TO equity",
        "ALTER TABLE bank.public.accounts ALTER COLUMN balance TYPE TEXT",
    ] {
        assert!(db.execute_ddl(ddl).is_err(), "should be rejected: {ddl}");
    }
}

// ---------- extended corpus (ADR 0055 §14) ----------

#[test]
fn describe_table_as_of_returns_schema_rows() {
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    let lsn = db.last_lsn();
    let rows = db.with_session(|s| {
        s.execute("BEGIN")?;
        let r = s.execute(&format!(
            "DESCRIBE TABLE bank.public.accounts AS OF {lsn}"
        ))?;
        s.execute("ROLLBACK")?;
        Ok(r)
    }).unwrap();
    match rows {
        SqlResultSet::Rows { columns, rows, .. } => {
            assert_eq!(columns, vec!["column_name", "data_type", "nullable", "schema_registered_lsn"]);
            // At least the `id` and `balance` columns must be present.
            let names: Vec<_> = rows.iter().map(|r| match &r[0] {
                Value::String(s) => s.clone(),
                _ => panic!("expected column_name string"),
            }).collect();
            assert!(names.contains(&"id".to_string()));
            assert!(names.contains(&"balance".to_string()));
        }
        _ => panic!("expected rows"),
    }
}

#[test]
fn describe_without_as_of_is_rejected() {
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    let outcome = db.with_session(|s| {
        s.execute("BEGIN")?;
        Ok(s.execute("DESCRIBE TABLE bank.public.accounts"))
    }).unwrap();
    assert!(outcome.is_err(), "DESCRIBE without AS OF must be refused");
}

#[test]
fn release_savepoint_confirms_prior_work_and_allows_commit() {
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute("UPDATE bank.public.accounts SET balance=1100 WHERE id=1")?;
        s.execute("SAVEPOINT marker")?;
        s.execute("UPDATE bank.public.accounts SET balance=1200 WHERE id=1")?;
        s.execute("RELEASE SAVEPOINT marker")?;
        s.execute("COMMIT")?;
        Ok(())
    }).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        assert_eq!(
            s.execute("SELECT balance FROM bank.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(1200)]], column_types: vec![DataType::Int64] },
        );
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn insert_default_uses_the_column_default_at_the_target_schema() {
    let (_dir, history) = seed_history();
    let mut db = HistorySqlEngine::open(&history).unwrap();
    db.enable_epoch_row_writes().unwrap();
    db.execute_ddl(
        "ALTER TABLE bank.public.accounts ADD COLUMN memo TEXT NOT NULL DEFAULT 'none'",
    ).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute("INSERT INTO bank.public.accounts (id,balance,memo) VALUES (99,0,DEFAULT)")?;
        assert_eq!(
            s.execute("SELECT memo FROM bank.public.accounts WHERE id=99")?,
            SqlResultSet::Rows { columns: vec!["memo".into()], rows: vec![vec![Value::String("none".into())]], column_types: vec![DataType::Text] },
        );
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn update_expression_boundary_at_32_nested_parentheses_is_accepted() {
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    // 32 open parens + 32 close parens around a single column reference
    // is at the published nesting-depth boundary.
    let open = "(".repeat(32);
    let close = ")".repeat(32);
    let expr = format!("UPDATE bank.public.accounts SET balance = {open}balance{close} + 1 WHERE id=1");
    db.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute(&expr)?;
        assert_eq!(
            s.execute("SELECT balance FROM bank.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(1001)]], column_types: vec![DataType::Int64] },
        );
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn update_expression_rejects_nesting_beyond_published_depth() {
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    // One level past the 32-nesting-depth ceiling must refuse.
    let open = "(".repeat(33);
    let close = ")".repeat(33);
    let expr = format!("UPDATE bank.public.accounts SET balance = {open}balance{close} WHERE id=1");
    let outcome = db.with_session(|s| {
        s.execute("BEGIN")?;
        Ok(s.execute(&expr))
    }).unwrap();
    assert!(outcome.is_err(), "nesting beyond the published depth must refuse");
}

#[test]
fn update_expression_rejects_arithmetic_on_text_target() {
    // Arithmetic right-hand side is refused when the target column is TEXT.
    let (_dir, history) = seed_history();
    let mut db = HistorySqlEngine::open(&history).unwrap();
    db.enable_epoch_row_writes().unwrap();
    db.execute_ddl(
        "ALTER TABLE bank.public.accounts ADD COLUMN label TEXT NULL",
    ).unwrap();
    let outcome = db.with_session(|s| {
        s.execute("BEGIN")?;
        Ok(s.execute("UPDATE bank.public.accounts SET label = balance + 1 WHERE id=1"))
    }).unwrap();
    assert!(outcome.is_err(), "arithmetic on TEXT target must refuse");
}

#[test]
fn update_expression_boundary_at_128_nodes_is_accepted() {
    // Node accounting: atom (literal/column/unary) and each binary operator
    // both spend one node. Parentheses spend zero. Construct exactly 128
    // nodes with `-balance + 1 + ...` where the unary gives 2 nodes and each
    // `+ 1` term adds 2 nodes (64 operator+atom pairs, 63 terms after the
    // unary plus the unary itself): 2 + 2 * 63 = 128.
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    let repeated = std::iter::repeat_n(" + 1", 63).collect::<String>();
    let expr = format!(
        "UPDATE bank.public.accounts SET balance = -balance{repeated} WHERE id=1"
    );
    db.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute(&expr)?;
        // Starting balance 1000 => -1000 + 63 = -937.
        assert_eq!(
            s.execute("SELECT balance FROM bank.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(-937)]], column_types: vec![DataType::Int64] },
        );
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn update_expression_at_129_nodes_is_refused() {
    // `balance + 1 + ... (64 times)` = 1 + 2 * 64 = 129 nodes, one past the
    // published 128-node budget.
    let (_dir, history) = seed_history();
    let db = HistorySqlEngine::open(&history).unwrap();
    let repeated = std::iter::repeat_n(" + 1", 64).collect::<String>();
    let expr = format!(
        "UPDATE bank.public.accounts SET balance = balance{repeated} WHERE id=1"
    );
    let outcome = db.with_session(|s| {
        s.execute("BEGIN")?;
        Ok(s.execute(&expr))
    }).unwrap();
    assert!(outcome.is_err(), "129-node expression must be refused");
}

#[test]
fn unsupported_data_types_in_create_table_are_rejected() {
    // ADR 0113 reversed the TimestampTz / Uuid / JSON boundary:
    // all three are now reachable from CREATE TABLE. The
    // remaining honest-boundary types are any OTHER non-
    // standard type names, which still fail.
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    for sql in [
        "CREATE DATABASE test",
        "CREATE SCHEMA test.public",
    ] { db.execute(sql).unwrap(); }
    for ddl in [
        "CREATE TABLE test.public.e (id BIGINT NOT NULL, b BLOB NOT NULL, PRIMARY KEY(id))",
        "CREATE TABLE test.public.f (id BIGINT NOT NULL, x FLOAT NOT NULL, PRIMARY KEY(id))",
    ] {
        let err = db.execute(ddl).unwrap_err();
        assert!(
            matches!(err, SqlError::Unsupported(_) | SqlError::Syntax(_)),
            "should be rejected: {ddl}, got {err:?}",
        );
    }
}

// ---------- ADR 0112 additions: §5 rejected grammar ----------

#[test]
fn join_syntax_in_select_is_rejected() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    seed_single_table(&db);
    for sql in [
        "SELECT a.id FROM test.public.items a JOIN test.public.items b ON a.id = b.id",
        "SELECT * FROM test.public.items INNER JOIN test.public.items ON 1=1",
    ] {
        let err = db.execute(sql).unwrap_err();
        assert!(
            matches!(err, SqlError::Unsupported(_) | SqlError::Syntax(_)),
            "JOIN must be rejected: {sql}, got {err:?}",
        );
    }
}

#[test]
fn subquery_in_where_is_rejected() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    seed_single_table(&db);
    let err = db.execute(
        "SELECT id FROM test.public.items WHERE id IN (SELECT id FROM test.public.items)"
    ).unwrap_err();
    assert!(
        matches!(err, SqlError::Unsupported(_) | SqlError::Syntax(_)),
        "subquery must be rejected; got {err:?}",
    );
}

#[test]
fn select_without_from_is_rejected() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    let err = db.execute("SELECT 1").unwrap_err();
    assert!(
        matches!(err, SqlError::Unsupported(_) | SqlError::Syntax(_)),
        "SELECT without FROM qualified table must be rejected; got {err:?}",
    );
}

#[test]
fn insert_select_is_rejected() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    seed_single_table(&db);
    let err = db.execute(
        "INSERT INTO test.public.items SELECT * FROM test.public.items"
    ).unwrap_err();
    assert!(
        matches!(err, SqlError::Unsupported(_) | SqlError::Syntax(_)),
        "INSERT SELECT must be rejected; got {err:?}",
    );
}

#[test]
fn insert_values_with_wrong_column_count_is_rejected() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    seed_single_table(&db);
    // items has (id BIGINT, amount BIGINT). Supply one value too few.
    let err = db.execute(
        "INSERT INTO test.public.items(id, amount) VALUES(1)"
    ).unwrap_err();
    assert!(
        matches!(err, SqlError::Unsupported(_) | SqlError::Syntax(_) | SqlError::Type(_)),
        "mismatched column count must be rejected; got {err:?}",
    );
}

#[test]
fn update_from_syntax_is_rejected() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    seed_single_table(&db);
    let err = db.execute(
        "UPDATE test.public.items SET amount = 2 FROM test.public.items WHERE id = 1"
    ).unwrap_err();
    assert!(
        matches!(err, SqlError::Unsupported(_) | SqlError::Syntax(_)),
        "UPDATE ... FROM must be rejected; got {err:?}",
    );
}

// ---------- ADR 0113: JSON is now reachable from DDL ----------

#[test]
fn json_data_type_in_create_table_is_accepted_after_adr_0113() {
    // ADR 0113 reverses the ADR 0099/0112 honest boundary: JSON
    // is now a reachable DDL type. Invalid JSON literals still
    // rejected at INSERT time.
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    for sql in [
        "CREATE DATABASE test",
        "CREATE SCHEMA test.public",
        "CREATE TABLE test.public.docs (id BIGINT NOT NULL, body JSON NOT NULL, PRIMARY KEY(id))",
    ] { db.execute(sql).unwrap(); }
    // Valid JSON insert succeeds.
    db.execute("INSERT INTO test.public.docs(id, body) VALUES(1, '{\"k\":1}')").unwrap();
    // Invalid JSON rejected.
    assert!(db.execute("INSERT INTO test.public.docs(id, body) VALUES(2, 'not-json{')")
        .is_err());
}

// ---------- ADR 0112 additions: §2 literal boundary ----------

#[test]
fn integer_literal_overflow_i32_coerces_or_errors_but_never_panics() {
    // Positive case: literal that fits i32 round-trips.
    // Negative case: a literal that exceeds i32 range on an
    // INT column is rejected, not silently truncated and not
    // a panic.
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    for sql in [
        "CREATE DATABASE test",
        "CREATE SCHEMA test.public",
        "CREATE TABLE test.public.small (id INT NOT NULL, PRIMARY KEY(id))",
    ] { db.execute(sql).unwrap(); }
    // Within i32 range.
    db.execute("INSERT INTO test.public.small(id) VALUES(2147483647)").unwrap();
    // Overflow: 2^31 = 2147483648 is i32::MAX + 1.
    let err = db.execute(
        "INSERT INTO test.public.small(id) VALUES(2147483648)"
    ).unwrap_err();
    assert!(
        matches!(err, SqlError::Type(_) | SqlError::Syntax(_)),
        "i32 overflow must be rejected cleanly, not silently truncated; got {err:?}",
    );
}

// ---------- ADR 0112 additions: §4 duplicate primary key ----------

#[test]
fn duplicate_primary_key_on_insert_is_rejected() {
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    seed_single_table(&db);
    db.execute("INSERT INTO test.public.items(id, amount) VALUES(1, 10)").unwrap();
    // Second insert with same PK — must be rejected (not silently upserted).
    let err = db.execute(
        "INSERT INTO test.public.items(id, amount) VALUES(1, 20)"
    ).unwrap_err();
    // May surface as any of several error kinds depending on the engine;
    // the invariant is that it's a documented error, not a silent accept.
    assert!(
        matches!(
            err,
            SqlError::Unsupported(_) | SqlError::Syntax(_)
            | SqlError::Type(_) | SqlError::Table(_) | SqlError::Domain(_)
        ),
        "duplicate PK insert must error; got {err:?}",
    );
    // The original row is untouched.
    let r = db.execute("SELECT amount FROM test.public.items WHERE id = 1").unwrap();
    match r {
        SqlResultSet::Rows { rows, .. } => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0][0], Value::Int64(10),
                "original row must be preserved after duplicate-PK rejection");
        }
        other => panic!("expected rows; got {other:?}"),
    }
}

// ---------- ADR 0112 additions: identifier case + whitespace ----------

#[test]
fn both_keywords_and_identifiers_are_case_insensitive() {
    // Honest observation: the shipped SQL engine lower-cases
    // identifiers at parse time. Both keywords and identifiers
    // match case-insensitively. Operators who want case-
    // sensitive quoted identifiers are explicitly out of scope
    // for this subset (see §14).
    let dir = tempdir().unwrap();
    let db = sql_engine(dir.path());
    db.execute("cReAtE dAtAbAsE test").unwrap();
    db.execute("CREATE SCHEMA test.public").unwrap();
    db.execute(
        "create table test.public.Items (Id BIGINT NOT NULL, PRIMARY KEY(Id))"
    ).unwrap();
    db.execute("INSERT INTO test.public.Items(Id) VALUES(1)").unwrap();
    // Wrong-case still resolves — identifiers are case-insensitive.
    let r = db.execute("SELECT Id FROM test.public.items WHERE Id = 1").unwrap();
    match r {
        SqlResultSet::Rows { rows, .. } => assert_eq!(rows.len(), 1),
        other => panic!("expected rows; got {other:?}"),
    }
}
