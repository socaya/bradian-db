//! G21 opt-in SQL over the original shared-WAL row format.
//! Tests exercise real G11 metadata, G15 registrations and G20 MVCC visibility.

use std::sync::{Arc, Barrier};
use std::thread;

use bradian_relational::domain_sql::DomainSqlEngine;
use bradian_relational::mvcc_sql::MvccSqlEngine;
use bradian_relational::sql::{SqlEngine, SqlError, SqlResultSet};
use bradian_relational::transaction_domain::DomainError;
use bradian_relational::typed_table::Value;
use bradian_relational::DataType;
use tempfile::tempdir;

fn setup(root: &std::path::Path) {
    {
        let ddl = SqlEngine::open(root).unwrap();
        for sql in [
            "CREATE DATABASE banking",
            "CREATE SCHEMA banking.public",
            "CREATE TABLE banking.public.accounts (id BIGINT NOT NULL, balance BIGINT NOT NULL, PRIMARY KEY(id))",
            "CREATE TABLE banking.public.movements (id BIGINT NOT NULL, account_id BIGINT NOT NULL, amount BIGINT NOT NULL, PRIMARY KEY(id))",
        ] {
            ddl.execute(sql).unwrap();
        }
    }
    {
        let domain = DomainSqlEngine::open(root).unwrap();
        domain.register_catalog_table("banking.public.accounts").unwrap();
        domain.register_catalog_table("banking.public.movements").unwrap();
    }
}

fn insert_seed(engine: &MvccSqlEngine) {
    engine.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute("INSERT INTO banking.public.accounts(id,balance) VALUES(1,1000)")?;
        s.execute("INSERT INTO banking.public.accounts(id,balance) VALUES(2,500)")?;
        s.execute("COMMIT")?;
        Ok(())
    }).unwrap();
}

#[test]
fn mvcc_sql_accepts_g15_format_and_commits_across_two_tables() {
    let base = tempdir().unwrap();
    setup(base.path());
    let committed;
    {
        let engine = MvccSqlEngine::open(base.path()).unwrap();
        assert_eq!(engine.registered_table_ids().len(), 2);
        engine.with_session(|s| {
            s.execute("BEGIN TRANSACTION")?;
            assert!(s.snapshot_lsn().is_some());
            s.execute("INSERT INTO banking.public.accounts(id,balance) VALUES(10,900)")?;
            s.execute("INSERT INTO banking.public.movements(id,account_id,amount) VALUES(5,10,-100)")?;
            assert_eq!(s.execute("SELECT balance FROM banking.public.accounts WHERE id=10")?,
                SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(900)]], column_types: vec![DataType::Int64] });
            s.execute("COMMIT")?;
            assert!(s.last_commit_lsn().is_some());
            Ok(())
        }).unwrap();
        committed = engine.last_lsn();
        engine.checkpoint().unwrap();
    }
    {
        // The previous G16 reader can reopen the exact same physical format.
        let legacy_sql = DomainSqlEngine::open(base.path()).unwrap();
        assert_eq!(legacy_sql.last_lsn(), committed);
        legacy_sql.with_session(|s| {
            s.execute("BEGIN")?;
            assert_eq!(s.execute("SELECT amount FROM banking.public.movements WHERE id=5")?,
                SqlResultSet::Rows { columns: vec!["amount".into()], rows: vec![vec![Value::Int64(-100)]], column_types: vec![DataType::Int64] });
            Ok(())
        }).unwrap();
    }
    let reopened = MvccSqlEngine::open(base.path()).unwrap();
    assert_eq!(reopened.last_lsn(), committed);
    assert_eq!(reopened.mvcc_stats().versions_retained, 4); // two pins and two data rows
}

