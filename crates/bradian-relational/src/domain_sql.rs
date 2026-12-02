//! G16 explicit SQL frontend for G15 shared-WAL multi-table transactions.
//!
//! This frontend is intentionally separate from the legacy per-table SqlEngine.
//! Existing G14 table files are NEVER silently migrated. All transactions
//! use one registered shared domain, committing row changes across tables in
//! exactly one BRWL batch. Catalog DDL remains a separate transactional scope.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;

use crate::Table;
use crate::persistent_catalog::PersistentCatalog;
use crate::row_store::BaceWiring;
use crate::sql::{
    coerce, locate, qualified, Parser, SqlError, SqlResult, SqlResultSet,
};
use crate::transaction_domain::{MultiTableStore, MultiTableTransaction};

/// SQL-enabled shared transaction domain. The durable catalog and the domain
/// own separate locks and WALs: existing metadata is resolved but not changed
/// by a domain transaction. DDL is intentionally unavailable in this API.
pub struct DomainSqlEngine {
    catalog: PersistentCatalog,
    domain: MultiTableStore,
    operation: Mutex<()>,
    _root: PathBuf,
    /// ADR 0170 — optional workspace-wide admission cap.
    /// Sampled against `WorkspaceUsage::for_catalog(&catalog)
    /// .with_domain(&domain)` before every statement.
    /// Default `GlobalBudget::default()` never rejects.
    global_budget: crate::workspace_usage::GlobalBudget,
}

impl DomainSqlEngine {
    pub fn open(root: impl AsRef<Path>) -> SqlResult<Self> {
        Self::open_with_limits(
            root,
            crate::runtime_limits::DomainLimits::default(),
            crate::runtime_limits::CatalogLimits::default(),
        )
    }

    /// Open the shared-domain SQL engine with explicit admission for the
    /// underlying `MultiTableStore` (ADR 0056) and `PersistentCatalog`
    /// (ADR 0054). Policies are not persisted; they bound live decoded
    /// state only. See also `MvccSqlEngine::open_with_limits`.
    pub fn open_with_limits(
        root: impl AsRef<Path>,
        domain_limits: crate::runtime_limits::DomainLimits,
        catalog_limits: crate::runtime_limits::CatalogLimits,
    ) -> SqlResult<Self> {
        Self::open_inner(root.as_ref(), domain_limits, catalog_limits, None)
    }

    /// ADR 0071 — open the shared-domain SQL engine under BACE wiring.
    /// The wiring is cloned into both component stores at open time;
    /// no wiring is stored on the engine itself.
    pub fn open_with_bace(root: impl AsRef<Path>, wiring: BaceWiring) -> SqlResult<Self> {
        Self::open_with_bace_and_limits(
            root, wiring,
            crate::runtime_limits::DomainLimits::default(),
            crate::runtime_limits::CatalogLimits::default(),
        )
    }

    pub fn open_with_bace_and_limits(
        root: impl AsRef<Path>, wiring: BaceWiring,
        domain_limits: crate::runtime_limits::DomainLimits,
        catalog_limits: crate::runtime_limits::CatalogLimits,
    ) -> SqlResult<Self> {
        Self::open_inner(root.as_ref(), domain_limits, catalog_limits, Some(wiring))
    }

    fn open_inner(
        root: &Path,
        domain_limits: crate::runtime_limits::DomainLimits,
        catalog_limits: crate::runtime_limits::CatalogLimits,
        wiring: Option<BaceWiring>,
    ) -> SqlResult<Self> {
        if root.join("history-domain").exists() {
            return Err(SqlError::Unsupported(
                "G23 durable history root requires HistorySqlEngine; legacy SQL ownership refused".into()
            ));
        }
        // Refuse opening a root with ANY legacy per-table data. No implicit
        // migration, dual writes, or ambiguous source of truth is allowed.
        let old_tables = root.join("tables");
        if old_tables.exists() && fs::read_dir(&old_tables)?.next().is_some() {
            return Err(SqlError::Unsupported(
                "legacy per-table storage exists; explicit verified migration is required".into(),
            ));
        }
        fs::create_dir_all(root)?;
        let (catalog, domain) = match wiring {
            Some(w) => (
                PersistentCatalog::open_with_bace_and_limits(
                    root.join("catalog"), w.clone(), catalog_limits,
                )?,
                MultiTableStore::open_with_bace_and_limits(
                    root.join("shared-domain"), w, domain_limits,
                )?,
            ),
            None => (
                PersistentCatalog::open_with_limits(root.join("catalog"), catalog_limits)?,
                MultiTableStore::open_with_limits(root.join("shared-domain"), domain_limits)?,
            ),
        };
        Ok(Self {
            catalog, domain, operation: Mutex::new(()), _root: root.to_owned(),
            global_budget: crate::workspace_usage::GlobalBudget::default(),
        })
    }

    fn resolve(&self, parts: &[String]) -> SqlResult<Table> {
        qualified(parts, 3)?;
        let snapshot = self.catalog.snapshot();
        let database = snapshot.databases().find(|db| db.name == parts[0])
            .ok_or_else(|| SqlError::Resolution(format!("unknown database {}", parts[0])))?;
        let schema = snapshot.schemas()
            .find(|s| s.database == database.id && s.name == parts[1])
            .ok_or_else(|| SqlError::Resolution(format!("unknown schema {}", parts[1])))?;
        let table = snapshot.tables()
            .find(|t| t.schema == schema.id && t.name == parts[2])
            .ok_or_else(|| SqlError::Resolution(format!("unknown table {}", parts[2])))?;
        Ok(table.clone())
    }

