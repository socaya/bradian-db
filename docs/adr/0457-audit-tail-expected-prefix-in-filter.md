# ADR 0457 — `expected_prefix_in` audit tail filter

## Status

Accepted. Closes the "audit tail filter on
`expected_prefixes`" follow-up from ADR 0456
§Scope.

## Context

ADR 0456 added the structured
`expected_prefixes` audit field, but the
audit tail endpoint had no way to filter on
it. Operators building SIEM dashboards
("show all rejections where cluster-b was in
the allow-list") had two choices:
- Tail everything and filter client-side.
- Regex the `detail` string server-side via
  a non-existent filter.

The ADR 0456 §Scope flagged the dedicated
filter as the natural follow-up.

## Decision

Add one comma-separated membership filter:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &expected_prefix_in=spiffe://cluster-b.local/,spiffe://cluster-c.local/
```

- Entry passes iff its structured
  `expected_prefixes` (ADR 0456) contains
  ANY configured value byte-exactly.
- Entries without `expected_prefixes`
  (every non-SPIFFE path) FAIL — positive
  filter requires a hit.
- CSV trim + empty-set collapse mirror the
  rest of the filter family.
- Composes with other filters as AND.

### Byte-exact, not prefix-vs-prefix

`expected_prefixes` entries are already
`"spiffe://<trust>/"` strings; the filter
compares those strings byte-exactly. An
operator pasting a trust zone WITHOUT the
`spiffe://` prefix won't match — unambiguous
and symmetric with `uri_eq_in`.

### No negation form yet

The `expected_prefix_not_in` symmetric
negation is deferred. Operators asking
"rejections that did NOT consider
cluster-b" is rarer than the positive
form; one ADR at a time.

### TypeScript client

`api.auditTail(limit, { ..., expected_prefix_in })`.

## Three integration tests

- `audit_tail_expected_prefix_in_matches_entries_with_listed_zone`
  — three-entry seed (reject with
  cluster-a+b allow-list, reject with
  cluster-c only, execute_rows);
  `expected_prefix_in=cluster-b` returns
  only the first entry.
- `audit_tail_expected_prefix_in_csv_union_matches_either`
  — three single-prefix entries; CSV union
  `cluster-a,cluster-b` returns both
  matching entries.
- `audit_tail_expected_prefix_in_excludes_non_spiffe_paths`
  — execute_rows entry can't satisfy the
  filter (positive filter requires a hit;
  non-SPIFFE paths have no
  expected_prefixes).

82 audit_tail_endpoint tests pass (was 79).

## Scope

**In scope:**
- One new `AuditTailParams.expected_prefix_in`.
- One new `AuditTailFilters.expected_prefix_in`.
- CSV parse + filter.
- One matcher branch.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`expected_prefix_not_in` negation.**
  Natural symmetric form; deferred one
  ADR.
- **Prefix-rather-than-exact match.**
  Trust-zone strings are self-describing
  (full prefix); prefix-of-prefix matching
  rarely useful.
- **Prometheus label by expected prefix.**
  Cardinality (same deferral as ADR 0424).

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 82
  tests (was 79), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- SIEM dashboards can filter by allow-listed
  zone with a single tail call — no
  post-processing, no regex.
