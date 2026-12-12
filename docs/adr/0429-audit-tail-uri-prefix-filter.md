# ADR 0429 — Filter `/audit/tail` by URI prefix

## Status

Accepted. Closes the "Filter by URI / SPIFFE
prefix" follow-up from ADR 0420 §Scope.

## Context

ADR 0420 shipped OU-based filtering on the
audit tail. SPIFFE-aware dashboards also want
to narrow by trust zone — e.g. show only
`spiffe://cluster.local/` entries, dropping
external-workload identities that ADR 0418
fail-soft let through.

ADR 0420 §Scope:

> **Filter by URI / SPIFFE pattern.** A
> dashboard might want
> `uri_prefix=spiffe://cluster.local/` to drop
> external workloads.

## Decision

Add one optional query param + filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    ...
    &uri_prefix=spiffe://cluster.local/
```

Semantics:
- Matches entries whose `principal_uri` starts
  with the configured value.
- Entries without a URI (pre-ADR 0416 / bearer-
  only / fail-soft-dropped) are excluded.
- Combines with other filters as AND.

### Prefix, not exact

- `spiffe://cluster.local/` narrows to the
  whole trust zone.
- `spiffe://cluster.local/ns/db/` narrows
  further to a namespace.
- `spiffe://cluster.local/ns/db/sa/alice`
  matches only exact matches via trailing
  slash discipline (callers who want exact
  can include the full workload ID).

Prefix matching matches the ADR 0418 /
0422 gate semantics so dashboards can mirror
the trust-domain config.

### TypeScript client

`api.auditTail(limit, { ..., uri_prefix })`
accepts the same filter. URL-encoded by the
client's `URLSearchParams`.

## Three integration tests

- `audit_tail_uri_prefix_filter_narrows_to_trust_zone`
  — mixed cluster.local + other.example +
  no-URI entries; prefix narrows to the two
  cluster.local matches.
- `audit_tail_uri_prefix_filter_excludes_entries_without_uri`
  — no-URI entry can't satisfy an existence-
  qualified predicate.
- `audit_tail_uri_prefix_filter_combines_with_ou_filter`
  — `uri_prefix` AND `ou` narrows to the
  intersection.

35 audit_tail_endpoint tests pass (was 32).

## Scope

**In scope:**
- One new `AuditTailParams.uri_prefix` field.
- One matcher branch.
- One handler plumb-through.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Multiple URI prefixes (union).** Operators
  running multi-zone federations might want
  `uri_prefix=spiffe://cluster.local/,spiffe://peer.cluster/`.
  Current single-value is enough for most
  deployments.
- **Suffix / glob matching.** Exact prefix
  only; `*evil*` substring match or
  `/sa/alice$` suffix is a separate design.
- **URI-equality filter.** For exact match
  operators can pass the full workload ID as
  the prefix (with trailing slash
  discipline). A dedicated `uri_eq` would
  avoid trailing-slash footguns; deferred
  until an operator reports needing it.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 35 tests
  (was 32), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards running SPIFFE deployments can now
  narrow audit views to their trust zone with
  the same prefix string they use in the ADR
  0418 trust-domain gate config.