    /// Explicitly bind one catalog table to this shared WAL, including a
    /// persisted immutable schema pin. Re-running this for the same schema
    /// is idempotent; incompatible definitions are rejected.
    /// ADR 0170 — attach a workspace-wide admission cap.
    pub fn with_global_budget(mut self, budget: crate::workspace_usage::GlobalBudget) -> Self {
        self.global_budget = budget;
        self
    }

    /// ADR 0170 — introspect the current cap.
    pub fn global_budget(&self) -> crate::workspace_usage::GlobalBudget {
        self.global_budget
    }

    /// ADR 0266 — capture a schema snapshot of the named
    /// fully-qualified tables for later use in a session's
    /// `attach_schema_snapshot`. Unknown names return
    /// `SqlError::Resolution`.
    pub fn capture_schema_snapshot_of(
        &self, qualified_names: &[&str],
    ) -> SqlResult<crate::catalog::SchemaSnapshot> {
        let catalog = self.catalog.snapshot();
        let mut ids = Vec::with_capacity(qualified_names.len());
        for name in qualified_names {
            let parts = Parser::new(name)?.name()?;
            let t = self.resolve(&parts)?;
            ids.push(t.id);
        }
        Ok(catalog.capture_schema_snapshot(ids))
    }

    pub fn register_catalog_table(&self, qualified_name: &str) -> SqlResult<u64> {
        let _guard = self.operation.lock();
        let mut parser = Parser::new(qualified_name)?;
        let name = parser.name()?;
        parser.end()?;
        let table = self.resolve(&name)?;
        Ok(self.domain.register_table(table)?)
    }

    pub fn last_lsn(&self) -> u64 { self.domain.last_lsn() }
    pub fn checkpoint(&self) -> SqlResult<u64> { Ok(self.domain.checkpoint()?) }

