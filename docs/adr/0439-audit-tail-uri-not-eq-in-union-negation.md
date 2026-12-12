# ADR 0439 — `uri_not_eq_in` exact-match URI union negation on `/audit/tail`

## Status

Accepted. Closes the "`uri_not_eq_in` CSV
union negation" follow-up from ADR 0438 §Scope.
Completes the full OU + URI filter symmetry
matrix: single/union × positive/negative × OU/URI.

## Context

With ADR 0438 the audit tail could positively
intersect `uri_eq_in=alice,bob,carol`. The
symmetric negation ("everyone EXCEPT alice,
bob, and carol") could be approximated by
chaining multiple `uri_not_eq` query
parameters — but the HTTP query layer resolves
repeated keys by last-wins in our handler, so
operators would silently keep only the final
one.

ADR 0438 §Scope deferred the CSV negation:

> **`uri_not_eq_in` CSV union negation.**
> Chaining multiple `uri_not_eq` +
> `uri_prefix_not_in` covers the pattern;
> deferred.

An operator asked for it to drop a short list
of service accounts from a broad dashboard
without needing to switch to URI prefixes.

## Decision

Add one optional comma-separated exact-match
negation union:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &uri_not_eq_in=spiffe://cluster.local/ns/db/sa/alice,spiffe://cluster.local/ns/db/sa/bob
```

- EXCLUDES entries whose `principal_uri` is
  byte-exactly equal to one of the listed
  values.
- Whitespace around CSV items is trimmed.
- Empty values skipped.
- Empty-after-trim set → None (no-op).
- No-URI entries are NOT excluded (absence-
  is-pass, matching ADR 0432 / 0437 negations).
- Composes with other filters as AND.

### Semantics parity

Mirrors ADR 0432 `ou_not_in` / `uri_prefix_not_in`
+ ADR 0437 `uri_not_eq`:
- CSV list → `Option<Vec<String>>`.
- Present-but-empty → None (no-op).
- Byte-exact match (URIs case-sensitive per
  RFC 3986).
- Absence-is-pass.

### Filter symmetry now complete

|           | single      | union            |
| ---       | ---         | ---              |
| positive OU   | `ou`     | `ou_in`          |
| positive URI  | `uri_eq` | `uri_eq_in`      |
| negative OU   | (chain)  | `ou_not_in`      |
| negative URI  | `uri_not_eq` | `uri_not_eq_in` |

Plus prefix: `uri_prefix`, `uri_prefix_in`,
`uri_prefix_not_in`. All composable as AND.

### TypeScript client

`api.auditTail(limit, { ..., uri_not_eq_in })`.

## Two integration tests

- `audit_tail_uri_not_eq_in_excludes_listed_identities`
  — three identities (alice, bob, carol);
  `uri_not_eq_in=alice,bob` returns `[carol]`.
- `audit_tail_uri_not_eq_in_preserves_no_uri_entries`
  — bearer-only entry passes alongside carol
  (absence-is-pass witness).

61 audit_tail_endpoint tests pass (was 59).

## Scope

**In scope:**
- One new `AuditTailParams.uri_not_eq_in`.
- One new `AuditTailFilters.uri_not_eq_in`.
- CSV parse + filter.
- One matcher branch.
- TS client filter addition.
- Two integration tests.

**Out of scope — explicit follow-ups:**
- **`ou_not_eq` single-value negation.**
  `ou_not_in` with one element already covers
  single-value OU negation.
- **Prefix negation CSV already shipped** as
  `uri_prefix_not_in` (ADR 0432).
- **Case-insensitive URI match.** Rejected
  per RFC 3986.
- **Large allow-list set hashing (BLAKE3 /
  bloom).** Current linear scan is fine for
  dashboard-sized sets; large allow-lists
  belong at the proxy/policy layer, not in
  audit tail.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 61 tests
  (was 59), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Audit tail filter matrix is now fully
  symmetric: operators can express any
  combination of positive/negative × single/
  union × OU/URI(exact|prefix) with a single
  `/audit/tail` call.
