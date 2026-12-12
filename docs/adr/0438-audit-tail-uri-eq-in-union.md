# ADR 0438 — `uri_eq_in` exact-match URI union on `/audit/tail`

## Status

Accepted. Closes the "`uri_eq_in` CSV union of
exact matches" follow-up from ADR 0436 §Scope.
Symmetric with ADR 0430 `ou_in` and ADR 0431
`uri_prefix_in`.

## Context

ADR 0436 shipped `uri_eq` for single-identity
exact-match. Operators building dashboards that
pivot across a small fixed set of workload
identities (e.g. "show me alice + bob + carol")
had two options:

- Chain multiple `/audit/tail?uri_eq=...` calls
  and merge client-side — loses ordering,
  cursoring, and the single-window guarantee.
- Use `uri_prefix_in` with trailing slashes —
  but that drifts from exact-match semantics
  the moment one SPIFFE ID is a byte-prefix of
  another (e.g. `alice` vs `alice-admin`).

The ADR 0436 §Scope flagged this gap:

> **`uri_eq_in` CSV union of exact matches.**
> Symmetric with ADR 0430 / 0431 union filters.
> Deferred until operators report needing it.

## Decision

Add one optional comma-separated exact-match
union filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &uri_eq_in=spiffe://cluster.local/ns/db/sa/alice,spiffe://cluster.local/ns/db/sa/bob
```

- Entry passes iff `principal_uri` is present
  AND byte-exactly equal to one of the listed
  values.
- Whitespace around CSV items is trimmed.
- Empty values are skipped.
- Empty-after-trim set behaves as unset (no-op).
- No-URI entries are EXCLUDED (symmetric with
  `uri_eq`).
- Composes with other filters as AND.

### Semantics parity

Mirrors ADR 0430 `ou_in` + ADR 0431
`uri_prefix_in`:
- CSV list → `Option<Vec<String>>`.
- Present-but-empty → None (no-op).
- Byte-exact match (URIs case-sensitive per
  RFC 3986).

### Why not merge into `uri_eq`?

`uri_eq` stays single-value for unambiguous
dashboard construction; `uri_eq_in` is the
union form. Same shape as `ou` + `ou_in`.

### TypeScript client

`api.auditTail(limit, { ..., uri_eq_in })`.

## Two integration tests

- `audit_tail_uri_eq_in_matches_only_listed_identities`
  — three entries (`alice`, `alice-admin`,
  `bob`); `uri_eq_in=alice,bob` returns
  `[alice, bob]` — drops `alice-admin` (would
  pass a naive prefix match).
- `audit_tail_uri_eq_in_excludes_entries_without_uri`
  — bearer-only entry can't satisfy exact
  union (symmetric with `uri_eq`).

59 audit_tail_endpoint tests pass (was 57).

## Scope

**In scope:**
- One new `AuditTailParams.uri_eq_in`.
- One new `AuditTailFilters.uri_eq_in`.
- CSV parse + filter.
- One matcher branch.
- TS client filter addition.
- Two integration tests.

**Out of scope — explicit follow-ups:**
- **`uri_not_eq_in` CSV union negation.**
  Chaining multiple `uri_not_eq` +
  `uri_prefix_not_in` covers the pattern;
  deferred.
- **Case-insensitive URI match.** Rejected
  per RFC 3986.
- **Hashing (BLAKE3) stored URI set for very
  large unions.** Current linear scan is fine
  for the dashboard use case; large
  allow-lists belong at the proxy/policy
  layer, not in audit tail.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 59 tests
  (was 57), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Operators now have complete OU + URI filter
  symmetry: single/union/negation × OU/URI,
  all composable as AND.
