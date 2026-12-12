# ADR 0418 — SPIFFE URI trust-domain validation

## Status

Accepted. Closes the "SPIFFE URI validation"
follow-up from ADR 0416 §Scope.

## Context

ADR 0416 threaded XFCC URI into audit as
opaque. A misconfigured proxy (or a malicious
one on a loopback where the operator hadn't
hardened the trusted-upstream contract) could
forward URIs from arbitrary SPIFFE trust
zones, polluting the audit log with
`spiffe://evil.example/...` identities that
never came from the deployment's actual trust
domain.

ADR 0416 §Scope:

> **SPIFFE URI validation.** The handler stores
> the URI as opaque. A future ADR adds trust-
> domain allow-listing + SPIFFE-format
> validation (`spiffe://<trust>/<workload>`).

## Decision

Add one optional config knob:

```rust
// ServerState
pub trusted_spiffe_trust_domain: RwLock<Option<String>>,
// attach helper
pub fn attach_spiffe_trust_domain(&self, trust_domain: impl Into<String>)
```

When set, the auth middleware checks every
parsed XFCC URI against
`spiffe://<trust_domain>/`. Non-matching URIs
drop silently; CN and OU continue to populate
audit as normal. `None` preserves the pre-0418
behaviour (any URI echoes verbatim).

### Narrow scope

- The check runs AFTER the URI is parsed from
  XFCC — same code path.
- Only `principal_uri` is suppressed; CN + OU
  are untouched. A proxy that forwards a bad URI
  alongside legitimate CN still gets the
  request served with partial attribution.
- The request is NOT rejected. Rejecting
  on mismatched trust domain is a bigger policy
  call (what if the operator wants to log
  mismatched URIs under a quarantine prefix
  instead?); keep the audit-only suppression as
  the fail-soft default.

### Prefix check, not full URI parse

`spiffe://<trust>/<workload>` has a stable
prefix shape. A full RFC 3986 URI parse would
add complexity without changing the gate's
effectiveness — the prefix is the trust-zone
discriminator.

## Four integration tests

Added to `crates/bradian-serving/tests/wire_execute_endpoint.rs`:

- `spiffe_uri_matching_trust_domain_lands_in_audit`
  — `attach_spiffe_trust_domain("cluster.local")`
  + `URI=spiffe://cluster.local/ns/db/sa/alice`
  → URI populated; CN + OU still populate.
- `spiffe_uri_mismatched_trust_domain_is_suppressed_from_audit`
  — `URI=spiffe://evil.example/...` → URI
  dropped, CN + OU populated. Fail-soft.
- `spiffe_non_spiffe_uri_is_suppressed_when_trust_domain_configured`
  — `URI=https://...` fails the `spiffe://`
  prefix check and is dropped.
- `spiffe_without_trust_domain_config_leaves_uri_verbatim`
  — no `attach_spiffe_trust_domain` call → URI
  passes through, same as pre-0418 behaviour.
  Fail-closed opt-in witness.

33 wire_execute_endpoint tests pass (was 31).

## Scope

**In scope:**
- One optional `ServerState` field.
- One attach helper.
- One prefix-match check in the middleware.
- Four integration tests.

**Out of scope — explicit follow-ups:**
- **Request rejection on mismatched URI.**
  Currently the URI is suppressed but the
  request succeeds. A dedicated ADR can add a
  "reject on mismatch" opt-in for operators who
  want stricter enforcement.
- **Multiple trust domains.** The config takes
  one string. Federated workloads crossing trust
  zones would need an allow-list. Deferred until
  observed.
- **Full RFC 3986 URI parse.** The prefix check
  is enough for workload-identity gating; path
  structure validation beyond `spiffe://<td>/`
  is out of scope.
- **nginx `ssl-client-san-uri` validation.** The
  trust-domain allow-list only applies to the
  XFCC URI today; nginx multi-header support
  (ADR 0417 §Scope) would plug into the same
  check once shipped.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 33 tests
  (was 31), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- Operators running Bradian behind Envoy /
  Istio can lock down audit URIs to their
  configured trust zone with one attach call.
  The fail-soft suppression preserves the
  request flow so a bad URI doesn't deny
  service.
