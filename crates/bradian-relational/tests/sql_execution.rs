//! Native Bradian SQL profile: file-backed DDL, DML, restart and strict errors.

use bradian_relational::sql::{SqlEngine, SqlError, SqlResultSet};
use bradian_relational::typed_table::Value;
use bradian_relational::DataType;
use tempfile::tempdir;

fn command(engine: &SqlEngine, sql: &str, expected: u64) {
    assert_eq!(
        engine.execute(sql).unwrap(),
        SqlResultSet::Command { affected: expected },
        "{sql}",
    );
}

fn setup(engine: &SqlEngine) {
    command(engine, "CREATE DATABASE billing;", 0);
    command(engine, "CREATE SCHEMA billing.public;", 0);
    command(engine,
        "CREATE TABLE billing.public.invoices (id BIGINT NOT NULL, customer VARCHAR(50) NOT NULL, amount DECIMAL(12,2) NOT NULL, settled BOOLEAN NOT NULL, note TEXT NULL, PRIMARY KEY(id));",
        0);
}

#[test]
fn native_sql_create_insert_select_update_delete_and_restart() {
    let base = tempdir().unwrap();
    {
        let db = SqlEngine::open(base.path()).unwrap();
        setup(&db);
        command(&db, "INSERT INTO billing.public.invoices (id,customer,amount,settled,note) VALUES (7,'Alice',1200.75,false,NULL);", 1);
        command(&db, "INSERT INTO billing.public.invoices (id,customer,amount,settled,note) VALUES (8,'Bob',99.00,true,'first order');", 1);
        assert_eq!(db.execute("SELECT customer,amount FROM billing.public.invoices WHERE id = 7;").unwrap(),
            SqlResultSet::Rows {
                columns: vec!["customer".into(), "amount".into()],
                rows: vec![vec![Value::String("Alice".into()), Value::Decimal(120075)]],
                column_types: vec![DataType::Varchar { max_length: 50 }, DataType::Decimal { precision: 12, scale: 2 }],
            });
        command(&db, "UPDATE billing.public.invoices SET settled = true, note = 'paid' WHERE id=7;", 1);
        command(&db, "DELETE FROM billing.public.invoices WHERE id=8;", 1);
        assert_eq!(db.execute("SELECT * FROM billing.public.invoices;").unwrap(),
            SqlResultSet::Rows {
                columns: vec!["id".into(), "customer".into(), "amount".into(), "settled".into(), "note".into()],
                rows: vec![vec![
                    Value::Int64(7), Value::String("Alice".into()), Value::Decimal(120075),
                    Value::Boolean(true), Value::String("paid".into()),
                ]],
                column_types: vec![
                    DataType::Int64, DataType::Varchar { max_length: 50 },
                    DataType::Decimal { precision: 12, scale: 2 }, DataType::Boolean, DataType::Text,
                ],
            });
    }
    let reopened = SqlEngine::open(base.path()).unwrap();
    assert_eq!(reopened.execute("SELECT id, note FROM billing.public.invoices WHERE id=7").unwrap(),
        SqlResultSet::Rows {
            columns: vec!["id".into(), "note".into()],
            rows: vec![vec![Value::Int64(7), Value::String("paid".into())]],
            column_types: vec![DataType::Int64, DataType::Text],
        });
    assert_eq!(reopened.execute("SELECT id FROM billing.public.invoices WHERE id=8").unwrap(),
        SqlResultSet::Rows { columns: vec!["id".into()], rows: vec![], column_types: vec![DataType::Int64] });
    command(&reopened, "INSERT INTO billing.public.invoices (id,customer,amount,settled,note) VALUES (9,'Eve',0.00,false,NULL)", 1);
}

