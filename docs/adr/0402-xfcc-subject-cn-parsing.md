# ADR 0402 — Envoy `x-forwarded-client-cert` Subject-CN parsing

## Status

Accepted. Closes the "Multi-value forwarded headers"
follow-up from ADR 0400 §Scope.

## Context

ADR 0400 shipped trusted-upstream principal
attribution by reading the WHOLE header value
verbatim. §Scope flagged the real-world gap:

> **Multi-value forwarded headers.** Envoy's
> `x-forwarded-client-cert` carries a CSV of
> `Hash;...;Subject="CN=alice,..."` fragments that
> need parsing. The current implementation reads
> the whole header value verbatim; operators must
> configure the proxy to forward just the CN.
> Dedicated parser is a future ADR.

Envoy, Istio, Consul-Connect, and Linkerd all emit
`x-forwarded-client-cert` in this shape by default:

```
x-forwarded-client-cert: Hash=468ed...;Subject="CN=alice,O=acme,C=US";URI=spiffe://..
```

Chained proxies append entries separated by top-
level `,`:

```
x-forwarded-client-cert: Hash=a;Subject="CN=proxy,C=US", Hash=b;Subject="CN=alice,C=US"
```

Per RFC 7239's chain-of-proxies convention, the
LAST entry is the furthest-from-reader (origin
client); that's the entry to attribute.

Requiring operators to re-write their reverse proxy
to extract CN before forwarding is a real
deployment-friction issue. ADR 0402 parses the
header in-process.

## Decision

### `TrustedHeaderFormat` enum

```rust
pub enum TrustedHeaderFormat {
    Raw,              // ADR 0400 behaviour
    XfccSubjectCn,    // ADR 0402, NEW
}

pub struct TrustedHeaderConfig {
    pub name:   String,
    pub format: TrustedHeaderFormat,
}
```

`ServerState.trusted_principal_header` now carries
a `TrustedHeaderConfig` instead of a bare `String`.

### Two attach helpers

- `attach_trusted_principal_header(name)` →
  Raw format (ADR 0400, unchanged behaviour).
- `attach_xfcc_header(name)` → `XfccSubjectCn`
  format. Operators typically pass the literal
  header name `x-forwarded-client-cert`.

### Parser

`parse_xfcc_subject_cn(raw: &str) -> Option<String>`:

1. Top-level split on `,` (respecting
   double-quoted `"..."` substrings so `CN=alice,O=acme`
   inside Subject stays with its entry).
2. Take the LAST entry.
3. Top-level split on `;` within that entry.
4. Find `Subject=...` key (case-insensitive).
5. Strip optional surrounding quotes.
6. Top-level split on `,` within Subject.
7. Find `CN=...` component (case-insensitive).
8. Return the trimmed value; `None` if empty.

Returns `None` on any shape error (no Subject, no
CN in Subject, unterminated quote, etc). The
middleware falls back to the bearer-token identity
in that case — same semantics as an absent
header.

### Backward compatibility

`attach_trusted_principal_header` keeps Raw
semantics. The ADR 0400 tests pass unchanged;
callers who want XFCC parsing opt in via the new
`attach_xfcc_header` function.

## Five XFCC parser unit tests + five integration tests

Unit tests in `crates/bradian-serving/src/auth.rs::tests`:

- `parse_single_entry_subject_cn` — standard shape.
- `parse_chain_takes_last_entry` — two-proxy chain,
  last-entry wins.
- `parse_subject_without_cn_returns_none`
- `parse_empty_header_returns_none`
- `parse_cn_with_comma_in_value_stops_at_dn_separator`
  — DN components separated by `,` stop at the
  next unquoted `,`.
- `parse_whitespace_around_components_is_tolerated`
  — `Hash=a ; Subject = "CN=alice , O=acme"`.

Integration tests in
`crates/bradian-serving/tests/wire_execute_endpoint.rs`:

- `xfcc_single_entry_subject_cn_attributes_audit_to_cn`
  — audit `principal_id = "alice"`.
- `xfcc_chain_takes_last_entry_cn` — origin
  client wins.
- `xfcc_missing_cn_falls_back_to_bearer_id`
- `xfcc_malformed_header_falls_back_to_bearer_id`
- `xfcc_still_requires_admin_bearer` — header
  does not bypass bearer auth.

## Scope

**In scope:**
- `TrustedHeaderFormat` enum + `TrustedHeaderConfig`.
- New `attach_xfcc_header(name)` state helper.
- `parse_xfcc_subject_cn` + its `split_top_level`
  helper.
- Middleware dispatches by format.
- 6 unit tests + 5 integration tests.

**Out of scope — explicit follow-ups:**
- **Hash / URI / SPIFFE ID extraction.** XFCC
  carries other components; only Subject CN is
  extracted today. Mapping to a richer
  `Principal` (role, ou_scope) is a separate ADR.
- **Non-XFCC header shapes.** Nginx's
  `ssl-client-s-dn` is a plain DN without
  Hash/URI wrappers; operators using it set
  `Raw` with pre-extraction at the proxy, or wait
  for a `format: SubjectDnCn` variant.
- **Backslash-escaped `"` inside CN value.**
  Supported for parsing (top-level split honours
  `\` escape), but returned value keeps the
  escapes raw. Unescaping is a parser-API detail
  that no caller needs today.
- **RFC 4514 full DN parsing.** `CN=Doe\, John`
  with escaped comma would be truncated at
  `Doe\`. Not observed in practice given Envoy's
  typical workload identities. Dedicated parser
  is a future ADR.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --lib auth` runs
  6 parser unit tests, all passing.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 22 tests
  (was 17), all passing.
- `cargo test --workspace --locked` remains green
  modulo the pre-existing jwks timing flake;
  clippy clean.
- Operators running Bradian behind Envoy / Istio
  / Consul-Connect / Linkerd with their default
  XFCC-forwarded identity can now attach
  `attach_xfcc_header("x-forwarded-client-cert")`
  and get per-user audit attribution WITHOUT
  rewriting proxy config.
