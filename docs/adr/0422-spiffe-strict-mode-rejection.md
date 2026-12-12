# ADR 0422 — SPIFFE strict-mode rejection

## Status

Accepted. Closes the "Request rejection on
mismatched URI" follow-up from ADR 0418 §Scope.

## Context

ADR 0418 shipped SPIFFE trust-domain allow-
listing with fail-soft semantics: a URI from the
wrong trust zone was SUPPRESSED (dropped from
audit) but the request still succeeded. §Scope
flagged:

> **Request rejection on mismatched URI.**
> Currently the URI is suppressed but the
> request succeeds. A dedicated ADR can add a
> "reject on mismatch" opt-in for operators who
> want stricter enforcement.

Fail-soft is the right default — it avoids
locking operators out of their own system on a
proxy config glitch. But some deployments want
fail-closed: a mismatched SPIFFE URI means
"something is misrouted," and continuing to
serve a legitimate CN alongside an attacker-
controlled URI is itself a leak (the operator
log captures `principal_id=alice` next to no URI,
which looks like a normal request even though
the proxy chain just failed its invariant).

## Decision

Add one opt-in flag + helper:

```rust
// ServerState
pub reject_on_spiffe_mismatch: RwLock<bool>,
// helper
pub fn set_reject_on_spiffe_mismatch(&self, on: bool)
```

When `on == true` AND
`trusted_spiffe_trust_domain` is set, a request
with a mismatched URI is rejected with `403
Forbidden` by the auth middleware. Default
`false` preserves ADR 0418 behaviour
byte-for-byte.

### Narrow scope

- Only the URI-mismatch path triggers the 403.
- Requests without a URI (XFCC with only
  Subject) continue to succeed — strict mode
  gates the URI check, not every request.
- Matching URIs continue to populate audit as
  normal.
- The flag is a no-op when no trust-domain is
  configured (no check to fail against).

### Error signal

The middleware returns `StatusCode::FORBIDDEN`
without a body. The client sees:

```
HTTP/1.1 403 Forbidden
```

A richer error body (`{"code": "spiffe_trust_mismatch", ...}`)
would require routing the rejection through
`ApiErrorResponse`; the current 403 is enough
for operators to key on in dashboards. Deferred.

## Four integration tests

- `spiffe_strict_mode_rejects_mismatched_uri_with_403`
  — strict + mismatch → 403.
- `spiffe_strict_mode_allows_matching_uri` — same
  config + matching URI → 200.
- `spiffe_strict_mode_passes_requests_without_uri`
  — strict + no URI → 200 (not every request
  has to carry a URI).
- `spiffe_default_mode_suppresses_mismatched_uri_without_403`
  — ADR 0418 witness: default is fail-soft; no
  `set_reject_on_spiffe_mismatch` call → 200
  with URI suppressed.

40 wire_execute_endpoint tests pass (was 36).

## Scope

**In scope:**
- One optional `ServerState` field.
- One helper.
- One middleware branch returning
  `StatusCode::FORBIDDEN`.
- Four integration tests.

**Out of scope — explicit follow-ups:**
- **Typed error body.** The response is bare
  403 today. A structured
  `{"code":"spiffe_trust_mismatch","message":"..."}`
  body would help dashboards; needs routing
  through `ApiErrorResponse` from middleware.
- **Audit on reject.** A `spiffe_rejected`
  action would preserve the request attempt in
  audit. The current 403 leaves no server-side
  trace; deferred to a future ADR that defines
  the audit shape for mid-middleware
  rejections.
- **Strict-mode for the nginx SAN URI path.**
  The ADR 0418 check + ADR 0422 strict mode
  already apply to the ADR 0421 SAN URI (same
  code path); no additional work needed, but
  the behaviour is worth calling out in operator
  docs.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 40 tests
  (was 36), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- Operators who want fail-closed SPIFFE
  enforcement opt in with one line. The
  fail-soft default stays — so an operator
  misconfiguring the trust domain still doesn't
  lock themselves out of their own server.