#[test]
fn rejected_sql_never_mutates_a_preexisting_row() {
    let base = tempdir().unwrap();
    let db = SqlEngine::open(base.path()).unwrap();
    setup(&db);
    command(&db, "INSERT INTO billing.public.invoices(id,customer,amount,settled,note) VALUES(1,'One',10.00,false,NULL)", 1);
    // ADRs 0240/0245 made bare-column `=` on non-PK
    // columns and PK `OR PK` legitimate WHERE forms,
    // so three earlier guardrails (non-PK UPDATE WHERE,
    // non-PK SELECT WHERE, `id=1 OR id=2`) have been
    // dropped from the "wrong" list. What remains are
    // statements that are STILL rejected end-to-end
    // and should never silently become acceptable
    // without a deliberate ADR behind it.
    let wrong = [
        "INSERT INTO billing.public.invoices (id,customer,amount,settled,note) VALUES (1,'Duplicate',2.00,false,NULL)",
        "INSERT INTO billing.public.invoices (id,customer,amount,settled,note) VALUES (2,'Missing',2.001,false,NULL)",
        "INSERT INTO billing.public.invoices (id,customer,amount,settled,note) VALUES (3,'Longer than fifty chars 1234567890123456789012345678901234567890',2.00,false,NULL)",
        "INSERT INTO billing.public.invoices(id,id,amount,settled,note) VALUES (2,2,3.00,false,NULL)",
        "UPDATE billing.public.invoices SET id = 2 WHERE id = 1",
        "DELETE FROM billing.public.invoices",
        "SELECT id FROM billing.public.invoices; DELETE FROM billing.public.invoices WHERE id=1;",
        "SELECT no_such_column FROM billing.public.invoices",
        "CREATE TABLE billing.public.invalid (id BIGINT NOT NULL)",
    ];
    for sql in wrong {
        assert!(db.execute(sql).is_err(), "unsafe statement accepted: {sql}");
    }
    assert_eq!(db.execute("SELECT id,customer FROM billing.public.invoices WHERE id=1").unwrap(),
        SqlResultSet::Rows {
            columns: vec!["id".into(),"customer".into()],
            rows: vec![vec![Value::Int64(1),Value::String("One".into())]],
            column_types: vec![DataType::Int64, DataType::Varchar { max_length: 50 }],
        });
}

#[test]
fn sql_literals_handle_escaped_quotes_nulls_boolean_and_negative_values() {
    let base = tempdir().unwrap();
    let db = SqlEngine::open(base.path()).unwrap();
    setup(&db);
    command(&db, "INSERT INTO billing.public.invoices(id,customer,amount,settled,note) VALUES (-2,'O''Reilly',-12.50,true,NULL);", 1);
    assert_eq!(db.execute("SELECT customer,amount FROM billing.public.invoices WHERE id=-2;").unwrap(),
        SqlResultSet::Rows {
            columns: vec!["customer".into(),"amount".into()],
            rows: vec![vec![Value::String("O'Reilly".into()),Value::Decimal(-1250)]],
            column_types: vec![DataType::Varchar { max_length: 50 }, DataType::Decimal { precision: 12, scale: 2 }],
        });
    assert!(matches!(
        db.execute("INSERT INTO billing.public.invoices(id,customer,amount,settled,note) VALUES (9,'x',5.00,NULL,NULL)"),
        Err(SqlError::Type(_)),
    ));
    assert!(matches!(db.execute("INSERT INTO billing.public.invoices(id,customer,amount,settled,note) VALUES (9,'unterminated,5.00,false,NULL)"),
        Err(SqlError::Syntax(_))));
}

#[test]
fn fully_qualified_names_are_enforced_and_unknown_objects_fail() {
    let base = tempdir().unwrap();
    let db = SqlEngine::open(base.path()).unwrap();
    assert!(matches!(db.execute("CREATE SCHEMA nonexistent.public;"), Err(SqlError::Resolution(_))));
    setup(&db);
    for sql in [
        "SELECT * FROM invoices;",
        "INSERT INTO billing.public.missing(id) VALUES(1);",
        "CREATE SCHEMA public;",
        "CREATE TABLE invoices (id BIGINT NOT NULL, PRIMARY KEY(id));",
        "DROP TABLE billing.public.invoices;",
        "BEGIN;",
        // ADR 0212 made ORDER BY supported on the base engine,
        // so the earlier canary moved to a shape that is still
        // genuinely rejected: unqualified table name.
        "SELECT id FROM invoices ORDER BY id",
    ] {
        assert!(db.execute(sql).is_err(), "unsupported query accepted: {sql}");
    }
}

