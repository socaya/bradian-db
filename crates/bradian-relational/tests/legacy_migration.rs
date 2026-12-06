//! G17 offline cutover: legacy G12 row stores -> one shared-WAL domain.

use std::fs;

use bradian_relational::domain_sql::DomainSqlEngine;
use bradian_relational::legacy_migration::{
    migrate_legacy_sql, migrate_legacy_sql_with_policies, MigrationError,
};
use bradian_relational::row_store::StoreError;
use bradian_relational::runtime_limits::{DirectoryLimits, ResourceError};
use bradian_relational::sql::{SqlEngine, SqlResultSet};
use bradian_relational::typed_table::Value;
use bradian_relational::DataType;
use tempfile::tempdir;

fn create_legacy(root: &std::path::Path) {
    let db = SqlEngine::open(root).unwrap();
    for sql in [
        "CREATE DATABASE banking",
        "CREATE SCHEMA banking.public",
        "CREATE TABLE banking.public.accounts (id BIGINT NOT NULL, balance BIGINT NOT NULL, PRIMARY KEY(id))",
        "CREATE TABLE banking.public.movements (id BIGINT NOT NULL, account_id BIGINT NOT NULL, amount BIGINT NOT NULL, PRIMARY KEY(id))",
        "CREATE TABLE banking.public.empty (id BIGINT NOT NULL, note TEXT NULL, PRIMARY KEY(id))",
    ] {
        assert_eq!(db.execute(sql).unwrap(), SqlResultSet::Command { affected: 0 });
    }
    for sql in [
        "INSERT INTO banking.public.accounts (id,balance) VALUES (1,1000)",
        "INSERT INTO banking.public.accounts (id,balance) VALUES (2,500)",
        "INSERT INTO banking.public.movements (id,account_id,amount) VALUES (5,1,-100)",
    ] { db.execute(sql).unwrap(); }
    // Database and all legacy row-store file locks are released on drop.
}

fn select_domain(root: &std::path::Path) -> Vec<Vec<Value>> {
    let db = DomainSqlEngine::open(root).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        let rows = match s.execute("SELECT id,balance FROM banking.public.accounts")? {
            SqlResultSet::Rows { rows, .. } => rows,
            _ => panic!("expected rows"),
        };
        s.execute("ROLLBACK")?;
        Ok(rows)
    }).unwrap()
}

#[test]
fn migrates_multiple_legacy_tables_and_preserves_original_data() {
    let base = tempdir().unwrap();
    let src = base.path().join("legacy");
    let dst = base.path().join("shared");
    create_legacy(&src);
    let report = migrate_legacy_sql(&src, &dst).unwrap();
    assert_eq!(report.tables.len(), 3);
    assert_eq!(report.total_rows, 3);
    assert!(report.catalog_lsn >= 6);
    assert!(report.shared_domain_lsn >= 3);
    assert_eq!(select_domain(&dst), vec![
        vec![Value::Int64(1),Value::Int64(1000)],
        vec![Value::Int64(2),Value::Int64(500)],
    ]);
    {
        let engine = DomainSqlEngine::open(&dst).unwrap();
        engine.with_session(|s| {
            s.execute("BEGIN")?;
            assert_eq!(s.execute("SELECT id,amount FROM banking.public.movements")?,
                SqlResultSet::Rows {
                    columns: vec!["id".into(), "amount".into()],
                    rows: vec![vec![Value::Int64(5), Value::Int64(-100)]],
                    column_types: vec![DataType::Int64, DataType::Int64],
                });
            assert_eq!(s.execute("SELECT id,note FROM banking.public.empty")?,
                SqlResultSet::Rows {
                    columns: vec!["id".into(),"note".into()],
                    rows: vec![],
                    column_types: vec![DataType::Int64, DataType::Text],
                });
            s.execute("ROLLBACK")?;
            Ok(())
        }).unwrap();
    }
    let legacy = SqlEngine::open(&src).unwrap();
    assert_eq!(legacy.execute("SELECT id,balance FROM banking.public.accounts").unwrap(),
        SqlResultSet::Rows {
            columns: vec!["id".into(),"balance".into()],
            rows: vec![
                vec![Value::Int64(1),Value::Int64(1000)],
                vec![Value::Int64(2),Value::Int64(500)],
            ],
            column_types: vec![DataType::Int64, DataType::Int64],
        });
}

