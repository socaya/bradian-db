# ADR 0427 — Length-cap the rejected URI in SPIFFE 403 body

## Status

Accepted. Closes the "Richer SPIFFE message /
length-cap" follow-up from ADR 0426 §Scope.

## Context

ADR 0426 shipped the typed 403 body:

```json
{
  "code": "spiffe_trust_mismatch",
  "message": "forwarded URI <attacker-controlled uri> did not match expected prefix spiffe://cluster.local/"
}
```

The `<attacker-controlled uri>` is whatever the
upstream proxy forwarded — in a misconfigured
deployment, an attacker who can control the
proxy chain (or inject a header on a loopback-
reachable server) can stuff arbitrary bytes into
the 403 response body. HTTP headers can carry
~8 KiB; without a cap, each rejected request
reflects the full URI back to the caller, giving
log-poisoning / amplification potential.

ADR 0426 §Scope:

> **Richer SPIFFE message.** The current
> message carries the full URI, which may be
> attacker-controlled. Length-cap or escape it
> before inclusion to prevent log-poisoning
> tricks via the response body. Deferred;
> low-risk because the response goes to the
> caller only.

Fixing it now — the cost is a 3-line helper.

## Decision

New `truncate_uri_for_error(uri)` helper in
`auth.rs`:

- URIs ≤ 200 chars pass verbatim.
- URIs > 200 chars truncate to the nearest UTF-8
  char boundary at or below 200 bytes and get a
  trailing `…` ellipsis.
- No panic on multi-byte UTF-8 (walks backward
  until `is_char_boundary` is true).

The SPIFFE strict-mode 403 path routes the
rejected URI through this helper before
formatting the message.

### Why 200

- Real SPIFFE workload IDs are typically
  60–120 chars (`spiffe://cluster.local/ns/<ns>/sa/<sa>`).
- 200 preserves full IDs plus moderate prefix
  variation without approaching the 1 KB
  default header response target.
- Chosen as a round number; not a magic
  security boundary.

### Why not escape

Escaping (`%` / JSON-quote the raw bytes) would
preserve the full URI at the cost of readability.
Operators inspecting the response want to see the
rejected identity, not a hex-dump. Truncation
beats escaping for this use case.

### No hashing

A future ADR could carry a full-length hash
(`uri_hash: "blake3:..."`) so operators can
cross-reference the rejection with audit entries
without exposing the raw URI. Deferred —
truncation + the ADR 0423 audit record already
cover investigation needs.

## Three unit tests + one integration test

Unit tests in `auth.rs::tests`:

- `truncate_uri_passes_short_values_verbatim`
- `truncate_uri_caps_at_200_chars_with_ellipsis`
- `truncate_uri_respects_utf8_char_boundaries`

Integration test in
`wire_execute_endpoint.rs`:

- `spiffe_403_body_truncates_an_absurdly_long_rejected_uri`
  — 500-char URI → 403 body message under 400
  bytes with a `…` marker.

48 wire_execute_endpoint tests pass (was 47);
159 lib tests pass (was 157).

## Scope

**In scope:**
- One `truncate_uri_for_error` helper.
- One SPIFFE 403 call site swap.
- Three unit tests + one integration test.

**Out of scope — explicit follow-ups:**
- **Hash-encoded full URI.** A BLAKE3 hash
  alongside the truncated prefix would let
  operators uniquely identify the rejected
  URI without exposing the full string.
  Deferred.
- **Truncation on the ADR 0423 audit `detail`.**
  Audit `detail` is written to a server-side
  log, not reflected back to the caller, so the
  amplification risk doesn't apply — but a
  rotating-audit deployment might still want
  to cap for operational tidiness. Deferred.
- **Rate-limit on 403 responses.** The 403
  itself is a cheap response; a DoS vector
  through rejection rate is theoretical.
  Deferred until measured.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --lib --locked`
  runs 159 tests (was 157), all passing.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 48 tests
  (was 47), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- The SPIFFE 403 response body is now bounded
  regardless of the attacker-controlled URI
  size. Operators keep readable rejection
  messages; attackers lose a reflection
  amplification path.
