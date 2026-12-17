# ADR 0471 — `principal_not_in` audit tail negation

## Status

Accepted. Closes the "`principal_not_in`
negation" follow-up from ADR 0470 §Scope.

## Context

ADR 0470 shipped positive `principal_in`.
Operators building "everything except the
bootstrap-admin" dashboards (filter out
the noisy service account, see real user
activity) need the symmetric negation.

## Decision

Add one comma-separated negation filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &principal_not_in=bootstrap-admin,system
```

- EXCLUDES entries whose `principal_id` is
  byte-exactly in the configured set.
- Every audit entry has a `principal_id`
  field, so there's no absence-is-pass
  case.
- CSV trim + empty-set collapse mirror the
  rest of the filter family.
- Composes with `principal_in` as AND —
  together they express set difference.

### TypeScript client

`api.auditTail(limit, { ..., principal_not_in })`.

## Three integration tests

- `audit_tail_principal_not_in_excludes_listed_principals`
  — three-principal seed; `not_in=alice,bob`
  returns only carol.
- `audit_tail_principal_in_and_not_in_compose_as_set_difference`
  — `in={alice,bob,carol}` AND
  `not_in={bob}` → alice + carol (set-
  difference witness).
- `audit_tail_principal_not_in_single_value_works`
  — one-element CSV narrows.

103 audit_tail_endpoint tests pass (was 100).

## Scope

**In scope:**
- One new `AuditTailParams.principal_not_in`.
- One new `AuditTailFilters.principal_not_in`.
- CSV parse + filter.
- One matcher branch.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`principal_not` single-value.** Covered
  by one-element CSV.
- **`principal_prefix` / `principal_prefix_in`.**
  Rarer; defer until requested.
- **Case-insensitive match.** Byte-exact
  is the conservative default.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 103
  tests (was 100), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards can now express principal
  inclusion, exclusion, and set-difference
  without regex or client-side merging.
