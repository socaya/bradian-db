# ADR 0467 — `cancel_cause_not_in` audit tail negation

## Status

Accepted. Closes the "`cancel_cause_not_in`
negation" follow-up from ADR 0466 §Scope.

## Context

ADR 0466 shipped positive `cancel_cause_in`.
Operators building "everything that WASN'T
admin-cancelled" dashboards can now get a
dedicated filter instead of chaining
multiple `cancel_cause_in` against every
other value.

## Decision

Add one comma-separated negation filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &cancel_cause_not_in=admin
```

- EXCLUDES entries whose `cancel_cause` is
  present AND byte-exactly in the
  configured set.
- Entries with no `cancel_cause` (every
  non-cancellation path) PASS
  (absence-is-pass; matches ADR
  0432/0437/0439/0444/0450/0458 pattern).
- CSV trim + empty-set collapse mirror the
  rest of the filter family.
- Composes with `cancel_cause_in` as AND.

### Composition example

```
?cancel_cause_in=deadline,client
 &cancel_cause_not_in=client
```

Entry passes iff `cancel_cause ∈ {deadline,
client}` AND `cancel_cause ∉ {client}` →
only `deadline`. Dashboards can express
arbitrary set differences without a
dedicated "difference" filter.

### TypeScript client

`api.auditTail(limit, { ..., cancel_cause_not_in })`.

## Three integration tests

- `audit_tail_cancel_cause_not_in_excludes_listed_causes`
  — three-cancel seed (deadline, client,
  admin); `not_in=deadline,admin` returns
  only client.
- `audit_tail_cancel_cause_not_in_preserves_non_cancellation_entries`
  — execute_rows (no cancel_cause) passes
  the negation (absence-is-pass witness).
- `audit_tail_cancel_cause_in_and_not_in_compose_as_and`
  — `in={deadline,client}` AND
  `not_in={client}` → only deadline
  (composition witness).

91 audit_tail_endpoint tests pass (was 88).

## Scope

**In scope:**
- One new `AuditTailParams.cancel_cause_not_in`.
- One new `AuditTailFilters.cancel_cause_not_in`.
- CSV parse + filter.
- One matcher branch.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`cancel_cause` single-value positive
  / negative.** Covered by one-element CSV.
- **Case-insensitive match.** Values are
  code-level constants; byte-exact match
  is correct.
- **cancel_cause_regex.** YAGNI.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 91
  tests (was 88), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards can now express cancel_cause
  inclusion, exclusion, and set-difference
  without regex.