#[test]
fn composite_primary_key_predicate_uses_declared_key_order() {
    let base = tempdir().unwrap();
    let db = SqlEngine::open(base.path()).unwrap();
    command(&db,"CREATE DATABASE operational",0);
    command(&db,"CREATE SCHEMA operational.public",0);
    command(&db,"CREATE TABLE operational.public.keys (tenant VARCHAR(20) NOT NULL, code VARCHAR(20) NOT NULL, payload TEXT NOT NULL, PRIMARY KEY(tenant,code))",0);
    command(&db,"INSERT INTO operational.public.keys(tenant,code,payload) VALUES ('a','bc','first')",1);
    command(&db,"INSERT INTO operational.public.keys(tenant,code,payload) VALUES ('ab','c','second')",1);
    assert_eq!(db.execute("SELECT payload FROM operational.public.keys WHERE code='bc' AND tenant='a'").unwrap(),
        SqlResultSet::Rows {columns:vec!["payload".into()],rows:vec![vec![Value::String("first".into())]], column_types: vec![DataType::Text]});
    command(&db,"UPDATE operational.public.keys SET payload='updated' WHERE code='c' AND tenant='ab'",1);
    assert_eq!(db.execute("SELECT payload FROM operational.public.keys WHERE tenant='ab' AND code='c'").unwrap(),
        SqlResultSet::Rows {columns:vec!["payload".into()],rows:vec![vec![Value::String("updated".into())]], column_types: vec![DataType::Text]});
    command(&db,"DELETE FROM operational.public.keys WHERE code='bc' AND tenant='a'",1);
    assert_eq!(db.execute("SELECT * FROM operational.public.keys").unwrap(),
        SqlResultSet::Rows {columns:vec!["tenant".into(),"code".into(),"payload".into()],rows:vec![vec![Value::String("ab".into()),Value::String("c".into()),Value::String("updated".into())]], column_types: vec![DataType::Varchar { max_length: 20 }, DataType::Varchar { max_length: 20 }, DataType::Text]});
}

#[test]
fn sql_insert_column_order_can_differ_from_schema_order() {
    let base = tempdir().unwrap();
    let db = SqlEngine::open(base.path()).unwrap();
    setup(&db);
    command(&db,"INSERT INTO billing.public.invoices(note,settled,amount,customer,id) VALUES (NULL,false,2.35,'Reverse',42)",1);
    assert_eq!(db.execute("SELECT id,customer,amount FROM billing.public.invoices WHERE id=42").unwrap(),
        SqlResultSet::Rows {columns:vec!["id".into(),"customer".into(),"amount".into()],rows:vec![vec![Value::Int64(42),Value::String("Reverse".into()),Value::Decimal(235)]], column_types: vec![DataType::Int64, DataType::Varchar { max_length: 50 }, DataType::Decimal { precision: 12, scale: 2 }]});
}


