# ADR 0412 — Nginx `ssl-client-s-dn` principal header format

## Status

Accepted. Closes the "Non-XFCC header shapes"
follow-up from ADR 0402 §Scope.

## Context

ADR 0402 shipped `TrustedHeaderFormat::XfccSubjectCn`
for Envoy / Istio / Consul-Connect / Linkerd
clients. §Scope flagged:

> **Non-XFCC header shapes.** Nginx's
> `ssl-client-s-dn` is a plain DN without
> Hash/URI wrappers; operators using it set
> `Raw` with pre-extraction at the proxy, or wait
> for a `format: SubjectDnCn` variant.

Operators running nginx in front of Bradian
(common for existing TLS-terminating edge
deployments) emit `ssl-client-s-dn` as a plain
`CN=alice,O=acme,C=US` string by default. The
ADR 0400 `Raw` format treats the entire header
value as the CN — which means audit entries say
`principal_id = "CN=alice,O=acme,C=US"` instead
of `principal_id = "alice"`. Workable but noisy
in dashboards.

## Decision

Add one new variant + attach helper:

```rust
pub enum TrustedHeaderFormat {
    Raw,              // ADR 0400
    XfccSubjectCn,    // ADR 0402
    SubjectDnCn,      // ADR 0412, NEW
}

impl ServerState {
    pub fn attach_subject_dn_header(&self, name: impl Into<String>);
}
```

The middleware dispatches on format. Operators
running nginx attach the header via:

```rust
state.attach_subject_dn_header("ssl-client-s-dn");
```

### Parser

`parse_subject_dn_cn(raw: &str) -> Option<String>`:

1. Top-level split on `,` (quote-aware, reusing
   the same `split_top_level` helper ADR 0402
   added).
2. Find the first attribute whose name
   (case-insensitive) is `cn`.
3. Return the trimmed value; `None` if empty or
   missing.

Rejects:
- Empty header → `None`.
- DN with no CN attribute → `None`.
- CN with empty value → `None`.

### Backward compatibility

`attach_trusted_principal_header` (Raw, ADR 0400)
and `attach_xfcc_header` (Envoy, ADR 0402) are
unchanged. Operators wire the helper that matches
their proxy; the rest of the auth middleware
doesn't care about format.

## Four unit tests + two integration tests

Unit tests in `crates/bradian-serving/src/auth.rs::tests`:

- `parse_subject_dn_cn_extracts_cn_from_plain_dn`
- `parse_subject_dn_cn_tolerates_whitespace_and_case`
- `parse_subject_dn_cn_none_when_no_cn_in_dn`
- `parse_subject_dn_cn_none_on_empty_header`

Integration tests in
`crates/bradian-serving/tests/wire_execute_endpoint.rs`:

- `subject_dn_header_extracts_cn_and_audits_as_cn`
  — `attach_subject_dn_header("ssl-client-s-dn")`
  + header `CN=alice,O=acme,C=US` → audit
  `principal_id = "alice"`.
- `subject_dn_header_without_cn_falls_back_to_bearer`
  — DN without CN → audit keeps the bearer id.

141 lib tests pass (was 137); 24
wire_execute_endpoint tests pass.

## Scope

**In scope:**
- One new `TrustedHeaderFormat` variant.
- One new `ServerState::attach_subject_dn_header`
  helper.
- One `parse_subject_dn_cn` function in
  `auth.rs`.
- One new middleware dispatch arm.
- Four unit tests + two integration tests.

**Out of scope — explicit follow-ups:**
- **RFC 4514 escaped characters in DN values.**
  `CN=Doe\, John` with escaped comma still
  truncates at `Doe\` under the current
  top-level split. Not observed in practice
  with nginx's default `ssl-client-s-dn`
  rendering; separate parser ADR when needed.
- **Richer DN components.** Only CN is extracted;
  `O` / `OU` / `C` are discarded. A future
  Principal-role-derivation ADR (from ADR 0402
  §Scope's "Richer Principal fields") can read
  `OU` as role hint.
- **nginx variable name selection.** Operators
  configure `fastcgi_param` / `proxy_set_header`
  to forward the DN under whatever header name
  they choose; this ADR doesn't prescribe the
  wire name.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --lib --locked`
  runs 141 tests (was 137), all passing.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 24 tests
  (was 22), all passing.
- Clippy clean under default + both feature
  combinations.
- Operators running nginx with mTLS termination
  can now attach `ssl-client-s-dn` directly and
  get per-user audit attribution with the CN
  only (not the full DN noise) in
  `principal_id`.
