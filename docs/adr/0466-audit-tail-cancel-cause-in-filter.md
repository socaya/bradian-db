# ADR 0466 — `cancel_cause_in` audit tail filter

## Status

Accepted.

## Context

ADR 0359 added `AuditEntry.cancel_cause` with
three attribution values: `admin`, `client`,
`deadline`. ADR 0422/0423 extended it with
`spiffe_mismatch`. Operators debugging
cancellations today have to grep
`cancel_cause` out of JSONL post-hoc — no
dedicated filter on `/audit/tail`.

Common dashboards:
- "all deadline-cancelled queries over the
  last hour" (SLO compliance debugging).
- "SPIFFE rejections vs client aborts side
  by side" (what's cancelling my traffic?).
- "admin-forced cancels only" (operator-
  action audit).

## Decision

Add one comma-separated membership filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &cancel_cause_in=deadline,client
```

- Entry passes iff its `cancel_cause` is
  present AND byte-exactly equal to one of
  the configured values.
- Entries without `cancel_cause` (every
  non-cancellation path like
  `execute_rows`, `session_open`) FAIL —
  positive filter requires a hit.
- CSV trim + empty-set collapse mirror the
  rest of the filter family.
- Composes with other filters as AND.

### Byte-exact comparison

Known values are a short closed set
(`admin`, `client`, `deadline`,
`spiffe_mismatch`); byte-exact match is
clearest. Case variations don't occur in
practice (the values are code-level
constants).

### No negation yet

`cancel_cause_not_in` is a natural
symmetric follow-up but rarely requested.
Deferred.

### TypeScript client

`api.auditTail(limit, { ..., cancel_cause_in })`.

## Three integration tests

- `audit_tail_cancel_cause_in_matches_listed_causes`
  — four-entry seed (deadline, client, admin,
  execute_rows no-cause);
  `cancel_cause_in=deadline,client` returns
  entries 1 and 2.
- `audit_tail_cancel_cause_in_excludes_entries_without_cancel_cause`
  — execute_rows (no `cancel_cause` field)
  can't satisfy the positive filter.
- `audit_tail_cancel_cause_in_single_value_works`
  — single-element CSV narrows to one cause.

88 audit_tail_endpoint tests pass (was 85).

## Scope

**In scope:**
- One new `AuditTailParams.cancel_cause_in`.
- One new `AuditTailFilters.cancel_cause_in`.
- CSV parse + filter.
- One matcher branch.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`cancel_cause_not_in` negation.**
  Natural symmetric form; deferred.
- **Grouping / aggregation.** Dashboards
  slice the result set themselves.
- **Per-cause Prometheus counter.** The
  ADR 0424 / 0459 / 0465 partitions
  already provide this for SPIFFE and
  bearer; a generic cancel-cause counter
  mirrors nothing specific — skip.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 88
  tests (was 85), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- SLO dashboards can now surface deadline-
  cancellations over a window with one tail
  call.
