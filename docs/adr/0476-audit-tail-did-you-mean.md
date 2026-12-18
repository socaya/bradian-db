# ADR 0476 — Did-you-mean suggestions on `/audit/tail` unknown-field 400

## Status

Accepted. Closes the "did-you-mean
suggestions" follow-up from ADR 0473 §Scope.

## Context

ADR 0472 rejected unknown query params
with 400. ADR 0473 wrapped the 400 body in
typed JSON. Operators mistyping a filter
name saw:

```
invalid query string: unknown field `princpal`,
expected one of `limit`, `principal`, `principal_in`, ...
```

The expected list is the full 31-field set
— useful but noisy. A targeted "did you
mean `principal`?" hint lets operators fix
the typo at a glance.

## Decision

Extend `TypedQuery<T>::from_request_parts`
to parse the serde error message and
compute a Levenshtein-distance did-you-mean
suggestion against the "expected one of"
list serde already prints.

```rust
let raw = err.to_string();
let message = match suggest_field_hint(&raw) {
    Some(hint) => format!("invalid query string: {raw} (did you mean `{hint}`?)"),
    None => format!("invalid query string: {raw}"),
};
```

Three small helpers:

- `suggest_field_hint(err)` — parses the
  error, extracts the unknown field +
  expected list, returns the nearest
  candidate with case-insensitive edit
  distance ≤ 2.
- `backtick_after` / `after` — minimal
  string scanners; no regex dep.
- `levenshtein(a, b)` — classic
  O(|a|·|b|) DP; fields are short (≤ 32
  chars), allocation is bounded.

### Why parse the error string

Serde doesn't expose structured
`unknown-field` metadata. Hardcoding the
field list would duplicate `AuditTailParams`
and require maintenance on every new
filter. Parsing the error keeps the
expected list as the single source of
truth.

### Why distance ≤ 2

Covers the common typo classes:
- Transposition (`princpal` ↔ `principal`,
  distance 1).
- Missing letter (`princpl` ↔ `principal`,
  distance 2).
- Extra letter (`princcipal` ↔ `principal`,
  distance 1).
- Substitution (`pricipal` ↔ `principal`,
  distance 1).

Distance 3+ usually means the operator
typed a different word entirely — hinting
would be more confusing than silent.

### Case-insensitive

`PRINCIPAL` typed in uppercase gets a
`principal` hint. The actual field names
stay lowercase.

### No external dep

Levenshtein in ~15 lines of Rust; no
need to pull `strsim` for one call site.

## Three integration tests

- `audit_tail_unknown_param_400_body_carries_did_you_mean_hint`
  — `?princpal=alice` → 400 body contains
  "did you mean `principal`?".
- `audit_tail_unknown_param_hint_prefers_closest_match`
  — `?ou_n=analysts` → hint is `ou_in` or
  `ou` (both within distance 2, both
  valid picks).
- `audit_tail_unknown_param_no_hint_when_nothing_close`
  — `?xyzzy=foo` → no "did you mean" in
  the message (no field is close enough).

115 audit_tail_endpoint tests pass (was 112).

## Scope

**In scope:**
- Three helpers in `routes.rs`:
  `suggest_field_hint`, `backtick_after` /
  `after`, `levenshtein`.
- `TypedQuery` wraps the hint into the
  typed 400 message.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Hint for malformed field values**
  (e.g. `?limit=notanumber`). The serde
  error names the type mismatch; a
  value-did-you-mean rarely helps.
- **Multi-hint** ("did you mean `ou_in`,
  `ou_not_in`, or `ou_any_in`?"). Current
  impl picks the lowest-distance single
  candidate; adding more candidates
  adds noise.
- **Pull `strsim` crate.** Levenshtein is
  15 lines; no third-party dep for one
  call site.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 115
  tests (was 112), all passing.
- `cargo test --workspace --locked`
  remains green; clippy clean; UI
  typecheck + 12 vitest tests pass.
- Dashboard authors mistyping a filter name
  now see the suggested fix inline in the
  400 body.
