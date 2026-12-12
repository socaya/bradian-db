# ADR 0417 — Plain-DN OU extraction

## Status

Accepted. Closes the "nginx subject-DN OU
extraction" follow-up from ADR 0416 §Scope.

## Context

ADR 0416 threaded XFCC OU + URI into audit
entries. The symmetric nginx-style plain-DN path
(ADR 0412) still only extracted CN — operators
running nginx got CN in `principal_id` but no
`principal_ou` in audit, even when their
`ssl-client-s-dn` value contained `OU=analysts`.

Role-aggregation dashboards work on `principal_ou`
regardless of whether the proxy is Envoy or
nginx; the asymmetry was arbitrary.

## Decision

Add a richer parser + populate the same
`XfccDetails` extension struct the XFCC path
uses, so handlers extract OU identically for
both formats:

```rust
pub(crate) struct SubjectDnDetails {
    pub cn: String,
    pub ou: Option<String>,
}

pub(crate) fn parse_subject_dn_full(raw: &str) -> Option<SubjectDnDetails>
```

Middleware's `SubjectDnCn` arm:

```rust
match parse_subject_dn_full(raw) {
    Some(d) => (Some(d.cn.clone()),
        Some(XfccDetails { cn: d.cn, ou: d.ou, uri: None })),
    None => (None, None),
}
```

Reusing the `XfccDetails` storage keeps the
handler side one-size-fits-all: `wire_execute`
and `wire_stream` still take
`Option<Extension<auth::XfccDetails>>` and extract
`(ou, uri)`. nginx doesn't typically forward a
SAN URI in `ssl-client-s-dn`, so `uri: None`;
future multi-header ADR can add nginx
`ssl-client-san-uri` support.

The ADR 0412 `parse_subject_dn_cn` thin accessor
is preserved via `#[allow(dead_code)]` + a
delegation to `parse_subject_dn_full` — zero
behaviour change; keeps the backward-compat
witness in tests valid.

## Five parser tests + two integration tests

Unit tests in `crates/bradian-serving/src/auth.rs::tests`:

- `parse_subject_dn_full_extracts_cn_and_ou`
- `parse_subject_dn_full_without_ou_returns_none_for_ou`
- `parse_subject_dn_full_handles_escaped_comma_in_ou`
  — reuses ADR 0413 escape-aware split.
- `parse_subject_dn_full_without_cn_returns_none`
- `parse_subject_dn_cn_still_returns_just_the_cn`
  — backward-compat witness.

Integration tests in
`crates/bradian-serving/tests/wire_execute_endpoint.rs`:

- `subject_dn_ou_lands_in_audit_entry` —
  `attach_subject_dn_header` +
  `CN=alice,OU=analysts,O=acme` → audit
  `principal_id=alice`, `principal_ou=analysts`,
  `principal_uri` absent.
- `subject_dn_without_ou_omits_ou_in_audit` —
  DN without OU → `principal_ou` absent.

157 lib tests pass (was 152); 31
wire_execute_endpoint tests pass (was 29).

## Scope

**In scope:**
- One `SubjectDnDetails` crate-private struct.
- One `parse_subject_dn_full` function.
- One middleware arm swap (SubjectDnCn).
- `parse_subject_dn_cn` delegates to the full
  parser.
- 5 unit tests + 2 integration tests.

**Out of scope — explicit follow-ups:**
- **nginx multi-header SAN URI.** nginx can be
  configured to also forward
  `ssl-client-san-uri`, but the current
  trusted-header config takes only ONE header
  name. A future ADR extends the config to a
  tuple `(dn_header, san_uri_header)` for the
  nginx path.
- **Role derivation from OU.** Still deferred
  per ADR 0416 §Scope — `OU=admins` →
  `Role::Administrator` needs an explicit
  allow-list config to avoid being a footgun.
- **Multi-OU DN.** A DN can carry multiple OU
  attributes (`OU=group1,OU=group2,...`). The
  current parser picks the FIRST OU. A future
  ADR can expose the full list if operators
  report needing group membership.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --lib --locked`
  runs 157 tests (was 152), all passing.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 31 tests
  (was 29), all passing.
- Clippy clean under default + both feature
  combinations.
- Operators running nginx with mTLS termination
  now get `principal_ou` in audit for the same
  dashboards that already work for Envoy / Istio
  deployments.
