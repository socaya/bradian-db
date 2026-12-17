// Thin wrapper over `fetch`. Returns typed envelopes; surfaces HTTP errors verbatim so
// the UI can distinguish 401 (sign in), 403 (permission), 404 (not found), 413 (budget),
// 410 (cancelled), 500 (internal) and show the right state.

import type {
  AuditTailResponse,
  CatalogSummary,
  DataProduct,
  EngineHealth,
  ExplainPlan,
  FreshnessResponse,
  JobRecord,
  QueryRequest,
  QueryResponse,
} from './types';

export class ApiError extends Error {
  constructor(public status: number, public code: string, message: string) {
    super(message);
  }
}

async function request<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, {
    headers: { 'content-type': 'application/json', ...(init?.headers ?? {}) },
    ...init,
  });
  if (!res.ok) {
    let code = 'http_' + res.status;
    let message = res.statusText;
    try {
      const body = await res.json();
      code = body.code ?? code;
      message = body.message ?? message;
    } catch {
      // body not JSON; fall back to status text
    }
    throw new ApiError(res.status, code, message);
  }
  if (res.status === 204) return undefined as T;
  return (await res.json()) as T;
}

export const api = {
  health: () => request<EngineHealth>('/api/analytics/v1/engine/health'),

  catalog: () => request<CatalogSummary>('/api/analytics/v1/catalog'),

  freshness: (dataset: string, partition: string) =>
    request<FreshnessResponse>('/api/analytics/v1/freshness', {
      method: 'POST',
      body: JSON.stringify({ dataset, partition }),
    }),

  runQuery: (request_: QueryRequest) =>
    request<QueryResponse>('/api/analytics/v1/query', {
      method: 'POST',
      body: JSON.stringify({ request: request_ }),
    }),

  explainQuery: (request_: QueryRequest) =>
    request<ExplainPlan>('/api/analytics/v1/query/explain', {
      method: 'POST',
      body: JSON.stringify({ request: request_ }),
    }),

  drilldown: (request_: QueryRequest, drillFilters: unknown[], limit = 1000) =>
    request<QueryResponse>('/api/analytics/v1/drilldown', {
      method: 'POST',
      body: JSON.stringify({ request: request_, drill_filters: drillFilters, limit }),
    }),

  listDataProducts: () => request<DataProduct[]>('/api/analytics/v1/data-products'),

  registerDataProduct: (product: DataProduct) =>
    request<DataProduct>('/api/analytics/v1/data-products', {
      method: 'POST',
      body: JSON.stringify(product),
    }),

  listJobs: () => request<JobRecord[]>('/api/analytics/v1/jobs'),

  getJob: (id: string) => request<JobRecord>(`/api/analytics/v1/jobs/${encodeURIComponent(id)}`),

  cancelJob: (id: string) =>
    request<{ id: string; status: string }>(
      `/api/analytics/v1/jobs/${encodeURIComponent(id)}/cancel`,
      { method: 'POST' },
    ),

  submitAsyncQuery: (request_: QueryRequest, submittedBy?: string) =>
    request<JobRecord>('/api/analytics/v1/jobs', {
      method: 'POST',
      body: JSON.stringify({ request: request_, submitted_by: submittedBy }),
    }),

  // ADR 0387 — tail the audit JSONL. `limit` is clamped
  // server-side to [1, 1000].
  // ADR 0388 — optional server-side filters. Passing any
  // of principal/action/since_ms narrows the window
  // before the `limit` trailing-slice is taken, so a
  // busy log with one dominant principal doesn't flush
  // smaller principals out of view.
  // ADR 0396 — `before_ms` is the backward cursor;
  // pass the previous response's `oldest_ms` to load
  // older entries.
  // ADR 0397 — `after_ms` is the forward cursor;
  // pass the previous response's `newest_ms` to
  // load newer entries.
  // ADR 0401 — `before` / `after` are opaque
  // base64url cursors (collision-safe across
  // entries sharing a millisecond). Prefer these
  // over the ms-only variants.
  auditTail: (
    limit = 100,
    filters: {
      principal?: string;
      /// ADR 0470 — comma-separated principal
      /// union. Preserves single-value
      /// `principal` for one-shot queries.
      principal_in?: string;
      /// ADR 0471 — symmetric negation.
      /// Excludes entries whose principal_id
      /// is in the listed set.
      principal_not_in?: string;
      action?: string;
      /// ADR 0468 — comma-separated action
      /// union (e.g. "spiffe_rejected,
      /// spiffe_suppressed"). Preserves
      /// single-value `action` for one-shot
      /// queries.
      action_in?: string;
      /// ADR 0469 — symmetric negation.
      /// Excludes entries whose action is
      /// in the listed set.
      action_not_in?: string;
      since_ms?: number;
      before_ms?: number;
      after_ms?: number;
      before?: string;
      after?: string;
      /// ADR 0420 — exact-match OU filter.
      /// Narrows to entries with
      /// principal_ou == ou. Entries without an
      /// OU (pre-ADR 0416) are excluded.
      ou?: string;
      /// ADR 0429 — prefix-match on
      /// principal_uri. Typical use:
      /// "spiffe://cluster.local/" to scope
      /// dashboards to a trust zone.
      uri_prefix?: string;
      /// ADR 0430 — comma-separated OU union
      /// ("analysts,ops"). Preserves ADR 0420's
      /// exact-match `ou` for OUs that legitimately
      /// contain commas.
      ou_in?: string;
      /// ADR 0431 — comma-separated URI prefix
      /// union for federation dashboards that
      /// accept multiple trust zones.
      uri_prefix_in?: string;
      /// ADR 0432 — comma-separated OU negation
      /// (exclude listed roles).
      ou_not_in?: string;
      /// ADR 0432 — comma-separated URI prefix
      /// negation (exclude listed zones).
      uri_prefix_not_in?: string;
      /// ADR 0433 — when true, all OU
      /// predicates (`ou`, `ou_in`,
      /// `ou_not_in`) use ASCII case-insensitive
      /// comparison. Default byte-exact.
      ou_case_insensitive?: boolean;
      /// ADR 0434 — when true, exclude entries
      /// whose `principal_ou` is absent.
      require_ou?: boolean;
      /// ADR 0434 — when true, exclude entries
      /// whose `principal_uri` is absent.
      require_uri?: boolean;
      /// ADR 0436 — exact-match URI filter.
      /// Avoids the trailing-slash footgun of
      /// `uri_prefix` for single-identity
      /// lookups.
      uri_eq?: string;
      /// ADR 0437 — exact-match URI negation.
      /// Excludes the one identity.
      uri_not_eq?: string;
      /// ADR 0438 — comma-separated union of
      /// exact-match URIs. Entry passes iff
      /// `principal_uri` is present and
      /// byte-equal to one of the listed values.
      uri_eq_in?: string;
      /// ADR 0439 — comma-separated union of
      /// exact-match URI negations. Excludes
      /// listed identities; absent-URI entries
      /// pass (absence-is-pass).
      uri_not_eq_in?: string;
      /// ADR 0443 — comma-separated union of
      /// OUs matched across the FULL
      /// `principal_ou_all` set. Entry passes
      /// iff ANY OU on the cert is in the
      /// listed values. Distinct from `ou_in`
      /// which matches only the FIRST OU.
      ou_any_in?: string;
      /// ADR 0444 — cross-OU negation.
      /// Excludes entries where ANY OU on the
      /// cert is in the listed values.
      /// Absent-OU entries pass.
      ou_any_not_in?: string;
      /// ADR 0448 — cross-SAN prefix union.
      /// Entry passes iff ANY SAN on the cert
      /// starts with ANY configured prefix.
      /// Distinct from `uri_prefix_in` (which
      /// only inspects `principal_uri`, the
      /// first SAN).
      uri_any_prefix_in?: string;
      /// ADR 0449 — cross-SAN exact-match
      /// union. Entry passes iff ANY SAN on
      /// the cert byte-equals ANY listed value.
      uri_any_eq_in?: string;
      /// ADR 0450 — cross-SAN prefix negation.
      /// Excludes entries where ANY SAN on
      /// the cert starts with ANY listed
      /// prefix. Absent-SAN entries pass.
      uri_any_prefix_not_in?: string;
      /// ADR 0451 — cross-SAN exact-match
      /// negation. Excludes entries where
      /// ANY SAN byte-equals ANY listed
      /// value. Absent-SAN entries pass.
      uri_any_eq_not_in?: string;
      /// ADR 0457 — filter SPIFFE
      /// rejection/suppression entries by the
      /// allow-list they faced. Entry passes
      /// iff its structured expected_prefixes
      /// (ADR 0456) contains ANY listed
      /// value byte-exactly.
      expected_prefix_in?: string;
      /// ADR 0458 — symmetric negation.
      /// Excludes entries whose allow-list
      /// contains ANY listed value.
      /// Non-SPIFFE entries pass.
      expected_prefix_not_in?: string;
      /// ADR 0466 — CSV of cancel_cause
      /// values (ADR 0359). Pulls all
      /// deadline-cancelled, client-aborted,
      /// admin-aborted queries without
      /// regexing detail.
      cancel_cause_in?: string;
      /// ADR 0467 — symmetric negation.
      /// Excludes entries whose
      /// cancel_cause is in the listed
      /// set. Non-cancellation entries pass.
      cancel_cause_not_in?: string;
    } = {},
  ) => {
    const params = new URLSearchParams();
    params.set('limit', String(Math.max(1, Math.min(1000, limit))));
    if (filters.principal) params.set('principal', filters.principal);
    if (filters.principal_in) params.set('principal_in', filters.principal_in);
    if (filters.principal_not_in) params.set('principal_not_in', filters.principal_not_in);
    if (filters.action) params.set('action', filters.action);
    if (filters.action_in) params.set('action_in', filters.action_in);
    if (filters.action_not_in) params.set('action_not_in', filters.action_not_in);
    if (filters.since_ms !== undefined) params.set('since_ms', String(filters.since_ms));
    if (filters.before_ms !== undefined) params.set('before_ms', String(filters.before_ms));
    if (filters.after_ms !== undefined) params.set('after_ms', String(filters.after_ms));
    if (filters.before) params.set('before', filters.before);
    if (filters.after) params.set('after', filters.after);
    if (filters.ou) params.set('ou', filters.ou);
    if (filters.uri_prefix) params.set('uri_prefix', filters.uri_prefix);
    if (filters.ou_in) params.set('ou_in', filters.ou_in);
    if (filters.uri_prefix_in) params.set('uri_prefix_in', filters.uri_prefix_in);
    if (filters.ou_not_in) params.set('ou_not_in', filters.ou_not_in);
    if (filters.uri_prefix_not_in) params.set('uri_prefix_not_in', filters.uri_prefix_not_in);
    if (filters.ou_case_insensitive) params.set('ou_case_insensitive', 'true');
    if (filters.require_ou) params.set('require_ou', 'true');
    if (filters.require_uri) params.set('require_uri', 'true');
    if (filters.uri_eq) params.set('uri_eq', filters.uri_eq);
    if (filters.uri_not_eq) params.set('uri_not_eq', filters.uri_not_eq);
    if (filters.uri_eq_in) params.set('uri_eq_in', filters.uri_eq_in);
    if (filters.uri_not_eq_in) params.set('uri_not_eq_in', filters.uri_not_eq_in);
    if (filters.ou_any_in) params.set('ou_any_in', filters.ou_any_in);
    if (filters.ou_any_not_in) params.set('ou_any_not_in', filters.ou_any_not_in);
    if (filters.uri_any_prefix_in) params.set('uri_any_prefix_in', filters.uri_any_prefix_in);
    if (filters.uri_any_eq_in) params.set('uri_any_eq_in', filters.uri_any_eq_in);
    if (filters.uri_any_prefix_not_in) params.set('uri_any_prefix_not_in', filters.uri_any_prefix_not_in);
    if (filters.uri_any_eq_not_in) params.set('uri_any_eq_not_in', filters.uri_any_eq_not_in);
    if (filters.expected_prefix_in) params.set('expected_prefix_in', filters.expected_prefix_in);
    if (filters.expected_prefix_not_in) params.set('expected_prefix_not_in', filters.expected_prefix_not_in);
    if (filters.cancel_cause_in) params.set('cancel_cause_in', filters.cancel_cause_in);
    if (filters.cancel_cause_not_in) params.set('cancel_cause_not_in', filters.cancel_cause_not_in);
    return request<AuditTailResponse>(`/api/analytics/v1/audit/tail?${params.toString()}`);
  },
};