#[test]
fn independent_sql_sessions_keep_original_snapshot_visible() {
    let base = tempdir().unwrap();
    setup(base.path());
    let engine = MvccSqlEngine::open(base.path()).unwrap();
    insert_seed(&engine);
    engine.with_session(|reader| {
        reader.execute("BEGIN")?;
        let original = reader.snapshot_lsn().unwrap();
        engine.with_session(|writer| {
            writer.execute("BEGIN")?;
            writer.execute("UPDATE banking.public.accounts SET balance=800 WHERE id=1")?;
            writer.execute("COMMIT")?;
            Ok(())
        })?;
        assert_eq!(reader.snapshot_lsn(), Some(original));
        assert_eq!(reader.execute("SELECT balance FROM banking.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(1000)]], column_types: vec![DataType::Int64] });
        reader.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
    engine.with_session(|s| {
        s.execute("BEGIN")?;
        assert_eq!(s.execute("SELECT balance FROM banking.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(800)]], column_types: vec![DataType::Int64] });
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn concurrent_disjoint_sql_updates_succeed_from_same_snapshot() {
    let base = tempdir().unwrap();
    setup(base.path());
    let engine = Arc::new(MvccSqlEngine::open(base.path()).unwrap());
    insert_seed(&engine);
    let barrier = Arc::new(Barrier::new(2));
    let jobs = (0..2).map(|idx| {
        let engine = Arc::clone(&engine);
        let barrier = Arc::clone(&barrier);
        thread::spawn(move || {
            engine.with_session(|s| {
                s.execute("BEGIN")?;
                if idx == 0 {
                    s.execute("UPDATE banking.public.accounts SET balance=950 WHERE id=1")?;
                } else {
                    s.execute("UPDATE banking.public.accounts SET balance=450 WHERE id=2")?;
                }
                barrier.wait();
                s.execute("COMMIT")?;
                Ok(())
            })
        })
    }).collect::<Vec<_>>();
    for job in jobs {
        job.join().unwrap().unwrap();
    }
    engine.with_session(|s| {
        s.execute("BEGIN")?;
        assert_eq!(s.execute("SELECT balance FROM banking.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(950)]], column_types: vec![DataType::Int64] });
        assert_eq!(s.execute("SELECT balance FROM banking.public.accounts WHERE id=2")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(450)]], column_types: vec![DataType::Int64] });
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn same_key_sql_writers_conflict_without_lost_update() {
    let base = tempdir().unwrap();
    setup(base.path());
    let engine = MvccSqlEngine::open(base.path()).unwrap();
    insert_seed(&engine);
    engine.with_session(|stale| {
        stale.execute("BEGIN")?;
        stale.execute("UPDATE banking.public.accounts SET balance=700 WHERE id=1")?;
        engine.with_session(|fresh| {
            fresh.execute("BEGIN")?;
            fresh.execute("UPDATE banking.public.accounts SET balance=850 WHERE id=1")?;
            fresh.execute("COMMIT")?;
            Ok(())
        })?;
        assert!(matches!(stale.execute("COMMIT"), Err(SqlError::Domain(DomainError::Conflict))));
        assert!(!stale.in_transaction());
        Ok(())
    }).unwrap();
    engine.with_session(|s| {
        s.execute("BEGIN")?;
        assert_eq!(s.execute("SELECT balance FROM banking.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(850)]], column_types: vec![DataType::Int64] });
        Ok(())
    }).unwrap();
}

#[test]
fn full_sql_scan_then_write_rejects_intervening_phantom() {
    let base = tempdir().unwrap();
    setup(base.path());
    let engine = MvccSqlEngine::open(base.path()).unwrap();
    insert_seed(&engine);
    engine.with_session(|old| {
        old.execute("BEGIN")?;
        assert!(matches!(
            old.execute("SELECT id FROM banking.public.accounts")?,
            SqlResultSet::Rows { rows, .. } if rows.len() == 2
        ));
        old.execute("UPDATE banking.public.accounts SET balance=900 WHERE id=1")?;
        engine.with_session(|newer| {
            newer.execute("BEGIN")?;
            newer.execute("INSERT INTO banking.public.movements(id,account_id,amount) VALUES(2,1,-100)")?;
            newer.execute("COMMIT")?;
            Ok(())
        })?;
        assert!(matches!(old.execute("COMMIT"), Err(SqlError::Domain(DomainError::Conflict))));
        Ok(())
    }).unwrap();
}

#[test]
fn rollback_and_failed_statement_abort_both_tables_without_partial_commit() {
    let base = tempdir().unwrap();
    setup(base.path());
    let engine = MvccSqlEngine::open(base.path()).unwrap();
    let before = engine.last_lsn();
    engine.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute("INSERT INTO banking.public.accounts(id,balance) VALUES(9,90)")?;
        s.execute("INSERT INTO banking.public.movements(id,account_id,amount) VALUES(9,9,-10)")?;
        s.execute("ROLLBACK")?;
        s.execute("BEGIN")?;
        s.execute("INSERT INTO banking.public.accounts(id,balance) VALUES(9,90)")?;
        assert!(s.execute("INSERT INTO banking.public.movements(id,account_id,amount) VALUES(9,9,NULL)").is_err());
        assert!(!s.in_transaction());
        assert!(s.execute("COMMIT").is_err());
        Ok(())
    }).unwrap();
    assert_eq!(engine.last_lsn(), before);
    engine.with_session(|s| {
        s.execute("BEGIN")?;
        assert!(matches!(s.execute("SELECT * FROM banking.public.accounts")?,
            SqlResultSet::Rows { rows, .. } if rows.is_empty()));
        Ok(())
    }).unwrap();
}

#[test]
fn physical_legacy_rows_and_unregistered_tables_are_refused() {
    let base = tempdir().unwrap();
    setup(base.path());
    {
        let engine = MvccSqlEngine::open(base.path()).unwrap();
        engine.with_session(|s| {
            s.execute("BEGIN")?;
            assert!(s.execute("SELECT * FROM banking.public.unknown").is_err());
            assert!(!s.in_transaction());
            Ok(())
        }).unwrap();
    }
    std::fs::create_dir_all(base.path().join("tables").join("1")).unwrap();
    assert!(matches!(MvccSqlEngine::open(base.path()), Err(SqlError::Unsupported(_))));
}

#[test]
fn mvcc_sql_rejects_unprovisioned_new_root() {
    let base = tempdir().unwrap();
    assert!(matches!(MvccSqlEngine::open(base.path()), Err(SqlError::Unsupported(_))));
}

#[test]
fn historical_versions_not_claimed_after_reopen_and_pins_released() {
    let base = tempdir().unwrap();
    setup(base.path());
    {
        let engine = MvccSqlEngine::open(base.path()).unwrap();
        insert_seed(&engine);
        engine.with_session(|reader| {
            reader.execute("BEGIN")?;
            engine.with_session(|writer| {
                writer.execute("BEGIN")?;
                writer.execute("UPDATE banking.public.accounts SET balance=777 WHERE id=1")?;
                writer.execute("COMMIT")?;
                Ok(())
            })?;
            assert!(engine.mvcc_stats().versions_retained > 4);
            reader.execute("ROLLBACK")?;
            Ok(())
        }).unwrap();
        assert_eq!(engine.mvcc_stats().active_snapshots, 0);
        assert_eq!(engine.mvcc_stats().versions_retained, 4);
    }
    let recovered = MvccSqlEngine::open(base.path()).unwrap();
    assert_eq!(recovered.mvcc_stats().versions_retained, 4);
    recovered.with_session(|s| {
        s.execute("BEGIN")?;
        assert_eq!(s.execute("SELECT balance FROM banking.public.accounts WHERE id=1")?,
            SqlResultSet::Rows { columns: vec!["balance".into()], rows: vec![vec![Value::Int64(777)]], column_types: vec![DataType::Int64] });
        Ok(())
    }).unwrap();
}


#[test]
fn mvcc_sql_reconciles_g18_lifecycle_before_taking_storage_locks() {
    use bradian_relational::lifecycle::CatalogLifecycle;
    use bradian_relational::persistent_catalog::PersistentCatalog;
    use bradian_relational::row_store::RowStore;

    let base = tempdir().unwrap();
    setup(base.path());
    // Introduce a lifecycle owner once, then simulate a crash after the
    // PENDING intent is logged but before the domain pin is activated.
    {
        let owner = CatalogLifecycle::open(base.path()).unwrap();
        assert_eq!(owner.reconcile().unwrap().len(), 2);
    }
    let id = {
        let catalog = PersistentCatalog::open(base.path().join("catalog")).unwrap();
        catalog.snapshot().tables().find(|t| t.name == "accounts").unwrap().id
    };
    {
        let journal = RowStore::open(base.path().join("lifecycle")).unwrap();
        let key = format!("table/{:016x}", id.0);
        let mut entry: serde_json::Value =
            serde_json::from_slice(&journal.get(key.as_bytes()).unwrap()).unwrap();
        entry["state"] = serde_json::Value::String("Pending".into());
        journal.put(key.as_bytes(), &serde_json::to_vec(&entry).unwrap()).unwrap();
    }
    // G21 invokes G18 recovery before it opens its own catalogue/domain.
    let engine = MvccSqlEngine::open(base.path()).unwrap();
    assert_eq!(engine.registered_table_ids().len(), 2);
    drop(engine);
    let owner = CatalogLifecycle::open(base.path()).unwrap();
    assert_eq!(owner.reconcile().unwrap().len(), 2);
}

#[test]
fn existing_mvcc_sql_owner_excludes_competing_g16_and_g18_owners() {
    use bradian_relational::lifecycle::CatalogLifecycle;

    let base = tempdir().unwrap();
    setup(base.path());
    let owner = MvccSqlEngine::open(base.path()).unwrap();
    assert!(DomainSqlEngine::open(base.path()).is_err());
    assert!(CatalogLifecycle::open(base.path()).is_err());
    drop(owner);
    assert!(DomainSqlEngine::open(base.path()).is_ok());
}

#[test]
fn multiple_read_only_sessions_pin_their_own_snapshots() {
    let base = tempdir().unwrap();
    setup(base.path());
    let engine = MvccSqlEngine::open(base.path()).unwrap();
    insert_seed(&engine);
    engine.with_session(|first| {
        first.execute("BEGIN")?;
        engine.with_session(|second| {
            second.execute("BEGIN")?;
            assert_eq!(first.snapshot_lsn(), second.snapshot_lsn());
            assert_eq!(engine.mvcc_stats().active_snapshots, 2);
            second.execute("ROLLBACK")?;
            Ok(())
        })?;
        assert_eq!(engine.mvcc_stats().active_snapshots, 1);
        first.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
    assert_eq!(engine.mvcc_stats().active_snapshots, 0);
}

// ---------- ADR 0072 — MvccSqlEngine BACE open ----------

use bradian_relational::bace::codec::raw::RAW_ID;
use bradian_relational::bace::codec::zstd::ZSTD_ID;
use bradian_relational::bace::policy::{
    CompressionProfile, InMemoryPolicyService, PlatformBaseline,
};
use bradian_relational::bace::registry::BuiltInRegistry;
use bradian_relational::mvcc::MvccStore;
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
fn mvcc_store_open_with_bace_round_trips_a_put_get_commit() {
    // ADR 0072 §3.5 item 1 — the thin RowStore wrapper preserves
    // in-memory version seeding across a BACE open.
    let dir = tempdir().unwrap();
    let store = MvccStore::open_with_bace(dir.path(), wiring_zstd_balanced()).unwrap();
    let mut tx = store.begin();
    tx.insert(b"key", b"value").unwrap();
    tx.commit().unwrap();
    let rtx = store.begin();
    assert_eq!(rtx.get(b"key"), Some(b"value".to_vec()));
}

#[test]
fn mvcc_sql_engine_open_with_bace_round_trips_full_mvcc_session() {
    // ADR 0072 §3.5 items 2 and 3 — end-to-end MVCC SQL session
    // through a _with_bace open; TypedMvccStore is exercised
    // transitively since the engine opens it.
    let base = tempdir().unwrap();
    setup(base.path());
    let engine = MvccSqlEngine::open_with_bace(base.path(), wiring_zstd_balanced()).unwrap();
    assert_eq!(engine.registered_table_ids().len(), 2);
    engine.with_session(|s| {
        s.execute("BEGIN")?;
        s.execute("INSERT INTO banking.public.accounts(id,balance) VALUES(7,777)")?;
        s.execute("COMMIT")?;
        Ok(())
    }).unwrap();
    engine.with_session(|s| {
        s.execute("BEGIN")?;
        let rows = s.execute("SELECT balance FROM banking.public.accounts WHERE id=7")?;
        match rows {
            SqlResultSet::Rows { rows, .. } => {
                assert_eq!(rows, vec![vec![Value::Int64(777)]]);
            }
            other => panic!("expected rows, got {other:?}"),
        }
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn mvcc_sql_engine_open_with_bace_tolerates_legacy_v1_only_directory() {
    // ADR 0072 §3.5 item 4 — opening with BACE wiring on a v1-only
    // provisioned root succeeds (ADR 0065 §3.5 mixed-generation
    // tolerance applied through the component chain).
    let base = tempdir().unwrap();
    setup(base.path());
    {
        let legacy = MvccSqlEngine::open(base.path()).unwrap();
        legacy.with_session(|s| {
            s.execute("BEGIN")?;
            s.execute("INSERT INTO banking.public.accounts(id,balance) VALUES(9,99)")?;
            s.execute("COMMIT")?;
            Ok(())
        }).unwrap();
    }
    let engine = MvccSqlEngine::open_with_bace(base.path(), wiring_zstd_balanced()).unwrap();
    engine.with_session(|s| {
        s.execute("BEGIN")?;
        let rows = s.execute("SELECT balance FROM banking.public.accounts WHERE id=9")?;
        match rows {
            SqlResultSet::Rows { rows, .. } => {
                assert_eq!(rows, vec![vec![Value::Int64(99)]]);
            }
            other => panic!("expected rows, got {other:?}"),
        }
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}
