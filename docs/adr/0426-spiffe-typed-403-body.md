# ADR 0426 — Typed JSON body on SPIFFE strict 403

## Status

Accepted. Closes the "Typed error body" follow-
up from ADR 0422 §Scope.

## Context

ADR 0422's strict-mode 403 returned a bare
`StatusCode::FORBIDDEN` with no body. Dashboards
and clients had to rely on the 0423 audit entry
or infer from the status alone that the SPIFFE
gate was the cause. A structured `{code,
message}` body makes the distinction obvious
from the response alone.

## Decision

The SPIFFE strict-mode reject path now returns:

```json
{
  "code": "spiffe_trust_mismatch",
  "message": "forwarded URI spiffe://evil.example/alice did not match expected prefix spiffe://cluster.local/"
}
```

alongside the existing `403 Forbidden` status.
Uses the project's standard `ApiErrorResponse` /
`ApiError` envelope — same shape as the
analytical-handler error bodies.

### Only the SPIFFE 403 gets a body

Bearer-token 401 and role-check 403 continue to
return bare responses. §Scope kept those out
because:

- Clients hitting 401 typically already know
  they're missing auth; a structured body adds
  nothing actionable.
- Adding a typed body to EVERY auth rejection
  changes the public surface more broadly;
  operators would need to update dashboards
  that currently treat bare 401 as the
  no-auth signal.

The typed 403 on SPIFFE is additive — pre-0426
clients that just checked the status still work;
clients that parse the body get richer info.

### Middleware return type

The `require_bootstrap_admin` signature changed
from `Result<Response, StatusCode>` to
`Result<Response, Response>`. Non-SPIFFE paths
call `.into_response()` on the StatusCode to
preserve their bare behaviour.

## Two integration tests

- `spiffe_strict_403_carries_typed_error_body`
  — strict mode + mismatched URI → 403 with
  JSON body containing
  `code="spiffe_trust_mismatch"` and a message
  mentioning both the rejected URI and the
  expected prefix.
- `bearer_401_and_role_403_stay_bare` — ADR
  0426 §Scope witness: a request without the
  bearer token gets 401 with EMPTY body (no
  JSON envelope).

47 wire_execute_endpoint tests pass (was 45).

## Scope

**In scope:**
- Middleware return type widening (StatusCode
  → Response for the error arm).
- One typed `ApiErrorResponse` build on the
  SPIFFE strict-mode path.
- Two integration tests.

**Out of scope — explicit follow-ups:**
- **Typed bearer-401 body.** Deferred — see
  §Context.
- **Typed role-403 body.** Deferred — same
  reasoning.
- **Richer SPIFFE message.** The current
  message carries the full URI, which may be
  attacker-controlled. Length-cap or escape it
  before inclusion to prevent log-poisoning
  tricks via the response body. Deferred;
  low-risk because the response goes to the
  caller only.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 47 tests
  (was 45), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- Dashboards + clients can now key on the
  structured `spiffe_trust_mismatch` code
  without relying on audit JSONL or pattern-
  matching URLs.
