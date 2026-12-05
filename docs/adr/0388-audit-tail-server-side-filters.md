# ADR 0388 — Server-side filters on `/audit/tail`

## Status

Accepted. First follow-up explicitly carved out of
ADR 0387 §Scope ("Out of scope: server-side filters
by action / principal / time range").

## Context

ADR 0387 shipped `GET /api/analytics/v1/audit/tail?limit=N`
with client-side filtering only: the server returns
the last N raw entries and the Studio renders them.
That has a well-known failure mode — on a busy
server, the last 100 entries may all be one
dominant principal, flushing smaller principals
out of the window before the UI ever sees them. The
operator has no way to say "show me the last 100
audit rows FROM alice" without scrolling through
raw JSONL.

## Decision

Extend `AuditTailParams` with three optional
filters that apply BEFORE the trailing-`limit`
slice:

```
GET /api/analytics/v1/audit/tail
    ?limit=N                         (default 100, clamped [1, 1000])
    &principal=<id>                  (exact match on AuditEntry.principal_id)
    &action=<name>                   (exact match on AuditEntry.action)
    &since_ms=<unix_ms>              (keep entries with timestamp_ms >= since_ms)
```

Multiple filters are AND'd. An entry is kept iff it
matches every supplied filter. The `limit` then
returns the last N MATCHING entries, newest-last.

### Algorithm

`tail_audit` now parses each JSONL line into an
`AuditEntry` first, drops entries that fail
`filters.matches(&entry)`, and keeps the trailing
`limit` passing entries in a `VecDeque<AuditEntry>`.
Memory stays O(limit × entry size); parse cost
stays O(file size) as in ADR 0387. Malformed lines
still increment `parse_errors` and are skipped —
they're neither counted as matches nor as drops.

### No filter = unchanged behaviour

Omitting all filters falls back to the ADR 0387
semantics exactly: last N entries, in file order.
Existing clients (the Studio's current
`auditTail(100)` call) are byte-for-byte
unaffected.

### UI client

`api.auditTail(limit, { principal?, action?, since_ms? })`
accepts an optional filters object. The Security
page (ADR 0387) keeps its filter-less call for now —
pushing filter chips into the UI is a dedicated
later slice.

## Scope

**In scope:**
- `AuditTailParams.principal / .action / .since_ms`.
- `AuditTailFilters.matches(&AuditEntry) -> bool`.
- `tail_audit` parses before filtering before
  bounding (was: bound raw lines, parse at
  serialize time).
- `api.auditTail` second-argument `filters` object.
- 5 new backend integration tests: principal
  filter, action filter, since_ms filter, combined
  AND filter, and `limit` applies AFTER filtering.

**Out of scope:**
- **UI filter controls.** The Studio still polls
  unfiltered; chip-based filters in the Security
  page header are a separate UI slice.
- **Substring / regex matching.** Filters are exact
  matches (and `>=` for `since_ms`). Any
  fuzzy-matching layer belongs in a search endpoint,
  not a tail endpoint.
- **Multi-value principal/action** (e.g. OR'd
  lists). One value per parameter today — add a
  `principals=a,b,c` form only when a caller asks.
- **Pagination / cursor.** Still deferred to the
  same follow-up listed in ADR 0387 §Scope. Filter
  + tail stacks naturally with a later cursor.

## Consequences

- Operators can now answer "show me the last 100
  errors from alice in the last hour" with one
  URL instead of pulling the raw JSONL and running
  `jq`.
- Backend API surface grows by three optional
  query-string parameters — no breaking change.
- `AuditTailResponse` shape is unchanged (`entries
  + parse_errors`).
- Workspace green under `cargo clippy --workspace
  --all-targets --locked -- -D warnings`; 10 tail
  tests pass (5 ADR 0387 + 5 ADR 0388); UI
  typecheck passes.
