# ADR 0473 — Typed JSON 400 body on `/audit/tail` query-parse failure

## Status

Accepted. Closes the "typed JSON 400 body"
follow-up from ADR 0472 §Scope.

## Context

ADR 0472 rejected unknown query params with
a 400 via `serde(deny_unknown_fields)`, but
axum's built-in `Query` extractor returns
plain text on rejection:

```
Failed to deserialize query string: unknown field `princpal`
```

Every other 4xx on the HTTP SQL bridge
returns a typed `{code, message}` JSON
envelope (ADR 0426/0440/0455/0463). The
plain-text query-parse 400 was the odd one
out.

## Decision

Introduce a local `TypedQuery<T>`
extractor that:

- Reads `parts.uri.query()`.
- Deserializes with `serde_urlencoded::from_str::<T>`.
- On success, yields `TypedQuery(T)`.
- On failure, returns
  `ApiErrorResponse::new("bad_request",
  format!("invalid query string: {err}"))`
  with status `400`.

```rust
pub struct TypedQuery<T>(pub T);

#[axum::async_trait]
impl<T, S> FromRequestParts<S> for TypedQuery<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{ /* ... */ }
```

The `audit_tail` handler now uses
`TypedQuery<AuditTailParams>` instead of
`axum::extract::Query<...>`. All other
handlers unchanged.

### Error shape

```json
{
  "code": "bad_request",
  "message": "invalid query string: unknown field `princpal`, expected one of `limit`, `principal`, ..."
}
```

Clients already parsing `{code, message}`
for every other error now have a uniform
contract for the query-parse 400 too.

### Dep cost

`serde_urlencoded` is already a transitive
dep through axum 0.7; declaring it directly
costs zero extra compilation.

### Why only `/audit/tail`

The wire execute endpoint parses from JSON
body via `Json<_>` which already produces
typed errors through
`JsonRejection::IntoResponse` in
`ApiErrorResponse::from(BradianError)`.
The audit tail was the only query-string
surface with a plain-text 4xx shape.

## Two integration tests

- `audit_tail_unknown_param_400_body_is_typed_json`
  — `?princpal=alice` → 400 with JSON body
  `{code:"bad_request", message:".princpal."}`.
- `audit_tail_malformed_query_400_body_is_typed_json`
  — `?limit=notanumber` → 400 with JSON body
  (every query-parse 400 is typed, not only
  unknown-field).

Plus the ADR 0472 test `audit_tail_unknown_param_rejected_with_400`
still passes (it only checked 400 + field
name, both preserved).

108 audit_tail_endpoint tests pass (was 106).

## Scope

**In scope:**
- One new `TypedQuery<T>` extractor in
  `routes.rs`.
- One signature change on `audit_tail`.
- `serde_urlencoded` direct dep (already
  transitive).
- Two integration tests.

**Out of scope — explicit follow-ups:**
- **Use `TypedQuery` for every query-string
  handler.** None of the others have more
  than 1-2 fields; swap on demand when the
  shape grows.
- **Did-you-mean suggestions.** Serde
  returns `expected one of \`a\`, \`b\`, …`
  in the message; a Levenshtein nearest
  match would be nicer but is non-trivial
  without pulling another dep.
- **Separate code for unknown vs
  malformed.** Both are `bad_request`;
  the message text distinguishes.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 108
  tests (was 106), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Every 4xx on the HTTP SQL bridge now
  returns the same `{code, message}` envelope;
  client error-handling code can share one
  parser.
