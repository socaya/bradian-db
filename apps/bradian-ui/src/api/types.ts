// Shapes mirror the Rust serde structs in bradian-serving / bradian-core /
// bradian-planner / bradian-storage. Keep these aligned by hand; a codegen
// pass is a later iteration.

export type ConsistencyMode =
  | 'EDGE_LATEST'
  | 'EDGE_STABLE'
  | 'CENTRAL_ACKNOWLEDGED'
  | { AsOf: number };

export interface SiteCoverage {
  complete: string[];
  partial: string[];
  missing: string[];
}

export interface Provenance {
  data_revision: number;
  metadata_revision: string;
  consistency: ConsistencyMode;
  watermark_ms: number;
  site_coverage: SiteCoverage;
  is_exact: boolean;
  note?: string;
}

export interface RuntimeMetrics {
  scanned_rows: number;
  scanned_bytes: number;
  output_rows: number;
  peak_memory_bytes: number;
  spilled_bytes: number;
}

export type ValueJson =
  | { Null: null }
  | { Bool: boolean }
  | { I64: number }
  | { F64: number }
  | { Decimal128: { value: string; scale: number } }
  | { Str: string }
  | { Uid: string }
  | { Timestamp: number }
  | { Period: string };

export interface QueryResponse {
  columns: string[];
  rows: ValueJson[][];
  provenance: Provenance;
  metrics: RuntimeMetrics;
}

export interface QueryRequestAggregate {
  kind: 'aggregate';
  dataset: string;
  partition: string;
  measures: AggregationSpec[];
  group_by: string[];
  period?: PeriodSpec;
  org_unit?: OrgUnitSelector;
  filters: FilterSpec[];
  order_by: OrderSpec[];
  limit?: number;
}

export interface QueryRequestProgramIndicator {
  kind: 'program_indicator';
  program: string;
  partition: string;
  indicator: string;
  group_by: string[];
  period?: PeriodSpec;
  org_unit?: OrgUnitSelector;
  filters: FilterSpec[];
  limit?: number;
}

export type QueryRequest = QueryRequestAggregate | QueryRequestProgramIndicator;

export type AggregationSpec =
  | { op: 'count_star' }
  | { op: 'count'; column: string }
  | { op: 'count_distinct'; column: string }
  | { op: 'sum'; column: string }
  | { op: 'min'; column: string }
  | { op: 'max'; column: string }
  | { op: 'avg'; column: string };

export type PeriodSpec =
  | { range: { period_type: string; start: string; end: string } }
  | { exact: string }
  | { in: string[] };

export type OrgUnitSelector = { in: string[] } | { subtree: string[] };

export type FilterSpec =
  | { op: 'eq'; column: string; value: ValueJson }
  | { op: 'not_eq'; column: string; value: ValueJson }
  | { op: 'lt'; column: string; value: ValueJson }
  | { op: 'lt_eq'; column: string; value: ValueJson }
  | { op: 'gt'; column: string; value: ValueJson }
  | { op: 'gt_eq'; column: string; value: ValueJson }
  | { op: 'in'; column: string; values: ValueJson[] }
  | { op: 'is_null'; column: string }
  | { op: 'is_not_null'; column: string };

export interface OrderSpec {
  column: string;
  descending: boolean;
  nulls_first: boolean;
}

export interface ExplainPlan {
  root: OperatorNode;
  partition: string;
  dataset: string;
  metadata_revision: string;
}
export interface OperatorNode {
  name: string;
  details: string;
  estimated_rows?: number;
  children: OperatorNode[];
}

export interface EngineHealth {
  status: string;
  catalog_revision: string;
  partitions_open: number;
  query_history_size: number;
}

export interface CatalogSummary {
  revision: string;
}

export interface FreshnessResponse {
  dataset: string;
  partition: string;
  watermark_ms: number;
  data_revision: number;
  segment_count: number;
}

export interface DataProduct {
  id: string;
  owner: string;
  grain: string[];
  measures: string[];
  description: string;
  consumers: string[];
  freshness_contract: {
    max_staleness_seconds: number;
    consistency: ConsistencyMode;
  };
  sample_query?: QueryRequest;
}

export type JobStatus = 'PENDING' | 'RUNNING' | 'SUCCEEDED' | 'FAILED' | 'CANCELLED';

export interface JobRecord {
  id: string;
  kind: string;
  submitted_at_ms: number;
  started_at_ms?: number;
  finished_at_ms?: number;
  status: JobStatus;
  progress: unknown;
  result: unknown;
  error?: string;
  submitted_by?: string;
}

// ADR 0387 — one line of the ADR 0345→0384 audit
// JSONL. Fields are optional because the wire handler
// sets different subsets per action (execute_rows
// carries rows/bytes but session_open doesn't).
export interface AuditEntry {
  timestamp_ms: number;
  principal_id: string;
  action: string;
  target: string;
  plan_fingerprint?: string;
  detail?: string;
  duration_ms?: number;
  duration_us?: number;
  rows_returned?: number;
  affected_rows?: number;
  bytes_emitted?: number;
  bytes_by_type?: Record<string, number>;
  cells_by_type?: Record<string, number>;
  deadline_ms?: number;
  cancel_cause?: string;
  /// ADR 0416 / 0417 — Subject DN OU component
  /// of the forwarded mTLS cert, when the
  /// trusted-upstream header (XFCC or plain DN)
  /// carried one.
  principal_ou?: string;
  /// ADR 0416 / 0418 — SPIFFE URI from the
  /// Envoy XFCC `URI=` key, after optional
  /// trust-domain allow-list filtering.
  principal_uri?: string;
}

export interface AuditTailResponse {
  entries: AuditEntry[];
  parse_errors: number;
  /// ADR 0396 — smallest timestamp_ms in the
  /// returned window, or absent when empty. Pass
  /// back as `before_ms` to load older entries.
  oldest_ms?: number;
  /// ADR 0397 — largest timestamp_ms in the
  /// returned window, or absent when empty. Pass
  /// back as `after_ms` to load newer entries.
  newest_ms?: number;
  /// ADR 0396 + 0397 — true if the bounded window
  /// dropped matching entries at either end
  /// (there's more available beyond the window).
  has_more: boolean;
  /// ADR 0401 — opaque base64url cursor for the
  /// FIRST entry; pass as `before` to walk older.
  oldest_cursor?: string;
  /// ADR 0401 — opaque base64url cursor for the
  /// LAST entry; pass as `after` to walk newer.
  newest_cursor?: string;
  /// ADR 0405 — inode number of the audit log
  /// file (Unix) or absent elsewhere. Compare
  /// across responses to detect mid-pagination
  /// rotation.
  generation?: number;
  /// ADR 0408 — audit file size in bytes. Shrinks
  /// on in-place truncation (where `generation`
  /// doesn't change). Compare across responses:
  /// if size decreased, the cursor's byte offset
  /// is invalid — restart pagination.
  file_size?: number;
}
