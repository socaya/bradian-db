# ADR 0433 — Case-insensitive OU matching

## Status

Accepted. Closes the "Case-insensitive OU
match" follow-up from ADR 0430 §Scope.

## Context

ADR 0420 / 0430 / 0432 shipped byte-exact OU
matching. LDAP-sourced OUs vary in case across
tools — `"Analysts"` from one source,
`"analysts"` from another, `"ANALYSTS"` from a
third. Operators had to normalize at ingest or
query each case separately.

ADR 0430 §Scope:

> **Mixed-case match.** Current semantics are
> byte-exact. OUs that round-trip through LDAP
> may vary in case; an opt-in
> `ou_in_case_insensitive=true` is a separate
> slice.

## Decision

Add one opt-in boolean param:

```
GET /api/analytics/v1/audit/tail
    ?limit=100
    &ou=analysts
    &ou_case_insensitive=true
```

- `false` (default): preserves the ADR 0420 /
  0430 / 0432 byte-exact behaviour.
- `true`: all three OU predicates (`ou`,
  `ou_in`, `ou_not_in`) use ASCII
  `eq_ignore_ascii_case` comparison.

Scoped to OU only — URIs are case-sensitive
per RFC 3986 and the ADR 0429 / 0431 prefix
filters stay byte-exact.

### Implementation

A closure captures the flag once per request;
all OU predicates call through it instead of
`==`:

```rust
let ou_eq = |a: &str, b: &str| {
    if self.ou_case_insensitive {
        a.eq_ignore_ascii_case(b)
    } else { a == b }
};
```

O(len) comparison either way — no measurable
overhead.

### ASCII only, not Unicode

`eq_ignore_ascii_case` covers the common
LDAP-OU case variations (US-ASCII role names).
Full Unicode case folding (locale-dependent,
Turkish dotless-i, etc.) is intentionally out
of scope — operators needing that should
normalise at ingest.

### TypeScript client

`api.auditTail(limit, { ..., ou_case_insensitive:
true })`. Client sends `"true"` string per
Rust's bool-param convention.

## Three integration tests

- `audit_tail_ou_case_insensitive_matches_both_cases`
  — `ou=analysts & ou_case_insensitive=true`
  matches `"Analysts"` and `"analysts"` but not
  `"Ops"`.
- `audit_tail_ou_case_sensitive_default_does_not_cross_cases`
  — default byte-exact witness.
- `audit_tail_ou_case_insensitive_applies_to_ou_in_and_not_in`
  — the flag threads through union + negation
  predicates too; `ou_in=analysts,Ops & ou_not_in=OPS`
  with CI → only the `ANALYSTS` entry.

48 audit_tail_endpoint tests pass (was 45).

## Scope

**In scope:**
- One optional `AuditTailParams.ou_case_insensitive`
  field.
- One `AuditTailFilters.ou_case_insensitive`
  flag.
- One closure wrapping OU comparisons.
- TS client filter addition.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Case-insensitive URI prefix.** URIs are
  case-sensitive by RFC 3986; operators who
  need normalisation should do it at ingest.
- **Full Unicode case folding.** Current
  impl uses `eq_ignore_ascii_case`. Non-ASCII
  role names need a richer Unicode library;
  deferred.
- **Separate `principal_id` case-insensitive
  flag.** ADR 0388's `principal` filter is
  still byte-exact; principal IDs are usually
  fixed across LDAP so the risk is lower.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 48 tests
  (was 45), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Operators running mixed-case LDAP sources
  can now opt into case-insensitive OU matching
  with one param.
