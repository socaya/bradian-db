# ADR 0436 — `uri_eq` exact-match filter on `/audit/tail`

## Status

Accepted. Closes the "URI-equality filter"
follow-up from ADR 0429 §Scope.

## Context

ADR 0429 shipped `uri_prefix` as the only
URI-based filter. For single-identity lookups,
callers had to pass the full workload ID with a
trailing slash to avoid matching lexically-
longer siblings — e.g.
`uri_prefix=spiffe://cluster.local/ns/db/sa/alice`
would ALSO match `.../alice-admin`. The ADR 0429
§Scope flagged this as a footgun:

> **URI-equality filter.** For exact match
> operators can pass the full workload ID as
> the prefix (with trailing slash discipline).
> A dedicated `uri_eq` would avoid trailing-
> slash footguns; deferred until an operator
> reports needing it.

## Decision

Add one optional exact-match filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &uri_eq=spiffe://cluster.local/ns/db/sa/alice
```

- Matches entries whose `principal_uri` is
  byte-exactly equal to the configured value.
- No-URI entries excluded.
- Composes with other filters as AND.

### Not case-insensitive

URIs are case-sensitive per RFC 3986. The ADR
0433 `ou_case_insensitive` flag doesn't apply
to URIs; `uri_eq` matches byte-exactly.

### Semantics vs `uri_prefix`

`uri_prefix=A` matches any entry starting with
`A`; `uri_eq=A` matches only entries that are
EXACTLY `A`. The two compose:

```
?uri_prefix=spiffe://cluster.local/&uri_eq=spiffe://cluster.local/ns/db/sa/alice
```

→ `uri_eq` is the strict filter; `uri_prefix`
degenerates to a no-op since any match already
satisfies it.

### TypeScript client

`api.auditTail(limit, { ..., uri_eq })`.

## Three integration tests

- `audit_tail_uri_eq_matches_only_exact_identity`
  — `/alice` + `/alice-admin` + `/bob` entries;
  `uri_eq=/alice` returns only the alice entry.
- `audit_tail_uri_eq_vs_uri_prefix_shows_the_footgun`
  — comparative: `uri_prefix=/alice` (no
  trailing slash) matches `/alice` AND
  `/alice-admin`; `uri_eq` matches exactly one.
  Explicit footgun witness.
- `audit_tail_uri_eq_excludes_entries_without_uri`
  — no-URI entries can't satisfy exact match.

55 audit_tail_endpoint tests pass (was 52).

## Scope

**In scope:**
- One new `AuditTailParams.uri_eq` field.
- One new `AuditTailFilters.uri_eq`.
- One matcher branch.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`uri_eq_in` CSV union of exact matches.**
  Symmetric with ADR 0430 / 0431 union
  filters. Deferred until operators report
  needing it; `uri_prefix_in` with carefully-
  terminated values + `uri_eq` covers most
  patterns.
- **Case-insensitive URI match.** Rejected —
  URIs are case-sensitive per RFC 3986.
  Operators needing normalisation should do
  it at ingest.
- **Exact-match negation (`uri_not_eq`).**
  Symmetric with the ADR 0432 negation
  pattern; deferred.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 55 tests
  (was 52), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards investigating a single workload
  identity can now use `uri_eq` without the
  trailing-slash discipline needed under
  `uri_prefix`.
