# ADR 0435 — Multi-value SAN URI header

## Status

Accepted. Closes the "Multiple SAN URIs"
follow-up from ADR 0421 §Scope.

## Context

ADR 0421 shipped the nginx-sibling SAN URI
header read; it took the whole header value as
one URI. nginx's `$ssl_client_san` variable can
emit MULTIPLE SANs separated by commas when the
cert has more than one SubjectAltName — operators
configuring it would see the full comma-string
land in `principal_uri`.

ADR 0421 §Scope:

> **Multiple SAN URIs.** nginx can emit
> `ssl_client_san` with multiple URIs comma-
> separated. The current implementation reads
> the whole header value as one URI. A future
> ADR can split and pick the first SPIFFE URI
> (or the first that passes the trust-domain
> allow-list).

## Decision

Split the SAN URI header value on `,`, trim each
part, and pick the FIRST non-empty entry.

- nginx convention: the first SAN on the cert
  is the primary workload identity.
- Dropping policy (SPIFFE vs DNS, trust-domain
  match) stays in the downstream ADR 0418 gate —
  parsing is separate from policy.
- Empty leading entries (stray leading comma)
  are skipped; the first non-empty wins.

### Backward compatibility

Single-value headers (no comma, or whitespace
around a single URI) continue to yield the
trimmed whole string, matching the ADR 0421
behaviour byte-for-byte.

### What about "first SPIFFE"?

The §Scope alternative was "pick the first SPIFFE
URI." Rejected because:

- It mixes parsing with policy — the ADR 0418
  trust-domain gate is the right place for
  SPIFFE validation.
- Operators forwarding non-SPIFFE SANs
  (DNS:..., email:..., custom URI:...) might
  legitimately want attribution on those
  identities too.
- "First entry" is a stable, obvious
  convention that doesn't surprise callers.

## Three integration tests

- `nginx_san_uri_multi_value_picks_first_non_empty_entry`
  — `"spiffe://cluster.local/..., DNS:alice.internal"`
  → `principal_uri = "spiffe://cluster.local/..."`.
- `nginx_san_uri_multi_value_skips_leading_empty_entries`
  — `", , spiffe://..., DNS:alice"` still
  picks the SPIFFE entry.
- `nginx_san_uri_single_value_still_works_as_before`
  — `"  spiffe://...  "` trims correctly
  (backward-compat witness).

54 wire_execute_endpoint tests pass (was 51).

## Scope

**In scope:**
- One middleware split + find.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Prefer first SPIFFE URI across
  non-SPIFFE entries.** Rejected per §Context;
  policy-layer concern.
- **Expose ALL SAN URIs.** Currently only the
  first wins. If operators report needing
  attribution on e.g. "any URI contains
  DNS:alice.internal", a `principal_sans:
  Vec<String>` audit field would be needed.
- **Parse `Type:value` prefix convention
  (DNS:..., URI:..., email:...).** nginx
  typically forwards the type prefix. Current
  impl leaves it in the string; operators
  stripping it should do so at the proxy.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 54
  tests (was 51), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- Operators running nginx with multiple SANs
  now get the primary identity in audit; the
  ADR 0418 gate still filters as before.