#[test]
fn migrated_shared_domain_supports_new_atomic_cross_table_sql() {
    let base = tempdir().unwrap();
    let source = base.path().join("legacy");
    let dest = base.path().join("dest");
    create_legacy(&source);
    migrate_legacy_sql(&source, &dest).unwrap();
    {
        let sql = DomainSqlEngine::open(&dest).unwrap();
        sql.with_session(|s| {
            s.execute("BEGIN")?;
            s.execute("UPDATE banking.public.accounts SET balance=900 WHERE id=1")?;
            s.execute("INSERT INTO banking.public.movements(id,account_id,amount) VALUES(6,1,-100)")?;
            s.execute("COMMIT")?;
            Ok(())
        }).unwrap();
    }
    let reopened = DomainSqlEngine::open(&dest).unwrap();
    reopened.with_session(|s| {
        s.execute("BEGIN")?;
        assert_eq!(s.execute("SELECT balance FROM banking.public.accounts WHERE id=1")?,
            SqlResultSet::Rows {
                columns:vec!["balance".into()],
                rows:vec![vec![Value::Int64(900)]],
                column_types: vec![DataType::Int64],
            });
        assert_eq!(s.execute("SELECT amount FROM banking.public.movements WHERE id=6")?,
            SqlResultSet::Rows {
                columns:vec!["amount".into()],
                rows:vec![vec![Value::Int64(-100)]],
                column_types: vec![DataType::Int64],
            });
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}

#[test]
fn refuses_source_with_active_legacy_catalog_lock() {
    let base = tempdir().unwrap();
    let source = base.path().join("legacy");
    create_legacy(&source);
    let active = SqlEngine::open(&source).unwrap();
    let destination = base.path().join("blocked");
    assert!(migrate_legacy_sql(&source, &destination).is_err());
    assert!(!destination.exists());
    drop(active);
}

#[test]
fn refuses_active_legacy_table_lock_even_when_catalog_is_free() {
    use bradian_relational::persistent_catalog::PersistentCatalog;
    use bradian_relational::typed_table::TableStore;

    let base = tempdir().unwrap();
    let src = base.path().join("legacy");
    create_legacy(&src);
    // Retrieve exact persistent schema, then separately lock a legacy table.
    let table = {
        let cat = PersistentCatalog::open(src.join("catalog")).unwrap();
        cat.snapshot().tables().find(|t| t.name == "accounts").unwrap().clone()
    };
    let legacy = TableStore::open(src.join("tables").join(table.id.0.to_string()), table).unwrap();
    let dest = base.path().join("blocked");
    assert!(migrate_legacy_sql(&src, &dest).is_err());
    assert!(!dest.exists());
    drop(legacy);
}

#[test]
fn unexpected_orphan_legacy_table_directory_is_refused() {
    let base = tempdir().unwrap();
    let src = base.path().join("legacy");
    create_legacy(&src);
    fs::create_dir_all(src.join("tables").join("999999")).unwrap();
    let dest = base.path().join("blocked");
    assert!(matches!(
        migrate_legacy_sql(&src,&dest), Err(MigrationError::Invalid(_))
    ));
    assert!(!dest.exists());
}

#[test]
fn refuses_existing_target_without_overwriting_anything() {
    let base = tempdir().unwrap();
    let src = base.path().join("legacy");
    create_legacy(&src);
    let dst = base.path().join("shared");
    fs::create_dir(&dst).unwrap();
    fs::write(dst.join("sentinel"), b"keep").unwrap();
    assert!(matches!(
        migrate_legacy_sql(&src, &dst), Err(MigrationError::Invalid(_))
    ));
    assert_eq!(fs::read(dst.join("sentinel")).unwrap(), b"keep");
}

#[test]
fn repeated_cutover_refuses_destination_that_already_exists() {
    let base = tempdir().unwrap();
    let src = base.path().join("legacy");
    let dst = base.path().join("shared");
    create_legacy(&src);
    migrate_legacy_sql(&src, &dst).unwrap();
    assert!(migrate_legacy_sql(&src, &dst).is_err());
    assert_eq!(select_domain(&dst).len(), 2);
}

#[test]
fn cannot_migrate_source_into_its_own_subdirectory() {
    let base = tempdir().unwrap();
    let src = base.path().join("legacy");
    create_legacy(&src);
    assert!(matches!(
        migrate_legacy_sql(&src, src.join("nested")),
        Err(MigrationError::Invalid(_))
    ));
}

#[test]
fn refuses_unfinished_previous_migration_staging_directory() {
    let base = tempdir().unwrap();
    let src = base.path().join("legacy");
    create_legacy(&src);
    fs::create_dir(base.path().join(".shared.bradian-g17-incomplete")).unwrap();
    let dst = base.path().join("shared");
    assert!(matches!(
        migrate_legacy_sql(&src, &dst), Err(MigrationError::Invalid(_))
    ));
    assert!(!dst.exists());
}

#[test]
fn migration_with_only_catalog_metadata_keeps_unprovisioned_tables_empty() {
    let base = tempdir().unwrap();
    let src = base.path().join("legacy");
    let dst = base.path().join("shared");
    {
        let db = SqlEngine::open(&src).unwrap();
        db.execute("CREATE DATABASE reporting").unwrap();
        db.execute("CREATE SCHEMA reporting.public").unwrap();
        db.execute("CREATE TABLE reporting.public.empty (id BIGINT NOT NULL, PRIMARY KEY(id))").unwrap();
    }
    let report = migrate_legacy_sql(&src,&dst).unwrap();
    assert_eq!(report.total_rows,0);
    assert_eq!(report.tables.len(),1);
    let db = DomainSqlEngine::open(&dst).unwrap();
    db.with_session(|s| {
        s.execute("BEGIN")?;
        assert_eq!(s.execute("SELECT * FROM reporting.public.empty")?,
            SqlResultSet::Rows {
                columns: vec!["id".into()],
                rows: vec![],
                column_types: vec![DataType::Int64],
            });
        s.execute("ROLLBACK")?;
        Ok(())
    }).unwrap();
}


#[test]
fn corrupted_legacy_row_aborts_before_publishing_any_destination() {
    use bradian_relational::persistent_catalog::PersistentCatalog;
    use bradian_relational::row_store::RowStore;

    let base = tempdir().unwrap();
    let source = base.path().join("legacy");
    let dest = base.path().join("rejected");
    create_legacy(&source);
    let table_id = {
        let catalog = PersistentCatalog::open(source.join("catalog")).unwrap();
        catalog.snapshot().tables().find(|t| t.name == "accounts").unwrap().id
    };
    {
        let raw = RowStore::open(source.join("tables").join(table_id.0.to_string())).unwrap();
        raw.put(b"unknown-physical-key", b"invalid").unwrap();
    }
    assert!(migrate_legacy_sql(&source, &dest).is_err());
    assert!(!dest.exists());
    assert!(source.join("tables").join(table_id.0.to_string()).exists());
}

#[test]
fn migrated_destination_has_only_catalog_and_shared_domain_storage() {
    let base = tempdir().unwrap();
    let source = base.path().join("legacy");
    let dest = base.path().join("shared");
    create_legacy(&source);
    let report = migrate_legacy_sql(&source, &dest).unwrap();
    assert!(report.total_rows > 0);
    assert!(dest.join("catalog").exists());
    assert!(dest.join("shared-domain").exists());
    assert!(!dest.join("tables").exists());
    assert!(source.join("tables").exists());
}


#[test]
fn cannot_reimport_already_shared_source_as_empty_legacy_database() {
    let base = tempdir().unwrap();
    let source = base.path().join("legacy");
    let shared = base.path().join("shared");
    let second = base.path().join("incorrect-second");
    create_legacy(&source);
    migrate_legacy_sql(&source, &shared).unwrap();
    assert!(matches!(
        migrate_legacy_sql(&shared, &second),
        Err(MigrationError::Invalid(_))
    ));
    assert!(!second.exists());
    assert_eq!(select_domain(&shared).len(), 2);
}

#[test]
fn directory_admission_refuses_oversized_legacy_tables_listing_without_publishing_destination() {
    let base = tempdir().unwrap();
    let source = base.path().join("legacy");
    let destination = base.path().join("shared");
    create_legacy(&source);
    // The legacy fixture publishes three tables; one-entry admission must refuse.
    let too_tight = DirectoryLimits { max_entries: 1, max_name_bytes: 4 * 1024 * 1024 };
    let err = migrate_legacy_sql_with_policies(&source, &destination, too_tight).unwrap_err();
    assert!(matches!(
        err,
        MigrationError::Storage(StoreError::Resource(ResourceError::DirectoryLimit {
            resource: "entries",
            ..
        }))
    ));
    assert!(!destination.exists(), "refused migration must not publish destination");
    // The source side's row stores and locks are released when the error unwinds,
    // leaving it available for a second run with a sufficient policy.
    let roomy = DirectoryLimits::default();
    migrate_legacy_sql_with_policies(&source, &destination, roomy).unwrap();
    assert_eq!(select_domain(&destination).len(), 2);
}

#[test]
fn default_migrate_legacy_sql_admits_normal_legacy_tree() {
    let base = tempdir().unwrap();
    let source = base.path().join("legacy");
    let destination = base.path().join("shared");
    create_legacy(&source);
    // The default path (no policies argument) carries DirectoryLimits::default()
    // and must still accept the legacy fixture.
    migrate_legacy_sql(&source, &destination).unwrap();
    assert_eq!(select_domain(&destination).len(), 2);
}
