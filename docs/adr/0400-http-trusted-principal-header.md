# ADR 0400 — HTTP SQL bridge: trusted-upstream principal header

## Status

Accepted. Partial closure of the ADR 0393 §Scope
"mTLS-derived principals on HTTP" follow-up, scoped
honestly to the TLS-terminated-upstream deployment
pattern. In-process axum+rustls termination
remains an explicit future ADR.

## Context

The HTTP SQL bridge audit entries have always
reported `principal_id: "bootstrap-admin"`,
regardless of who actually sent the request. The
reason: HTTP auth (`require_bootstrap_admin`
middleware) only validates the bearer token; the
TCP wire path's mTLS CN-derivation code (ADR 0330)
has no equivalent on HTTP.

Full in-process TLS termination (accepting mTLS in
axum/hyper via tokio-rustls, extracting the leaf
cert CN per connection, injecting the principal
into request extensions) is a multi-ADR
infrastructure slice: new serve function, new
cargo-dep plumbing, TLS fixture reuse, cert
rotation hooks. That's deliberately deferred.

What's deployable today: the standard "mTLS
terminated upstream" pattern. Envoy / nginx /
Caddy accept the mTLS connection, verify the
client cert against the CA bundle, and forward
the verified CN to Bradian as an HTTP header
(e.g. `x-forwarded-client-cert`, `ssl-client-s-dn`,
or a custom `x-bradian-principal-cn`). Bradian
trusts the header IF the operator configured it
to. This is the standard pattern used by Istio,
Linkerd, and Kubernetes-native mTLS
deployments.

## Decision

### `ServerState` gains one optional field

```rust
pub trusted_principal_header: RwLock<Option<String>>,
```

Attached via `attach_trusted_principal_header(name)`.
`None` preserves pre-0400 behaviour (audit
principal_id = bearer-token id, always).

### Auth middleware reads the header

`require_bootstrap_admin` continues to validate
the bearer token (admin role gated). If the
trusted header is CONFIGURED and the request
carries that header with a non-empty, whitespace-
trimmed, UTF-8 string value, the middleware
OVERRIDES the resolved principal's `id` with the
header value before inserting it into request
extensions.

```text
GET /api/wire/v1/execute
Authorization:      Bearer <bootstrap-admin>
X-Bradian-Principal-CN: alice

→ audit entry has principal_id="alice"
```

The admin role still applies — the header only
changes WHOSE ACTIONS are being logged, not what
the request is allowed to do. A caller without the
bearer still gets 401.

### Handler signatures

`wire_execute` and `wire_stream` now take
`Extension<Principal>` and use the extracted
principal's `id` for all audit records. The
`let principal_id = "bootstrap-admin".to_string();`
hardcode is gone.

### Operator responsibility

The header-trust model is only sound when the
reverse proxy is the ONLY path into the HTTP
server. A loopback-reachable caller can
otherwise forge any identity by setting the
header. Bradian cannot enforce this constraint
itself — it's a deployment-level invariant.

The ADR deliberately picks a header-name
configuration pattern (operator-chosen)
rather than a fixed header. This lets operators
match their existing reverse proxy's forwarding
pattern (e.g. `ssl-client-s-dn` is Envoy
default; `x-ssl-client-cn` is one nginx
convention) without having to re-write the
proxy's existing deployment.

## Four integration tests

Added to `crates/bradian-serving/tests/wire_execute_endpoint.rs`:

- `trusted_header_overrides_audit_principal_id`
  — Config set + header present → audit records
  `principal_id = "alice"`.
- `without_trusted_header_config_the_bearer_identity_sticks`
  — Config NOT set + header present on request →
  header is ignored; audit records
  `principal_id = "bootstrap-admin"`. Proves the
  config is a fail-closed opt-in, not a fail-open
  default.
- `trusted_header_present_but_empty_falls_back_to_bearer_id`
  — Whitespace-only header value → falls back to
  bearer id. Prevents an empty-header spoof.
- `trusted_header_requires_the_admin_bearer_still`
  — Request with trusted header but NO bearer
  → 401. Proves the header doesn't bypass auth.

## Scope

**In scope:**
- One optional `ServerState` field + attach helper.
- Three-line auth-middleware addition.
- Two handler signatures refactored to use
  `Extension<Principal>` instead of the hardcoded
  string.
- Four integration tests.

**Out of scope — still-open follow-ups:**
- **In-process TLS termination.** Full rustls
  acceptor + leaf-cert CN derivation + cert
  rotation + fixtures in axum. Multi-ADR slice.
- **RBAC on HTTP.** The bearer still grants
  Administrator role regardless of the forwarded
  CN. Deriving a non-admin role from the header
  (or a separate claims header) is a separate
  ADR.
- **Multi-value forwarded headers.** Envoy's
  `x-forwarded-client-cert` carries a CSV of
  `Hash;...;Subject="CN=alice,..."` fragments that
  need parsing. The current implementation reads
  the whole header value verbatim; operators must
  configure the proxy to forward just the CN.
  Dedicated parser is a future ADR.
- **TCP wire path parity.** The TCP wire handler
  already derives the principal from mTLS CN via
  `serve_one_mtls_authz` (ADR 0334). HTTP is now
  deployment-level at parity; in-process parity
  needs the TLS-termination ADR.
- **`sec_websocket_protocol`-style attribution**
  for WebSocket (ADR 0393 WebSocket follow-up).

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 17 tests
  (was 13), all passing.
- `cargo test --workspace --locked` remains green;
  clippy clean.
- Operators running Bradian behind Envoy / nginx
  / Caddy / Istio with verified mTLS termination
  can now get per-user audit attribution WITHOUT
  waiting for in-process TLS. The deployment
  pattern is the one most production operators
  actually use.
- The ADR is fail-closed by default: without the
  operator's explicit opt-in, the header is
  ignored and the current bootstrap-admin
  attribution persists.
