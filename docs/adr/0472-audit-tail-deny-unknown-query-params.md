# ADR 0472 — Reject unknown query params on `/audit/tail` with 400

## Status

Accepted.

## Context

`/audit/tail` has grown to 31+ optional
filter params across ADRs 0387–0471. Serde's
default behaviour is to silently ignore
unknown fields — which means
`?princpal=alice` (typo for `principal`)
deserializes to default params and returns
the unfiltered tail. Operators chasing a
dashboard bug won't see the typo; they'll
see "too many entries" and chase ghosts.

## Decision

Add `#[serde(deny_unknown_fields)]` to
`AuditTailParams`:

```rust
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditTailParams { ... }
```

Effect:
- Known params (31+ of them) deserialize
  byte-for-byte as before.
- Unknown params → axum's `Query` extractor
  returns `400 Bad Request` with a plain-
  text body naming the offending field
  (e.g. `Failed to deserialize query
  string: unknown field \`princpal\``).
- Zero-param request still passes (every
  field is `Option<_>`).

### Why not a typed JSON 400 body

The axum extractor rejection path returns
plain text. Wrapping it in our typed
`ApiErrorResponse` would require either a
custom extractor (bigger change) or
double-parsing (wasteful). The plain-text
body is adequate for a mistyped param —
operators reading the response see
`unknown field \`princpal\`` and fix the
typo.

If a future ADR needs the JSON body for
consistency with every other 4xx, a
small `TypedQuery<T>` extractor is a
local change.

### Backward-compat

Clients that send the known 31+ params
see zero change. Only new typo clients
(impossible to be existing dashboards —
if they'd been sending typos, the
responses were wrong) get the 400.

## Three integration tests

- `audit_tail_unknown_param_rejected_with_400`
  — `?princpal=alice` (typo) returns 400
  with body naming the offending field.
- `audit_tail_valid_params_still_work_under_strict_mode`
  — `?principal=alice&action_in=execute_rows`
  deserializes and returns the expected
  entry (backward-compat witness).
- `audit_tail_empty_query_still_works_under_strict_mode`
  — no query string: default params still
  pass.

106 audit_tail_endpoint tests pass (was 103).

## Scope

**In scope:**
- One serde attribute on
  `AuditTailParams`.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Typed JSON 400 body** (like the ADR
  0426/0440 auth errors). Custom extractor;
  deferred.
- **Deny-unknown on the wire execute
  endpoint.** Already strict via explicit
  struct fields — the wire body has fewer
  fields than the audit tail query and
  less risk of typos.
- **Suggest-did-you-mean on typo.** Serde
  returns the raw unknown field name; a
  Levenshtein suggestion would require
  wrapping the extractor. YAGNI for now.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 106
  tests (was 103), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboard authors mistyping a filter name
  get an explicit 400 instead of silently
  getting the unfiltered tail.
