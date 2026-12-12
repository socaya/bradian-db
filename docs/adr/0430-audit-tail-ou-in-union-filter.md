# ADR 0430 — `ou_in` CSV union filter on `/audit/tail`

## Status

Accepted. Closes the "Multiple OU values"
follow-up from ADR 0420 §Scope.

## Context

ADR 0420 shipped `ou=analysts` for exact-match
OU filtering. §Scope flagged:

> **Multiple OU values.** `ou=analysts,ops`
> union would need a comma-split in the
> handler. Current single-value is enough for
> most dashboards.

A persistent concern blocked the naive fix:
RFC 4514 OUs CAN legitimately contain literal
commas (via `\,` escape), and ADR 0413's
`unescape_dn_value` turns `OU=Ops\, SRE` into
the audit entry `principal_ou = "Ops, SRE"`.
Splitting the `ou=` param on commas would
silently break exact-match for those operators.

## Decision

Add a NEW param `ou_in` that takes CSV; keep
`ou` as exact-match.

- `ou=Ops%2C%20SRE` → exact-match
  `principal_ou == "Ops, SRE"`.
- `ou_in=analysts,ops` → union:
  `principal_ou ∈ {"analysts", "ops"}`.
- Both can be specified; they combine as AND
  (though the overlap is narrow — exact value
  must be in the set AND equal to the `ou`
  value, i.e. the exact value).

### Parse behaviour

`ou_in` CSV is split on `,`, each value is
`trim()`'d, empty values dropped. Empty list
after processing is treated as "no filter"
(same as omitting the param). Matches
behaviour of other list params in the codebase.

### No-URI / no-OU entries excluded

Same as ADR 0420's `ou`: entries without a
`principal_ou` can't satisfy an in-set
predicate.

### TypeScript client

`api.auditTail(limit, { ..., ou_in })` accepts
the same CSV string.

## Four integration tests

- `audit_tail_ou_in_union_filter_matches_multiple_values`
  — `ou_in=analysts,ops` returns both members
  of the union; `sre` + no-OU excluded.
- `audit_tail_ou_in_trims_whitespace_and_drops_empty_values`
  — `ou_in="  analysts ,, ops "` → still
  returns both; empty tokens skipped.
- `audit_tail_ou_in_excludes_entries_without_ou`
  — no-OU entry can't satisfy the predicate.
- `audit_tail_ou_exact_match_preserves_literal_comma`
  — ADR 0420 witness: `ou=Ops%2C%20SRE`
  matches `principal_ou="Ops, SRE"` exactly
  (comma NOT treated as a separator).

39 audit_tail_endpoint tests pass (was 35).

## Scope

**In scope:**
- One new `AuditTailParams.ou_in` field.
- One new `AuditTailFilters.ou_in` (pre-split
  `Vec<String>`).
- One matcher branch.
- TS client filter addition.
- Four integration tests.

**Out of scope — explicit follow-ups:**
- **Negation (`ou_not_in=...`).** Dashboards
  might want "everyone except admins".
  Deferred — current OR/AND coverage is
  sufficient for most investigation.
- **Mixed-case match.** Current semantics are
  byte-exact. OUs that round-trip through LDAP
  may vary in case; an opt-in
  `ou_in_case_insensitive=true` is a separate
  slice.
- **Multiple URI prefixes union** (ADR 0429
  §Scope) — symmetric item, still deferred.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 39 tests
  (was 35), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards can now filter the audit tail by
  a set of OUs without losing the ability to
  match OUs that legitimately contain commas.
