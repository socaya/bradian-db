# ADR 0421 — Nginx SAN URI sibling header

## Status

Accepted. Closes the "nginx multi-header SAN
URI" follow-up from ADR 0417 §Scope.

## Context

ADR 0417 extracted OU from nginx's
`ssl-client-s-dn` header for audit attribution.
nginx doesn't forward SAN URIs in that same
header — operators configure a sibling header
(typically `ssl-client-san-uri` via
`proxy_set_header`) for the SAN URI. ADR 0417
§Scope flagged the gap:

> **nginx multi-header SAN URI.** nginx can be
> configured to also forward
> `ssl-client-san-uri`, but the current
> trusted-header config takes only ONE header
> name. A future ADR extends the config to a
> tuple `(dn_header, san_uri_header)` for the
> nginx path.

Shipping the extension.

## Decision

Add a second optional config knob + attach
helper:

```rust
// ServerState
pub trusted_san_uri_header: RwLock<Option<SanUriHeaderConfig>>,
// attach helper
pub fn attach_san_uri_header(&self, name: impl Into<String>)
```

Independent from `trusted_principal_header` so
operators can wire DN + URI from two distinct
headers. `None` preserves pre-0421 behaviour —
the subject-DN path populates no URI.

### Middleware

The `SubjectDnCn` arm now ALSO reads the
configured SAN URI header (if set). Non-empty
UTF-8 values populate `XfccDetails.uri` alongside
the CN + OU extracted from the DN. The
subsequent ADR 0418 SPIFFE trust-domain allow-
list gate applies uniformly — operators wire
one allow-list and it filters Envoy XFCC URIs
and nginx SAN URIs identically.

Empty or missing SAN URI header → `uri: None`,
same as pre-0421.

### Independence

The SAN URI header is READ even when the
primary trusted-principal header isn't the
subject-DN format. In practice operators don't
pair it with the XFCC format (which already
carries URI inline), but the config isn't
exclusive — a stray SAN URI header won't
populate audit if the primary is XFCC because
the `XfccSubjectCn` arm doesn't consult it.

## Three integration tests

- `nginx_san_uri_sibling_header_populates_principal_uri`
  — attach both headers, send both → audit
  has CN + OU + URI populated.
- `nginx_san_uri_without_sibling_header_config_is_ignored`
  — attach only subject-DN, send both headers
  → URI dropped (fail-closed opt-in witness).
- `nginx_san_uri_honours_spiffe_trust_domain_allowlist`
  — attach both + trust-domain allow-list;
  send mismatched URI → CN populates, URI
  suppressed (ADR 0418 parity).

36 wire_execute_endpoint tests pass (was 33).

## Scope

**In scope:**
- One `SanUriHeaderConfig` struct.
- One optional `ServerState` field.
- One attach helper.
- One middleware block reading the sibling
  header in the `SubjectDnCn` arm.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Multiple SAN URIs.** nginx can emit
  `ssl_client_san` with multiple URIs comma-
  separated. The current implementation reads
  the whole header value as one URI. A future
  ADR can split and pick the first SPIFFE URI
  (or the first that passes the trust-domain
  allow-list).
- **Non-SPIFFE SAN URIs.** Many certs carry
  `URI=https://...` SANs; the current impl
  stores verbatim. The ADR 0418 trust-domain
  gate drops them when configured; operators
  not using that gate get verbatim URIs in
  audit — same as the pre-0418 XFCC behaviour.
- **mTLS header combinations beyond nginx.**
  F5, Cloudflare, etc. have their own
  conventions. Each needs its own ADR if an
  operator reports needing it; the config
  surface is now extensible.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 36
  tests (was 33), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- Operators running nginx with mTLS termination
  now get the same cn + ou + uri attribution
  Envoy delivers, uniformly filtered by the
  ADR 0418 SPIFFE trust-domain allow-list.
