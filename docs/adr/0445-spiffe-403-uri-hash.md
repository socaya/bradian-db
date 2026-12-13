# ADR 0445 — BLAKE3 `uri_hash` field on SPIFFE 403 error body

## Status

Accepted. Closes the "No hashing" follow-up
from ADR 0427 §Scope ("A future ADR could
carry a full-length hash so operators can
cross-reference").

## Context

ADR 0427 shipped a 200-character length cap
on the rejected URI in the SPIFFE 403 body
to prevent log-poisoning. But truncation
loses information: an operator correlating
a `/metrics` spike (ADR 0424) with the
audit JSONL (ADR 0423) needs some stable
handle on "which rejected URI." With the
cap in place, two different 500-char URIs
produce the same truncated prefix in
`message` and are indistinguishable from
the error body alone.

ADR 0427 §Scope flagged the fix:

> **No hashing** [in ADR 0427]. A future ADR
> could carry a full-length hash
> (`uri_hash: "blake3:..."`) so operators
> can cross-reference the rejection with
> audit entries without exposing the raw
> URI. Deferred.

## Decision

Add a new optional field on `ApiError`:

```rust
pub struct ApiError {
    pub code: &'static str,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri_hash: Option<String>,   // NEW
}
```

- Populated on the SPIFFE 403 path via a
  new `ApiError::with_uri_hash(raw_uri)`
  chain helper.
- Format: `"blake3:<16-hex>"` — 64 bits of
  digest from BLAKE3-256, prefixed with the
  algorithm so a future rotation (`blake3:…`
  vs `sha256:…`) stays unambiguous.
- Hash is computed from the RAW
  (un-truncated) URI, so operators hashing
  the audit entry's `principal_uri` get the
  same digest — even when ADR 0427 truncated
  the response `message`.
- Absent on every non-SPIFFE error path
  (`skip_serializing_if = Option::is_none`).

### Why 16 hex chars / 64 bits

- Operator-scale correlation: at ≤ 10⁹
  observed rejections, birthday-collision
  probability is ~10⁻³. Large enough.
- Full 64 hex chars (256 bits) would
  bloat the error body by ~80 bytes
  per response; 16 hex chars is 23 bytes
  with the `blake3:` prefix.
- An attacker observing the hash gains
  nothing — BLAKE3 is preimage-resistant.

### Why BLAKE3 not SHA-256

Already a workspace dep (ADR 0416 OU
hashing + token store). Faster + same
security margin for correlation.

### Not an audit field

The audit entry already carries the full
`principal_uri` (ADR 0416). Adding a
redundant hash field there was considered
but rejected — operators who want it can
compute `blake3(principal_uri)[..16]`
independently. Keeping the field only on
the 403 body preserves the "audit =
authoritative, response = minimal"
distinction.

## Three integration tests

- `spiffe_403_body_carries_blake3_hash_of_rejected_uri`
  — SPIFFE mismatch → 403 body has
  `uri_hash` field of shape `blake3:<16hex>`,
  byte-exactly matching an independently
  computed BLAKE3 of the raw URI.
- `spiffe_403_body_hash_is_constant_regardless_of_length_cap`
  — 500-char URI: `message` is truncated
  (ADR 0427 witness), but `uri_hash` is
  the hash of the full URI, not the
  truncated prefix.
- `non_spiffe_errors_do_not_leak_uri_hash_field`
  — missing-bearer 401 response omits
  `uri_hash` entirely (serde skip
  witness). Backward-compat for every
  non-SPIFFE error path.

65 wire_execute_endpoint tests pass (was
62).

## Scope

**In scope:**
- New `ApiError.uri_hash: Option<String>`
  field + `with_uri_hash()` helper.
- SPIFFE 403 path calls the helper.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Hash in audit entries.** The full URI
  is already audited; a redundant hash
  field would duplicate. Operators who
  need the index can compute it client-
  side.
- **Hash in `/metrics`.** Prometheus
  cardinality blow-up; same deferral as
  ADR 0424.
- **Full 32-byte (64-hex) digest.** Over-
  provisioned for operator correlation;
  bump later if an operator reports a
  collision.
- **Algorithm negotiation header.** YAGNI.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 65
  tests (was 62), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Attackers controlling the forwarded URI
  can neither inflate the 403 body size
  (ADR 0427) nor hide which URI they sent
  (ADR 0445); operators correlating audit
  with /metrics now have a stable handle
  that doesn't require storing the raw
  URI client-side.