    /// All statements in the callback share one mutable session. BEGIN
    /// opens a domain-wide row snapshot; COMMIT publishes one WAL frame.
    /// Leaving with a pending transaction discards all staged modifications.
    pub fn with_session<R>(
        &self,
        callback: impl FnOnce(&mut DomainSqlSession<'_>) -> SqlResult<R>,
    ) -> SqlResult<R> {
        let _guard = self.operation.lock();
        let mut session = DomainSqlSession {
            engine: self,
            active: None,
            last_commit_lsn: None,
            budget: None,
            policy: None,
            authz: None,
            schema_snapshot: None,
        };
        callback(&mut session)
    }

    /// ADR 0145 — session with a caller-supplied per-query
    /// budget (ADR 0141 `BudgetTracker`). The SELECT path
    /// charges scanned rows + checks the wall-clock
    /// deadline; breach returns `SqlError::Budget`. Other
    /// paths are unchanged.
    pub fn with_session_budget<R>(
        &self, budget: crate::query_budget::QueryBudget,
        callback: impl FnOnce(&mut DomainSqlSession<'_>) -> SqlResult<R>,
    ) -> SqlResult<R> {
        let _guard = self.operation.lock();
        let mut session = DomainSqlSession {
            engine: self,
            active: None,
            last_commit_lsn: None,
            budget: Some(crate::query_budget::BudgetTracker::new(budget)),
            policy: None,
            authz: None,
            schema_snapshot: None,
        };
        callback(&mut session)
    }

    /// ADR 0152 — session with a budget + cooperative
    /// cancellation handle.
    pub fn with_session_budget_and_cancellation<R>(
        &self,
        budget: crate::query_budget::QueryBudget,
        cancellation: crate::query_budget::CancellationHandle,
        callback: impl FnOnce(&mut DomainSqlSession<'_>) -> SqlResult<R>,
    ) -> SqlResult<R> {
        let _guard = self.operation.lock();
        let tracker = crate::query_budget::BudgetTracker::new(budget)
            .with_cancellation(cancellation);
        let mut session = DomainSqlSession {
            engine: self,
            active: None,
            last_commit_lsn: None,
            budget: Some(tracker),
            policy: None,
            authz: None,
            schema_snapshot: None,
        };
        callback(&mut session)
    }

    /// ADR 0156 — session with budget + policy together.
    pub fn with_session_budget_and_policy<R>(
        &self,
        budget: crate::query_budget::QueryBudget,
        policy: crate::access_policy::TableAccessPolicy,
        authz: bradian_core::AuthorizationContext,
        callback: impl FnOnce(&mut DomainSqlSession<'_>) -> SqlResult<R>,
    ) -> SqlResult<R> {
        let _guard = self.operation.lock();
        let mut session = DomainSqlSession {
            engine: self,
            active: None,
            last_commit_lsn: None,
            budget: Some(crate::query_budget::BudgetTracker::new(budget)),
            policy: Some(policy),
            authz: Some(authz), schema_snapshot: None,
        };
        callback(&mut session)
    }

    /// ADR 0154 — session with an ADR 0123 row/column/
    /// tenant policy. The SELECT path filters output rows
    /// via `TableAccessPolicy::allows_row`. Writes are
    /// not filtered.
    pub fn with_session_policy<R>(
        &self,
        policy: crate::access_policy::TableAccessPolicy,
        authz: bradian_core::AuthorizationContext,
        callback: impl FnOnce(&mut DomainSqlSession<'_>) -> SqlResult<R>,
    ) -> SqlResult<R> {
        let _guard = self.operation.lock();
        let mut session = DomainSqlSession {
            engine: self,
            active: None,
            last_commit_lsn: None,
            budget: None,
            policy: Some(policy),
            authz: Some(authz), schema_snapshot: None,
        };
        callback(&mut session)
    }
}

/// A scoped SQL session that may access several registered catalog tables.
pub struct DomainSqlSession<'a> {
    engine: &'a DomainSqlEngine,
    active: Option<MultiTableTransaction<'a>>,
    last_commit_lsn: Option<u64>,
    /// ADR 0145 — optional per-query budget tracker.
    budget: Option<crate::query_budget::BudgetTracker>,
    /// ADR 0154 — optional row/column/tenant policy.
    policy: Option<crate::access_policy::TableAccessPolicy>,
    /// ADR 0154 — authorization context paired with policy.
    authz: Option<bradian_core::AuthorizationContext>,
    /// ADR 0266 — captured schema snapshot. Each `execute`
    /// reconciles before dispatch; a stale snapshot surfaces
    /// `SqlError::SchemaStale` and aborts any pending
    /// transaction.
    schema_snapshot: Option<crate::catalog::SchemaSnapshot>,
}

impl<'a> DomainSqlSession<'a> {
    /// ADR 0266 — attach a schema snapshot to the session.
    /// Every subsequent `execute` reconciles the snapshot
    /// against the live catalog before dispatching.
    pub fn attach_schema_snapshot(&mut self, snapshot: crate::catalog::SchemaSnapshot) {
        self.schema_snapshot = Some(snapshot);
    }
}

impl<'a> DomainSqlSession<'a> {
    pub fn in_transaction(&self) -> bool { self.active.is_some() }
    pub fn last_commit_lsn(&self) -> Option<u64> { self.last_commit_lsn }

    /// A failed statement aborts the current transaction; subsequent COMMIT
    /// cannot accidentally publish earlier staged writes.
    pub fn execute(&mut self, sql: &str) -> SqlResult<SqlResultSet> {
        // ADR 0266 — reconcile attached snapshot before dispatch.
        if let Some(snap) = &self.schema_snapshot {
            let catalog = self.engine.catalog.snapshot();
            if let Err(stale) = snap.reconcile(&catalog) {
                self.active = None;
                return Err(SqlError::SchemaStale {
                    table: stale.table.0,
                    captured: stale.captured,
                    current: stale.current,
                });
            }
        }
        // ADR 0230 — UNION / UNION ALL across top-level SELECT
        // arms. Each arm runs through `execute_inner` with the
        // same session mutation state; UNION dedups the
        // accumulated rows.
        if let Some(parts) = crate::sql::split_top_level_unions(sql) {
            if parts.len() >= 2 {
                let mut iter = parts.into_iter();
                let (_, first_sql) = iter.next().expect("at least one part");
                let first = self.execute(&first_sql)?;
                let (columns, mut rows, mut column_types) = match first {
                    SqlResultSet::Rows { columns, rows, column_types } =>
                        (columns, rows, column_types),
                    _ => return Err(SqlError::Unsupported(
                        "UNION requires every arm to be a SELECT".into())),
                };
                let mut any_dedup = false;
                for (all, piece) in iter {
                    let next = self.execute(&piece)?;
                    let (next_cols, next_rows, next_types) = match next {
                        SqlResultSet::Rows { columns, rows, column_types } =>
                            (columns, rows, column_types),
                        _ => return Err(SqlError::Unsupported(
                            "UNION requires every arm to be a SELECT".into())),
                    };
                    if next_cols.len() != columns.len() {
                        return Err(SqlError::Unsupported(
                            "UNION arms must have the same column count".into()));
                    }
                    // ADR 0349 + 0352 — carry engine types
                    // only when every arm sourced them AND
                    // every column matches element-wise.
                    if next_types.len() != column_types.len()
                        || next_types.iter().zip(&column_types)
                            .any(|(a, b)| a != b)
                    {
                        column_types.clear();
                    }
                    rows.extend(next_rows);
                    if !all { any_dedup = true; }
                }
                if any_dedup {
                    rows = crate::sql::dedup_rows(rows);
                    crate::sql::sort_distinct_output(&mut rows);
                }
                return Ok(SqlResultSet::Rows { columns, rows, column_types });
            }
        }
        let result = self.execute_inner(sql);
        if result.is_err() { self.active = None; }
        result
    }

    fn execute_inner(&mut self, sql: &str) -> SqlResult<SqlResultSet> {
        // ADR 0170 — workspace-wide admission cap. Sampled
        // before every statement against catalog + domain
        // counts. Unlimited default never rejects.
        let usage = crate::workspace_usage::WorkspaceUsage::for_catalog(&self.engine.catalog)
            .with_domain(&self.engine.domain);
        self.engine.global_budget.check(&usage)?;
        let mut p = Parser::new(sql)?;
        let command = p.word()?;
        // ADR 0150 — one iteration = one executed statement.
        if let Some(b) = self.budget.as_mut() { b.charge_iteration()?; }
        match command.as_str() {
            "begin" => {
                p.consume_word("transaction");
                p.end()?;
                if self.active.is_some() {
                    return Err(SqlError::Unsupported("nested BEGIN is unsupported".into()));
                }
                let tx: MultiTableTransaction<'a> = self.engine.domain.begin_transaction()?;
                self.active = Some(tx);
                Ok(SqlResultSet::Command { affected: 0 })
            }
            "commit" => {
                p.end()?;
                let tx = self.active.take().ok_or_else(||
                    SqlError::Unsupported("COMMIT without BEGIN".into()))?;
                let lsn = tx.commit()?;
                self.last_commit_lsn = Some(lsn);
                Ok(SqlResultSet::Command { affected: 0 })
            }
            "rollback" => {
                p.end()?;
                let tx = self.active.take().ok_or_else(||
                    SqlError::Unsupported("ROLLBACK without BEGIN".into()))?;
                tx.rollback();
                Ok(SqlResultSet::Command { affected: 0 })
            }
            "insert" | "select" | "update" | "delete" => {
                // Resolve and parse before applying any change. On any error,
                // execute() drops the pending transaction entirely.
                let tx = self.active.as_mut().ok_or_else(||
                    SqlError::Unsupported("BEGIN required before transactional DML".into()))?;
                match command.as_str() {
                    "insert" => {
                        // ADR 0147 — deadline check before mutation.
                        if let Some(b) = self.budget.as_ref() { b.check_deadline()?; }
                        p.expect("into")?;
                        let table = self.engine.resolve(&p.name()?)?;
                        let names = p.list(|parser| parser.word())?;
                        // ADR 0230 — INSERT INTO … SELECT inside
                        // a transactional session: read source
                        // rows through the active tx so they see
                        // this session's own mutations.
                        if p.consume_word("select") {
                            let mut src_cols: Vec<String> = vec![p.word()?];
                            while p.consume_symbol(',') { src_cols.push(p.word()?); }
                            p.expect("from")?;
                            let src_table = self.engine.resolve(&p.name()?)?;
                            let where_clause = if p.next_is_word("where") {
                                Some(crate::sql::parse_select_where(&mut p, &src_table)?)
                            } else { None };
                            let returning = crate::sql::parse_returning(&mut p, &table)?;
                            p.end()?;
                            if src_cols.len() != names.len() || names.len() != table.columns.len() {
                                return Err(SqlError::Unsupported(
                                    "INSERT SELECT must project every target column exactly once".into()));
                            }
                            let src_positions: Vec<usize> = src_cols.iter()
                                .map(|c| locate(&src_table, c))
                                .collect::<SqlResult<Vec<_>>>()?;
                            let src_rows: Vec<Vec<_>> = match &where_clause {
                                Some(crate::sql::SelectWhere::KeyPredicate(key)) =>
                                    tx.get(src_table.id, key)?.into_iter().collect(),
                                Some(crate::sql::SelectWhere::JsonPathPredicates(preds)) =>
                                    crate::sql::apply_where_filter(tx.scan(src_table.id)?, &src_table, preds)?,
                                None => tx.scan(src_table.id)?,
                            };
                            let mut unique_pool: Vec<Vec<_>> = if !table.unique_keys.is_empty() {
                                tx.scan(table.id)?
                            } else { Vec::new() };
                            let mut captured: Vec<Vec<_>> = Vec::new();
                            let mut inserted_bytes: u64 = 0;
                            for src_row in src_rows {
                                let mut fields = BTreeMap::new();
                                for (name_, pos) in names.iter().zip(&src_positions) {
                                    if fields.insert(name_.clone(), src_row[*pos].clone()).is_some() {
                                        return Err(SqlError::Syntax(
                                            format!("repeated INSERT column {name_}")));
                                    }
                                }
                                let row: Vec<_> = table.columns.iter().map(|column| {
                                    let v = fields.remove(&column.name)
                                        .ok_or_else(|| SqlError::Resolution(format!(
                                            "missing column {}", column.name)))?;
                                    match (&column.data_type, &v) {
                                        (crate::DataType::Int32, crate::typed_table::Value::Int64(n)) =>
                                            Ok(crate::typed_table::Value::Int32((*n).try_into()
                                                .map_err(|_| SqlError::Type(
                                                    "INSERT SELECT: value does not fit Int32".into()))?)),
                                        (crate::DataType::Int64, crate::typed_table::Value::Int32(n)) =>
                                            Ok(crate::typed_table::Value::Int64(i64::from(*n))),
                                        _ => Ok(v),
                                    }
                                }).collect::<SqlResult<Vec<_>>>()?;
                                crate::sql::check_row(&table, &row)?;
                                crate::sql::fk_check_child_row_tx(&self.engine.catalog, &table, &row, tx)?;
                                if !table.unique_keys.is_empty() {
                                    crate::unique_check::UniqueConstraintChecker::new(&table)
                                        .check(&row, unique_pool.iter().cloned())?;
                                }
                                inserted_bytes += crate::query_budget::row_bytes(&row);
                                tx.insert(table.id, &row)?;
                                if !table.unique_keys.is_empty() {
                                    unique_pool.push(row.clone());
                                }
                                captured.push(row);
                            }
                            if let Some(b) = self.budget.as_mut() {
                                b.charge_rows(captured.len() as u64)?;
                                b.charge_bytes(inserted_bytes)?;
                            }
                            return crate::sql::finish_dml_result_with_table(&table, captured, returning.as_deref());
                        }
                        p.expect("values")?;
                        // ADR 0220 — accept one or more tuples.
                        let mut tuples: Vec<Vec<crate::sql::Literal>> = Vec::new();
                        loop {
                            tuples.push(p.list(|parser| parser.literal())?);
                            if !p.consume_symbol(',') { break; }
                        }
                        // ADR 0223 — optional ON CONFLICT clause.
                        let on_conflict = crate::sql::parse_on_conflict(&mut p, &table)?;
                        // ADR 0221 — optional RETURNING tail.
                        let returning = crate::sql::parse_returning(&mut p, &table)?;
                        p.end()?;
                        if names.len() != table.columns.len() {
                            return Err(SqlError::Unsupported(
                                "INSERT must list every table column exactly once".into()));
                        }
                        for lits in &tuples {
                            if lits.len() != names.len() {
                                return Err(SqlError::Unsupported(
                                    "every INSERT VALUES tuple must match the column list".into()));
                            }
                        }
                        let mut rows: Vec<Vec<crate::typed_table::Value>> = Vec::with_capacity(tuples.len());
                        for lits in tuples {
                            let mut fields = BTreeMap::new();
                            for (name, value) in names.iter().cloned().zip(lits) {
                                locate(&table, &name)?;
                                if fields.insert(name.clone(), value).is_some() {
                                    return Err(SqlError::Syntax(format!("duplicate column {name}")));
                                }
                            }
                            let row = table.columns.iter().map(|column| {
                                let lit = fields.remove(&column.name)
                                    .ok_or_else(|| SqlError::Resolution("missing column".into()))?;
                                coerce(&lit, column)
                            }).collect::<SqlResult<Vec<_>>>()?;
                            rows.push(row);
                        }
                        let mut unique_pool: Vec<Vec<_>> = if !table.unique_keys.is_empty() {
                            tx.scan(table.id)?
                        } else { Vec::new() };
                        let mut captured: Vec<Vec<_>> = Vec::new();
                        let mut inserted_bytes: u64 = 0;
                        let pk_positions: Vec<usize> = table.primary_key.columns.iter()
                            .map(|c| locate(&table, c))
                            .collect::<SqlResult<Vec<_>>>()?;
                        for row in rows {
                            // ADR 0223 — ON CONFLICT handling.
                            if let Some(action) = &on_conflict {
                                let pk: Vec<_> = pk_positions.iter()
                                    .map(|p| row[*p].clone()).collect();
                                if let Some(mut existing) = tx.get(table.id, &pk)? {
                                    match action {
                                        crate::sql::OnConflict::DoNothing => continue,
                                        crate::sql::OnConflict::DoUpdate { assignments } => {
                                            for (col, lit) in assignments {
                                                let idx = locate(&table, col)?;
                                                existing[idx] = coerce(lit, &table.columns[idx])?;
                                            }
                                            crate::sql::check_row(&table, &existing)?;
                                            crate::sql::fk_check_child_row_tx(&self.engine.catalog, &table, &existing, tx)?;
                                            if !table.unique_keys.is_empty() {
                                                let others = tx.scan(table.id)?.into_iter()
                                                    .filter(|r| pk_positions.iter().zip(pk.iter())
                                                        .any(|(pos, k)| &r[*pos] != k));
                                                crate::unique_check::UniqueConstraintChecker::new(&table)
                                                    .check(&existing, others)?;
                                            }
                                            inserted_bytes += crate::query_budget::row_bytes(&existing);
                                            tx.replace(table.id, &existing)?;
                                            captured.push(existing);
                                            continue;
                                        }
                                    }
                                }
                            }
                            crate::sql::check_row(&table, &row)?;
                            crate::sql::fk_check_child_row_tx(&self.engine.catalog, &table, &row, tx)?;
                            if !table.unique_keys.is_empty() {
                                crate::unique_check::UniqueConstraintChecker::new(&table)
                                    .check(&row, unique_pool.iter().cloned())?;
                            }
                            inserted_bytes += crate::query_budget::row_bytes(&row);
                            tx.insert(table.id, &row)?;
                            if !table.unique_keys.is_empty() {
                                unique_pool.push(row.clone());
                            }
                            captured.push(row);
                        }
                        if let Some(b) = self.budget.as_mut() {
                            b.charge_rows(captured.len() as u64)?;
                            b.charge_bytes(inserted_bytes)?;
                        }
                        crate::sql::finish_dml_result_with_table(&table, captured, returning.as_deref())
                    }
                    "select" => {
                        // ADR 0145 — deadline check before scan.
                        if let Some(b) = self.budget.as_ref() { b.check_deadline()?; }
                        // ADR 0188 — projection list accepts bare
                        // `col` and `col -> 'key'` / `col ->> 'key'`
                        // JSON path extractions, mirroring ADR 0186
                        // for SqlEngine.
                        // ADR 0219 — SELECT DISTINCT dedups output.
                        let distinct = p.consume_word("distinct");
                        // ADR 0213/0214/0217 — projection list may
                        // mix bare columns and aggregates.
                        let caller_wildcard = p.consume_symbol('*');
                        let requested_items: Option<Vec<crate::sql::SelectItem>> = if caller_wildcard { None } else {
                            let mut out = vec![crate::sql::parse_select_item(&mut p)?];
                            while p.consume_symbol(',') {
                                out.push(crate::sql::parse_select_item(&mut p)?);
                            }
                            Some(out)
                        };
                        p.expect("from")?;
                        let table = self.engine.resolve(&p.name()?)?;
                        let mut select_items: Vec<crate::sql::SelectItem> = requested_items.unwrap_or_else(||
                            table.columns.iter()
                                .map(|c| crate::sql::SelectItem::Column(crate::sql::Projection::Column(c.name.clone())))
                                .collect());
                        let any_aggregate = select_items.iter().any(|it| it.is_aggregate());
                        let scalar_aggregate: Option<crate::sql::AggSpec> =
                            if any_aggregate && select_items.len() == 1 {
                                match &select_items[0] {
                                    crate::sql::SelectItem::Agg(spec) => Some(spec.clone()),
                                    _ => None,
                                }
                            } else { None };
                        // ADR 0155 — column-level policy filtering.
                        if let Some(p_) = self.policy.as_ref() {
                            if p_.column_level.is_configured() {
                                if caller_wildcard {
                                    select_items.retain(|item| match item {
                                        crate::sql::SelectItem::Column(pj) => p_.column_level.allows_read(pj.source_column()),
                                        crate::sql::SelectItem::Agg(_) | crate::sql::SelectItem::Func(_) => true,
                                    });
                                } else {
                                    for item in &select_items {
                                        if let crate::sql::SelectItem::Column(pj) = item {
                                            if !p_.column_level.allows_read(pj.source_column()) {
                                                return Err(SqlError::Policy(
                                                    crate::access_policy::PolicyError::ColumnDenied {
                                                        column: pj.source_column().into(),
                                                    }));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        // ADR 0190 — WHERE accepts PK equality
                        // or JSON-path equality (full scan +
                        // post-filter).
                        let where_clause = if p.next_is_word("where") {
                            Some(crate::sql::parse_select_where(&mut p, &table)?)
                        } else { None };
                        // ADR 0217 — GROUP BY between WHERE and ORDER BY.
                        let group_keys = crate::sql::parse_group_by(&mut p, &table)?;
                        let having = crate::sql::parse_having(&mut p, &table, &group_keys)?;
                        // ADR 0219 — orthogonal to grouping.
                        if distinct && (any_aggregate || !group_keys.is_empty()) {
                            return Err(SqlError::Unsupported(
                                "DISTINCT cannot be combined with aggregates or GROUP BY".into()));
                        }
                        if !group_keys.is_empty() || (any_aggregate && scalar_aggregate.is_none()) {
                            if group_keys.is_empty() {
                                return Err(SqlError::Unsupported(
                                    "mixing aggregate and bare projections requires GROUP BY".into()));
                            }
                            for item in &select_items {
                                if let crate::sql::SelectItem::Column(crate::sql::Projection::Column(name)) = item {
                                    if !group_keys.iter().any(|k| k == name) {
                                        return Err(SqlError::Unsupported(format!(
                                            "projection {name} must appear in GROUP BY")));
                                    }
                                } else if let crate::sql::SelectItem::Column(crate::sql::Projection::JsonPath { .. }) = item {
                                    return Err(SqlError::Unsupported(
                                        "GROUP BY with JSON-path projection is not supported".into()));
                                }
                            }
                        }
                        // ADR 0212 — ORDER BY / LIMIT / OFFSET.
                        let window = crate::select_window::SelectWindow::parse(&mut p, &table)?;
                        let plain_projections: Vec<crate::sql::Projection> = select_items.iter().filter_map(|item|
                            if let crate::sql::SelectItem::Column(pj) = item { Some(pj.clone()) } else { None }
                        ).collect();
                        let positions: Vec<usize> = plain_projections.iter()
                            .map(|pj| locate(&table, pj.source_column()))
                            .collect::<SqlResult<Vec<_>>>()?;
                        let rows: Vec<Vec<_>> = match &where_clause {
                            Some(crate::sql::SelectWhere::KeyPredicate(key)) =>
                                tx.get(table.id, key)?.into_iter().collect(),
                            Some(crate::sql::SelectWhere::JsonPathPredicates(_)) =>
                                tx.scan(table.id)?,
                            None => tx.scan(table.id)?,
                        };
                        p.end()?;
                        // ADR 0145 — charge rows after scan.
                        // ADR 0148 — charge materialized bytes.
                        if let Some(b) = self.budget.as_mut() {
                            b.charge_rows(rows.len() as u64)?;
                            b.charge_bytes(crate::query_budget::rows_bytes(&rows))?;
                            b.check_deadline()?;
                        }
                        // ADR 0154 — row/column/tenant policy filter.
                        let rows: Vec<Vec<_>> = if let (Some(p_), Some(a)) =
                            (self.policy.as_ref(), self.authz.as_ref())
                        {
                            let schema_cols: Vec<String> = table.columns.iter()
                                .map(|c| c.name.clone()).collect();
                            let mut kept = Vec::with_capacity(rows.len());
                            for row in rows {
                                if p_.allows_row(&row, &schema_cols, a)? {
                                    kept.push(row);
                                }
                            }
                            kept
                        } else { rows };
                        // ADR 0190 — post-scan JSON-path filter.
                        let rows = match &where_clause {
                            Some(crate::sql::SelectWhere::JsonPathPredicates(preds)) =>
                                crate::sql::apply_where_filter(rows, &table, preds)?,
                            _ => rows,
                        };
                        // ADR 0213/0214/0215/0216 — scalar aggregate.
                        if let Some(spec) = scalar_aggregate {
                            let value = crate::sql::evaluate_aggregate(&spec, &table, &rows)?;
                            // ADR 0348 — engine-sourced aggregate type.
                            let column_types = crate::sql::aggregate_result_type(&spec, &table)
                                .map(|t| vec![t]).unwrap_or_default();
                            return Ok(SqlResultSet::Rows {
                                columns: vec![spec.result_column().into()],
                                rows: vec![vec![value]], column_types,
                            });
                        }
                        // ADR 0217 — grouped evaluation.
                        if !group_keys.is_empty() {
                            return crate::sql::evaluate_grouped(&table, rows, &group_keys, &select_items, having.as_ref());
                        }
                        // ADR 0212 — apply ordering + window.
                        let rows = window.apply(rows, &table)?;
                        // ADR 0376 — the shared SELECT shape
                        // the main engine already uses: when
                        // any projection is a scalar function
                        // (ADR 0232/0350), iterate the full
                        // select_items against the full row
                        // so functions can reference columns
                        // outside the projection list; else
                        // fall back to the fast bare-column
                        // path driven by `plain_projections`.
                        let any_func = select_items.iter().any(|it| it.is_func());
                        let columns: Vec<String> = if any_func {
                            select_items.iter().map(|it| it.label()).collect()
                        } else {
                            plain_projections.iter().map(|pj| pj.label()).collect()
                        };
                        let projected: Vec<Vec<_>> = if any_func {
                            rows.into_iter().map(|row: Vec<_>|
                                select_items.iter().map(|item| match item {
                                    crate::sql::SelectItem::Column(pj) => {
                                        let pos = crate::sql::locate(&table, pj.source_column())?;
                                        crate::sql::apply_projection(pj, row[pos].clone())
                                    }
                                    crate::sql::SelectItem::Func(fe) =>
                                        crate::sql::evaluate_func(fe, &row, &table),
                                    crate::sql::SelectItem::Agg(_) =>
                                        unreachable!("scalar aggregate branch handled above"),
                                }).collect::<SqlResult<Vec<_>>>()
                            ).collect::<SqlResult<Vec<Vec<_>>>>()?
                        } else {
                            rows.into_iter().map(|row: Vec<_>|
                                positions.iter().zip(&plain_projections).map(|(pos, pj)|
                                    crate::sql::apply_projection(pj, row[*pos].clone())
                                ).collect::<SqlResult<Vec<_>>>()
                            ).collect::<SqlResult<Vec<Vec<_>>>>()?
                        };
                        // ADR 0219 — dedup + sort output.
                        let projected = if distinct {
                            let mut out = crate::sql::dedup_rows(projected);
                            crate::sql::sort_distinct_output(&mut out);
                            out
                        } else { projected };
                        // ADR 0347 + 0350 + 0376 — source
                        // column_types from the catalog
                        // (bare columns) + `func_result_type`
                        // (scalar functions). Any un-typable
                        // item drops the vec back to empty so
                        // the wire layer falls back to row
                        // inference.
                        let column_types: Vec<crate::model::DataType> = if any_func {
                            let mut types = Vec::with_capacity(select_items.len());
                            let mut complete = true;
                            for item in &select_items {
                                match item {
                                    crate::sql::SelectItem::Column(crate::sql::Projection::Column(name)) => {
                                        if name.contains('.') { complete = false; break; }
                                        match crate::sql::locate(&table, name) {
                                            Ok(idx) => types.push(table.columns[idx].data_type.clone()),
                                            Err(_)  => { complete = false; break; }
                                        }
                                    }
                                    crate::sql::SelectItem::Func(fe) => {
                                        match crate::sql::func_result_type(fe, &table) {
                                            Some(t) => types.push(t),
                                            None    => { complete = false; break; }
                                        }
                                    }
                                    _ => { complete = false; break; }
                                }
                            }
                            if complete { types } else { Vec::new() }
                        } else {
                            let mut types = Vec::with_capacity(plain_projections.len());
                            let mut complete = true;
                            for pj in &plain_projections {
                                if let crate::sql::Projection::Column(name) = pj {
                                    if name.contains('.') { complete = false; break; }
                                    match crate::sql::locate(&table, name) {
                                        Ok(idx) => types.push(table.columns[idx].data_type.clone()),
                                        Err(_)  => { complete = false; break; }
                                    }
                                } else { complete = false; break; }
                            }
                            if complete { types } else { Vec::new() }
                        };
                        Ok(SqlResultSet::Rows { columns, rows: projected, column_types })
                    }
                    "update" => {
                        // ADR 0147 — deadline check before mutation.
                        if let Some(b) = self.budget.as_ref() { b.check_deadline()?; }
                        let table = self.engine.resolve(&p.name()?)?;
                        p.expect("set")?;
                        // ADR 0192 — bare + JSON-path assignments.
                        let updates = p.path_assignments()?;
                        // ADR 0199 — WHERE accepts PK equality
                        // or JSON-path predicate.
                        let where_clause = crate::sql::parse_select_where(&mut p, &table)?;
                        let returning = crate::sql::parse_returning(&mut p, &table)?;
                        p.end()?;
                        let mut replacements = BTreeMap::new();
                        let mut json_assignments: Vec<(usize, Vec<crate::sql::JsonSegment>, bool, crate::sql::Literal)> = Vec::new();
                        let mut json_removes: Vec<(usize, Vec<crate::sql::JsonSegment>)> = Vec::new();
                        let mut json_inserts: Vec<(usize, Vec<crate::sql::JsonSegment>, bool, crate::sql::Literal)> = Vec::new();
                        let mut json_concats: Vec<(usize, Vec<crate::sql::JsonSegment>, crate::sql::Literal)> = Vec::new();
                        for change in updates {
                            match change {
                                crate::sql::SetAssignment::Column { column, value } => {
                                    if table.primary_key.columns.contains(&column) {
                                        return Err(SqlError::Unsupported("primary key UPDATE not supported".into()));
                                    }
                                    let position = locate(&table, &column)?;
                                    if replacements.insert(position, coerce(&value, &table.columns[position])?).is_some() {
                                        return Err(SqlError::Syntax("duplicate SET column".into()));
                                    }
                                }
                                crate::sql::SetAssignment::JsonPath { column, path, as_text, value } => {
                                    if table.primary_key.columns.contains(&column) {
                                        return Err(SqlError::Unsupported("primary key UPDATE not supported".into()));
                                    }
                                    let position = locate(&table, &column)?;
                                    json_assignments.push((position, path, as_text, value));
                                }
                                crate::sql::SetAssignment::JsonRemove { column, path } => {
                                    if table.primary_key.columns.contains(&column) {
                                        return Err(SqlError::Unsupported("primary key UPDATE not supported".into()));
                                    }
                                    let position = locate(&table, &column)?;
                                    json_removes.push((position, path));
                                }
                                crate::sql::SetAssignment::JsonInsert { column, path, as_text, value } => {
                                    if table.primary_key.columns.contains(&column) {
                                        return Err(SqlError::Unsupported("primary key UPDATE not supported".into()));
                                    }
                                    let position = locate(&table, &column)?;
                                    json_inserts.push((position, path, as_text, value));
                                }
                                crate::sql::SetAssignment::JsonConcat { column, path, value } => {
                                    if table.primary_key.columns.contains(&column) {
                                        return Err(SqlError::Unsupported("primary key UPDATE not supported".into()));
                                    }
                                    let position = locate(&table, &column)?;
                                    json_concats.push((position, path, value));
                                }
                            }
                        }
                        let pk_positions: Vec<usize> = table.primary_key.columns.iter()
                            .map(|c| locate(&table, c))
                            .collect::<SqlResult<Vec<_>>>()?;
                        let targets: Vec<(Vec<crate::typed_table::Value>, Vec<crate::typed_table::Value>)> = match &where_clause {
                            crate::sql::SelectWhere::KeyPredicate(pk) => match tx.get(table.id, pk)? {
                                Some(row) => vec![(pk.clone(), row)],
                                None => Vec::new(),
                            },
                            crate::sql::SelectWhere::JsonPathPredicates(preds) => {
                                let filtered = crate::sql::apply_where_filter(
                                    tx.scan(table.id)?, &table, preds)?;
                                filtered.into_iter().map(|row| {
                                    let pk: Vec<crate::typed_table::Value> = pk_positions.iter()
                                        .map(|p| row[*p].clone()).collect();
                                    (pk, row)
                                }).collect()
                            }
                        };
                        let mut written_bytes: u64 = 0;
                        let mut affected: u64 = 0;
                        let mut captured: Vec<Vec<crate::typed_table::Value>> = Vec::new();
                        for (pk, mut row) in targets {
                            for (pos, value) in &replacements { row[*pos] = value.clone(); }
                            for (pos, path, as_text, literal) in &json_assignments {
                                let col_name = table.columns[*pos].name.clone();
                                row[*pos] = crate::sql::apply_json_path_mutation(
                                    &col_name, &row[*pos], path, *as_text, literal)?;
                            }
                            // ADR 0200 — JSON removes.
                            for (pos, path) in &json_removes {
                                let col_name = table.columns[*pos].name.clone();
                                row[*pos] = crate::sql::apply_json_path_remove(
                                    &col_name, &row[*pos], path)?;
                            }
                            // ADR 0201 — JSON array inserts.
                            for (pos, path, as_text, literal) in &json_inserts {
                                let col_name = table.columns[*pos].name.clone();
                                row[*pos] = crate::sql::apply_json_path_insert(
                                    &col_name, &row[*pos], path, *as_text, literal)?;
                            }
                            // ADR 0203 — JSON array CONCAT.
                            for (pos, path, literal) in &json_concats {
                                let col_name = table.columns[*pos].name.clone();
                                row[*pos] = crate::sql::apply_json_path_concat(
                                    &col_name, &row[*pos], path, literal)?;
                            }
                            crate::sql::check_row(&table, &row)?;
                            crate::sql::fk_check_child_row_tx(&self.engine.catalog, &table, &row, tx)?;
                            if !table.unique_keys.is_empty() {
                                let others = tx.scan(table.id)?.into_iter()
                                    .filter(|r| pk_positions.iter().zip(pk.iter())
                                        .any(|(pos, k)| &r[*pos] != k));
                                crate::unique_check::UniqueConstraintChecker::new(&table)
                                    .check(&row, others)?;
                            }
                            let row_bytes = crate::query_budget::row_bytes(&row);
                            written_bytes = written_bytes.saturating_add(row_bytes);
                            tx.replace(table.id, &row)?;
                            captured.push(row);
                            affected += 1;
                        }
                        if let Some(b) = self.budget.as_mut() {
                            b.charge_rows(affected)?;
                            if affected > 0 { b.charge_bytes(written_bytes)?; }
                        }
                        crate::sql::finish_dml_result_with_table(&table, captured, returning.as_deref())
                    }
                    "delete" => {
                        // ADR 0147 — deadline check before mutation.
                        if let Some(b) = self.budget.as_ref() { b.check_deadline()?; }
                        p.expect("from")?;
                        let table = self.engine.resolve(&p.name()?)?;
                        // ADR 0199 — WHERE accepts PK equality
                        // or JSON-path predicate.
                        let where_clause = crate::sql::parse_select_where(&mut p, &table)?;
                        let returning = crate::sql::parse_returning(&mut p, &table)?;
                        p.end()?;
                        let pk_positions: Vec<usize> = table.primary_key.columns.iter()
                            .map(|c| locate(&table, c))
                            .collect::<SqlResult<Vec<_>>>()?;
                        let targets: Vec<(Vec<crate::typed_table::Value>, Vec<crate::typed_table::Value>)> = match &where_clause {
                            crate::sql::SelectWhere::KeyPredicate(pk) => match tx.get(table.id, pk)? {
                                Some(row) => vec![(pk.clone(), row)],
                                None => Vec::new(),
                            },
                            crate::sql::SelectWhere::JsonPathPredicates(preds) => {
                                let filtered = crate::sql::apply_where_filter(
                                    tx.scan(table.id)?, &table, preds)?;
                                filtered.into_iter().map(|row| {
                                    let pk: Vec<crate::typed_table::Value> = pk_positions.iter()
                                        .map(|p| row[*p].clone()).collect();
                                    (pk, row)
                                }).collect()
                            }
                        };
                        let mut deleted_bytes: u64 = 0;
                        let mut affected: u64 = 0;
                        let mut captured: Vec<Vec<crate::typed_table::Value>> = Vec::new();
                        for (pk, row) in targets {
                            crate::sql::fk_apply_parent_delete_tx(&self.engine.catalog, &table, &pk, tx)?;
                            tx.delete(table.id, &pk)?;
                            deleted_bytes = deleted_bytes.saturating_add(crate::query_budget::row_bytes(&row));
                            captured.push(row);
                            affected += 1;
                        }
                        if let Some(b) = self.budget.as_mut() {
                            b.charge_rows(affected)?;
                            if affected > 0 { b.charge_bytes(deleted_bytes)?; }
                        }
                        crate::sql::finish_dml_result_with_table(&table, captured, returning.as_deref())
                    }
                    _ => unreachable!(),
                }
            }
            _ => Err(SqlError::Unsupported(format!(
                "shared-domain SQL sessions do not support {command}"
            ))),
        }
    }
}
