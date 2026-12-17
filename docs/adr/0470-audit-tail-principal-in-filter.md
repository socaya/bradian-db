# ADR 0470 — `principal_in` CSV multi-value principal filter

## Status

Accepted.

## Context

ADR 0388 added exact-match `principal` to
`/audit/tail`. Dashboards tracking a short
list of identities ("all analysts in the
finance team") had to issue multiple tail
calls and merge client-side.

## Decision

Add one comma-separated membership filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &principal_in=alice,bob,carol
```

- Entry passes iff its `principal_id` is
  byte-exactly in the configured set.
- CSV trim + empty-set collapse mirror the
  rest of the filter family.
- Composes with other filters as AND
  (including the ADR 0388 exact-match
  `principal`).

### Why keep exact-match `principal` too

Same reasoning as ADR 0468 kept exact-match
`action`: backward-compat for every
existing dashboard, and the two compose as
intersection — useful (narrow further) or
harmless (contradictory → empty).

### No negation yet

`principal_not_in` is a natural symmetric
form; deferred one ADR.

### TypeScript client

`api.auditTail(limit, { ..., principal_in })`.

## Three integration tests

- `audit_tail_principal_in_matches_union`
  — four-principal seed (alice, bob, carol,
  dave); `principal_in=alice,carol`
  returns entries 1 and 3.
- `audit_tail_principal_in_single_value_works`
  — one-element CSV narrows.
- `audit_tail_principal_in_composes_with_exact_principal`
  — `principal=alice & principal_in=bob` →
  empty (AND composition witness).

100 audit_tail_endpoint tests pass (was 97).

## Scope

**In scope:**
- One new `AuditTailParams.principal_in`.
- One new `AuditTailFilters.principal_in`.
- CSV parse + filter.
- One matcher branch.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`principal_not_in` negation.** Natural
  symmetric form; deferred.
- **`principal_prefix_in`.** Values vary
  across deployments (OIDC sub, SPIFFE
  workload ID, bootstrap CN); a prefix
  filter would be useful but rarer; defer
  until an operator reports needing it.
- **Case-insensitive match.** Deployments
  can enforce case consistency at
  principal issuance; byte-exact is the
  conservative default.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 100
  tests (was 97), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards can now pull activity for a
  short list of identities in one call
  without client-side merging.
