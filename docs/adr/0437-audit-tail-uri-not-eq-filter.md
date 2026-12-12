# ADR 0437 — `uri_not_eq` exact-match negation on `/audit/tail`

## Status

Accepted. Closes the "Exact-match negation"
follow-up from ADR 0436 §Scope.

## Context

ADR 0436 shipped `uri_eq` for strict single-
identity inclusion. The symmetric exclusion
(drop exactly this identity, keep everything
else) was deferred as a trivial symmetric
addition.

## Decision

Add one optional exact-match exclusion:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &uri_not_eq=spiffe://cluster.local/ns/db/sa/alice
```

- Excludes entries whose `principal_uri`
  byte-exactly equals the configured value.
- No-URI entries are NOT excluded (same
  absence-is-pass convention as ADR 0432
  negations).
- Composes with other filters as AND.

### Semantics parity

Mirrors the ADR 0432 `ou_not_in` / `uri_prefix_not_in`
convention:
- Negation excludes present-and-matching entries.
- Absent attributes pass.
- Byte-exact comparison (URIs case-sensitive
  per RFC 3986).

### Why not `uri_not_eq_in`?

Deferred — rare enough that operators can
chain multiple `uri_not_eq` + `uri_prefix_not_in`
calls to cover unions. A dedicated CSV union
negation (`uri_not_eq_in`) can land in a
future ADR if an operator reports needing it.

### TypeScript client

`api.auditTail(limit, { ..., uri_not_eq })`.

## Two integration tests

- `audit_tail_uri_not_eq_excludes_only_the_matching_identity`
  — two entries `/alice` + `/bob`;
  `uri_not_eq=/alice` returns only bob.
- `audit_tail_uri_not_eq_preserves_no_uri_entries`
  — bearer-only entry passes the negation
  (absence-is-pass witness).

57 audit_tail_endpoint tests pass (was 55).

## Scope

**In scope:**
- One new `AuditTailParams.uri_not_eq`.
- One new `AuditTailFilters.uri_not_eq`.
- One matcher branch.
- TS client filter addition.
- Two integration tests.

**Out of scope — explicit follow-ups:**
- **`uri_not_eq_in` CSV union negation.**
  Chaining multiple `uri_not_eq` + unions
  covers the pattern.
- **Case-insensitive URI match.** Rejected
  per RFC 3986.
- **`ou_eq` / `ou_not_eq`.** ADR 0420 shipped
  exact `ou=`; the `ou_not_in` CSV covers
  single-value negation via one-element list.
  No dedicated `ou_not_eq` needed.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 57 tests
  (was 55), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Operators can now compose
  (exact ∩ ¬exact) URI filters symmetrically
  — same patterns ADR 0432 shipped for
  prefixes + OUs.