#[test]
fn typed_sql_table_transaction_commits_multiple_rows_as_one_wal_record() {
    let root = tempdir().unwrap();
    {
        let engine = SqlEngine::open(root.path()).unwrap();
        setup(&engine);
        let (count, lsn) = engine.transact_table("billing.public.invoices", |tx| {
            let before = tx.start_lsn();
            tx.insert(&[
                Value::Int64(11), Value::String("Alice".into()),
                Value::Decimal(10000), Value::Boolean(false), Value::Null,
            ])?;
            tx.insert(&[
                Value::Int64(12), Value::String("Bob".into()),
                Value::Decimal(20000), Value::Boolean(false), Value::Null,
            ])?;
            assert_eq!(tx.scan().len(), 2);
            Ok((before, tx.scan().len()))
        }).unwrap();
        assert_eq!(count.1, 2);
        assert_eq!(lsn, count.0 + 1);
        assert_eq!(engine.execute(
            "SELECT id,customer FROM billing.public.invoices"
        ).unwrap(), SqlResultSet::Rows {
            columns: vec!["id".into(), "customer".into()],
            rows: vec![
                vec![Value::Int64(11), Value::String("Alice".into())],
                vec![Value::Int64(12), Value::String("Bob".into())],
            ],
            column_types: vec![DataType::Int64, DataType::Varchar { max_length: 50 }],
        });
    }
    let reopened = SqlEngine::open(root.path()).unwrap();
    assert_eq!(reopened.execute(
        "SELECT customer FROM billing.public.invoices WHERE id=12"
    ).unwrap(), SqlResultSet::Rows {
        columns: vec!["customer".into()],
        rows: vec![vec![Value::String("Bob".into())]],
        column_types: vec![DataType::Varchar { max_length: 50 }],
    });
}

#[test]
fn typed_sql_transaction_closure_error_aborts_all_changes() {
    let root = tempdir().unwrap();
    let engine = SqlEngine::open(root.path()).unwrap();
    setup(&engine);
    let result: Result<((), u64), SqlError> =
        engine.transact_table("billing.public.invoices", |tx| {
            tx.insert(&[
                Value::Int64(30), Value::String("first".into()),
                Value::Decimal(100), Value::Boolean(false), Value::Null,
            ])?;
            Err(SqlError::Unsupported("cancel requested".into()))
        });
    assert!(matches!(result, Err(SqlError::Unsupported(_))));
    assert_eq!(engine.execute(
        "SELECT id FROM billing.public.invoices WHERE id=30"
    ).unwrap(), SqlResultSet::Rows { columns: vec!["id".into()], rows: vec![], column_types: vec![DataType::Int64] });
}

#[test]
fn transaction_api_refuses_unqualified_and_unknown_tables() {
    let root = tempdir().unwrap();
    let engine = SqlEngine::open(root.path()).unwrap();
    setup(&engine);
    let callback = |_tx: &mut bradian_relational::typed_table::TableTransaction<'_>| {
        Ok::<_, SqlError>(())
    };
    assert!(engine.transact_table("invoices", callback).is_err());
    assert!(engine.transact_table("billing.public.absent", |_| Ok(())).is_err());
}


#[test]
fn scoped_begin_commit_stages_sql_until_one_durable_wal_commit() {
    let base = tempdir().unwrap();
    {
        let engine = SqlEngine::open(base.path()).unwrap();
        setup(&engine);
        engine.with_sql_session("billing.public.invoices", |session| {
            assert!(!session.in_transaction());
            assert_eq!(session.execute("BEGIN TRANSACTION;")?,
                SqlResultSet::Command { affected: 0 });
            session.execute("INSERT INTO billing.public.invoices(id,customer,amount,settled,note) VALUES(11,'Alice',10.00,false,NULL)")?;
            session.execute("INSERT INTO billing.public.invoices(id,customer,amount,settled,note) VALUES(12,'Bob',20.00,false,NULL)")?;
            assert_eq!(
                session.execute("SELECT id,customer FROM billing.public.invoices")?,
                SqlResultSet::Rows {
                    columns: vec!["id".into(), "customer".into()],
                    rows: vec![
                        vec![Value::Int64(11), Value::String("Alice".into())],
                        vec![Value::Int64(12), Value::String("Bob".into())],
                    ],
                    column_types: vec![DataType::Int64, DataType::Varchar { max_length: 50 }],
                },
            );
            session.execute("UPDATE billing.public.invoices SET amount=12.50 WHERE id=11")?;
            session.execute("DELETE FROM billing.public.invoices WHERE id=12")?;
            assert_eq!(session.execute("COMMIT")?,
                SqlResultSet::Command { affected: 0 });
            assert!(session.last_commit_lsn().is_some());
            assert!(!session.in_transaction());
            Ok(())
        }).unwrap();
        assert_eq!(engine.execute("SELECT id,amount FROM billing.public.invoices").unwrap(),
            SqlResultSet::Rows {
                columns: vec!["id".into(), "amount".into()],
                rows: vec![vec![Value::Int64(11), Value::Decimal(1250)]],
                column_types: vec![DataType::Int64, DataType::Decimal { precision: 12, scale: 2 }],
            });
    }
    let reopened = SqlEngine::open(base.path()).unwrap();
    assert_eq!(reopened.execute("SELECT customer FROM billing.public.invoices WHERE id=11").unwrap(),
        SqlResultSet::Rows {
            columns: vec!["customer".into()],
            rows: vec![vec![Value::String("Alice".into())]],
            column_types: vec![DataType::Varchar { max_length: 50 }],
        });
}

