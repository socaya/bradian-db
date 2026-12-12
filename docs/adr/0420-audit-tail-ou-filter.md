# ADR 0420 — Filter `/audit/tail` by OU

## Status

Accepted. Closes the "Filter-by-OU on audit tail"
follow-up from ADR 0419 §Scope.

## Context

ADR 0419 shipped OU display in the Studio
Security page's audit table. Dashboards keyed on
`OU=analysts` could render the role but couldn't
NARROW the view to that role server-side — the
ADR 0388 filter config took `principal` /
`action` / `since_ms` and the ADR 0396/0397
cursor params, but no OU.

For a per-role incident review, operators had to
pull all entries and client-filter. On a busy
log that's needlessly expensive.

## Decision

Add one optional query param + filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &principal=...
    &action=...
    &since_ms=...
    &before_ms=... &after_ms=...
    &before=...     &after=...
    &ou=...          (ADR 0420, NEW)
```

Semantics:
- `ou=analysts` matches entries whose
  `principal_ou == Some("analysts")`.
- Entries without an OU (pre-ADR 0416 / Raw-
  format / bearer-only requests) are excluded —
  they can't satisfy an exact-match predicate.
- Combines with other filters as AND.

### TypeScript client

`api.auditTail(limit, { ..., ou })` accepts the
same filter. Studio pages that want role-scoped
dashboards wire it directly.

## Three integration tests

Added to `crates/bradian-serving/tests/audit_tail_endpoint.rs`:

- `audit_tail_ou_filter_narrows_to_just_that_role`
  — 4 entries (2 analysts + 1 ops + 1 no-OU) +
  `ou=analysts` → 2 entries.
- `audit_tail_ou_filter_excludes_entries_without_ou`
  — no-OU entry excluded by `ou=analysts`.
- `audit_tail_ou_filter_combines_with_principal_filter`
  — `principal=alice & ou=analysts` narrows to
  one entry.

32 audit_tail_endpoint tests pass (was 29).

## Scope

**In scope:**
- One new `AuditTailParams.ou` field.
- One new `AuditTailFilters.ou` field +
  matcher branch.
- One handler plumb-through.
- TS client gains `filters.ou`.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Filter by URI / SPIFFE pattern.** A
  dashboard might want
  `uri_prefix=spiffe://cluster.local/` to drop
  external workloads. Deferred until operators
  report wanting it — the SPIFFE trust-domain
  allow-list (ADR 0418) already suppresses
  mismatched URIs, and operators can post-
  filter.
- **Multiple OU values.** `ou=analysts,ops`
  union would need a comma-split in the
  handler. Current single-value is enough for
  most dashboards.
- **Fuzzy / glob matching.** Exact match only
  today; `analyst*` wildcard is a separate
  design.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 32 tests
  (was 29), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass; bundle
  unchanged (type-only addition).
- Operators running Istio / nginx deployments
  can now narrow audit views by role at the
  server without paging through unrelated
  roles.
