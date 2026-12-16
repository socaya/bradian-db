# ADR 0469 — `action_not_in` audit tail negation

## Status

Accepted. Closes the "`action_not_in`
negation" follow-up from ADR 0468 §Scope.

## Context

ADR 0468 shipped positive `action_in`.
Operators building "noise filter"
dashboards — "show me everything that
WASN'T a session_open" — want direct
support instead of chaining other filters.

## Decision

Add one comma-separated negation filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &action_not_in=session_open,session_close
```

- EXCLUDES entries whose `action` is byte-
  exactly in the configured set.
- Every audit entry has an `action` field,
  so there's no absence-is-pass case —
  the filter either matches and excludes
  or doesn't match and keeps.
- CSV trim + empty-set collapse mirror the
  rest of the filter family.
- Composes with `action_in` as AND —
  together they express set difference.

### Composition: set difference

```
?action_in=spiffe_rejected,spiffe_suppressed
 &action_not_in=spiffe_suppressed
```

Entry passes iff `action ∈ {spiffe_rejected,
spiffe_suppressed}` AND `action ∉
{spiffe_suppressed}` → only
`spiffe_rejected`. Dashboards can express
arbitrary set differences without a
dedicated "difference" filter, same as the
ADR 0467 `cancel_cause` pair.

### TypeScript client

`api.auditTail(limit, { ..., action_not_in })`.

## Three integration tests

- `audit_tail_action_not_in_excludes_listed_actions`
  — four-action seed (execute_rows,
  spiffe_rejected, spiffe_suppressed,
  session_cancel);
  `not_in=spiffe_rejected,spiffe_suppressed`
  returns entries 1 and 4.
- `audit_tail_action_in_and_not_in_compose_as_set_difference`
  — `in={spiffe_rejected,spiffe_suppressed}`
  AND `not_in={spiffe_suppressed}` → only
  spiffe_rejected (set-difference witness).
- `audit_tail_action_not_in_single_value_works`
  — one-element CSV narrows.

97 audit_tail_endpoint tests pass (was 94).

## Scope

**In scope:**
- One new `AuditTailParams.action_not_in`.
- One new `AuditTailFilters.action_not_in`.
- CSV parse + filter.
- One matcher branch.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`action_not` single-value.** Covered
  by one-element CSV.
- **`action_prefix` / `action_prefix_in`.**
  Values are code-level constants; exact
  match is correct.
- **Case-insensitive match.** Same reason.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 97
  tests (was 94), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards can now express action
  inclusion, exclusion, and set-difference
  without regex or client-side merging.