#[test]
fn scoped_sql_rollback_and_implicit_abort_do_not_publish_rows() {
    let base = tempdir().unwrap();
    let engine = SqlEngine::open(base.path()).unwrap();
    setup(&engine);
    engine.with_sql_session("billing.public.invoices", |session| {
        session.execute("BEGIN")?;
        session.execute("INSERT INTO billing.public.invoices(id,customer,amount,settled,note) VALUES(1,'Rollback',1.00,false,NULL)")?;
        session.execute("ROLLBACK")?;
        session.execute("BEGIN")?;
        session.execute("INSERT INTO billing.public.invoices(id,customer,amount,settled,note) VALUES(2,'Uncommitted',2.00,false,NULL)")?;
        Ok(()) // drop open session, implicit rollback
    }).unwrap();
    assert_eq!(engine.execute("SELECT * FROM billing.public.invoices").unwrap(),
        SqlResultSet::Rows { columns: vec!["id".into(),"customer".into(),"amount".into(),"settled".into(),"note".into()], rows: vec![], column_types: vec![DataType::Int64, DataType::Varchar { max_length: 50 }, DataType::Decimal { precision: 12, scale: 2 }, DataType::Boolean, DataType::Text] });
}

#[test]
fn scoped_sql_statement_error_aborts_all_prior_staged_changes() {
    let base = tempdir().unwrap();
    let engine = SqlEngine::open(base.path()).unwrap();
    setup(&engine);
    engine.with_sql_session("billing.public.invoices", |session| {
        session.execute("BEGIN")?;
        session.execute("INSERT INTO billing.public.invoices(id,customer,amount,settled,note) VALUES(1,'Valid',1.00,false,NULL)")?;
        assert!(session.execute("INSERT INTO billing.public.invoices(id,customer,amount,settled,note) VALUES(2,'Invalid',1.000,false,NULL)").is_err());
        assert!(!session.in_transaction());
        assert!(session.execute("COMMIT").is_err());
        session.execute("BEGIN")?;
        session.execute("INSERT INTO billing.public.invoices(id,customer,amount,settled,note) VALUES(3,'AfterAbort',3.00,true,NULL)")?;
        session.execute("COMMIT")?;
        Ok(())
    }).unwrap();
    assert_eq!(engine.execute("SELECT id FROM billing.public.invoices").unwrap(),
        SqlResultSet::Rows { columns: vec!["id".into()], rows: vec![vec![Value::Int64(3)]], column_types: vec![DataType::Int64] });
}

#[test]
fn scoped_sql_session_rejects_nested_begin_cross_table_and_dml_without_begin() {
    let base = tempdir().unwrap();
    let engine = SqlEngine::open(base.path()).unwrap();
    setup(&engine);
    engine.with_sql_session("billing.public.invoices", |session| {
        assert!(session.execute("SELECT * FROM billing.public.invoices").is_err());
        session.execute("BEGIN")?;
        assert!(session.execute("BEGIN").is_err());
        assert!(!session.in_transaction());
        session.execute("BEGIN")?;
        assert!(session.execute("INSERT INTO billing.public.other(id) VALUES(1)").is_err());
        assert!(!session.in_transaction());
        Ok(())
    }).unwrap();
}

