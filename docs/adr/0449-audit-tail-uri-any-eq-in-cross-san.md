# ADR 0449 — `uri_any_eq_in` cross-SAN exact-match union

## Status

Accepted. Closes the "`uri_any_eq_in`
cross-SAN exact-match union" follow-up from
ADR 0448 §Scope.

## Context

ADR 0448 shipped cross-SAN prefix matching
via `uri_any_prefix_in`. For single-identity
lookups across multi-SAN certs (e.g. "which
cert ever presented spiffe://x/sa/alice as
ANY SAN") operators had to approximate with
a prefix that happened to match only that
value — brittle, since `OU=alice` can
share a prefix with `OU=alice-admin`.

ADR 0448 §Scope flagged the symmetric exact-
match follow-up.

## Decision

Add one cross-SAN exact-match union filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &uri_any_eq_in=spiffe://x/sa/alice,spiffe://x/sa/bob
```

- Entry passes iff ANY SAN in
  `principal_sans` byte-exactly equals ANY
  configured value.
- Absent-SAN entries FAIL.
- URIs case-sensitive per RFC 3986.
- CSV trim + empty-set collapse mirror the
  rest of the filter family.
- Composes with other filters as AND.

### Cross-SAN filter family now covers exact + prefix

| Scope       | Positive          | Negative |
| ---         | ---               | --- |
| primary     | `uri_eq`/`uri_eq_in`/`uri_prefix`/`uri_prefix_in` | ADR 0437/0439/0432 |
| any SAN     | `uri_any_prefix_in` (0448), `uri_any_eq_in` (0449)  | (deferred — any-SAN negation) |

### Why no `uri_any_eq` single-value

Same reasoning as ADR 0448: covered by
`uri_any_eq_in=X` with one element.

### TypeScript client

`api.auditTail(limit, { ..., uri_any_eq_in })`.

## Three integration tests

- `audit_tail_uri_any_eq_in_matches_any_listed_san`
  — three-cert seed (alice=DNS+SPIFFE,
  bob=different SPIFFE, carol=SPIFFE primary);
  `uri_any_eq_in=alice,carol` returns alice
  (secondary match) and carol.
- `audit_tail_uri_any_eq_in_vs_uri_eq_in_shows_scope_difference`
  — comparative: `uri_eq_in=alice-SPIFFE`
  returns NONE (primary is DNS);
  `uri_any_eq_in=alice-SPIFFE` returns alice
  (scope witness).
- `audit_tail_uri_any_eq_in_excludes_no_san_entries`
  — no-SAN entry can't satisfy a positive
  cross-SAN exact filter.

73 audit_tail_endpoint tests pass (was 70).

## Scope

**In scope:**
- One new `AuditTailParams.uri_any_eq_in`.
- One new `AuditTailFilters.uri_any_eq_in`.
- CSV parse + filter.
- One matcher branch.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`uri_any_eq_not_in` / `uri_any_prefix_not_in`**
  cross-SAN negation pair. Same pattern as
  ADR 0432 / 0437 / 0439; a natural next ADR.
- **`uri_any_eq` single-value.** Covered.
- **Case-insensitive URI match.** Rejected
  per RFC 3986.
- **Trust-domain gate matching any SAN.**
  Policy-layer concern.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 73
  tests (was 70), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards can now ask "which audit
  entries ever presented workload X as ANY
  SAN" with a single filter call.