#[test]
fn session_commit_without_begin_and_unsupported_ddl_are_rejected() {
    let base = tempdir().unwrap();
    let engine = SqlEngine::open(base.path()).unwrap();
    setup(&engine);
    engine.with_sql_session("billing.public.invoices", |session| {
        assert!(session.execute("COMMIT").is_err());
        session.execute("BEGIN")?;
        assert!(session.execute("CREATE TABLE billing.public.other(id BIGINT NOT NULL,PRIMARY KEY(id))").is_err());
        assert!(!session.in_transaction());
        Ok(())
    }).unwrap();
}

// ---------- ADR 0071 — SqlEngine BACE open (G14 per-table) ----------

use std::sync::Arc;
use bradian_relational::bace::codec::raw::RAW_ID;
use bradian_relational::bace::codec::zstd::ZSTD_ID;
use bradian_relational::bace::policy::{
    CompressionProfile, InMemoryPolicyService, PlatformBaseline,
};
use bradian_relational::bace::registry::BuiltInRegistry;
use bradian_relational::row_store::BaceWiring;

fn wiring_zstd_balanced() -> BaceWiring {
    let baseline = PlatformBaseline {
        profile: CompressionProfile::Balanced,
        allowed_codecs: vec![ZSTD_ID, RAW_ID],
        ..PlatformBaseline::shipped()
    };
    BaceWiring {
        policy_service: Arc::new(InMemoryPolicyService::new(baseline, BuiltInRegistry::new())),
        registry: Arc::new(BuiltInRegistry::new()),
        authentication: None,
        strict_authenticated: false,
        previous_authentication: None,
    }
}

#[test]
fn sql_engine_open_with_bace_round_trips_ddl_and_dml() {
    // ADR 0071 §3.5 item 3 — full catalog DDL + per-table DML cycle
    // under a BACE-opened SqlEngine. Each table_store() call must
    // thread the wiring through to TableStore::open_with_bace.
    let dir = tempdir().unwrap();
    let engine = SqlEngine::open_with_bace(dir.path(), wiring_zstd_balanced()).unwrap();
    setup(&engine);
    command(&engine,
        "INSERT INTO billing.public.invoices(id,customer,amount,settled,note) VALUES(1,'ACME',10.50,false,NULL)",
        1);
    match engine.execute("SELECT amount FROM billing.public.invoices WHERE id=1").unwrap() {
        SqlResultSet::Rows { rows, .. } => {
            assert_eq!(rows.len(), 1);
        }
        other => panic!("expected rows, got {other:?}"),
    }
}

#[test]
fn sql_engine_open_with_bace_tolerates_legacy_v1_only_tables() {
    // ADR 0071 §3.5 item 7 — a per-table directory written through
    // the legacy SqlEngine::open path can be read by an engine
    // opened with BACE wiring (ADR 0065 §3.5 mixed-generation rule
    // applied through TableStore::open_with_bace).
    let dir = tempdir().unwrap();
    {
        let legacy = SqlEngine::open(dir.path()).unwrap();
        setup(&legacy);
        command(&legacy,
            "INSERT INTO billing.public.invoices(id,customer,amount,settled,note) VALUES(42,'LEGACY',99.00,true,NULL)",
            1);
    }
    // Reopen under BACE wiring; existing v1 rows are visible.
    let engine = SqlEngine::open_with_bace(dir.path(), wiring_zstd_balanced()).unwrap();
    match engine.execute("SELECT customer FROM billing.public.invoices WHERE id=42").unwrap() {
        SqlResultSet::Rows { rows, .. } => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0], vec![Value::String("LEGACY".into())]);
        }
        other => panic!("expected rows, got {other:?}"),
    }
}
