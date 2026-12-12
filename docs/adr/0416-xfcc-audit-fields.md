# ADR 0416 — XFCC OU + URI threaded into audit

## Status

Accepted. Closes the "AuditEntry schema extension
for principal_ou / principal_uri" follow-up from
ADR 0415 §Scope.

## Context

ADR 0415 shipped the `parse_xfcc_full` parser
extracting CN + OU + URI from Envoy / Istio /
Linkerd / Consul-Connect XFCC headers. §Scope
flagged the natural next step:

> **AuditEntry schema extension.** Add
> `principal_ou` / `principal_uri` fields to
> `AuditEntry`; patch all ~10 construction sites
> (middleware, handler paths, test fixtures). A
> separate ADR documents the format + rollout.

Dashboards keyed on `principal_ou=analysts` can
aggregate audit by role without rewriting
tokens; dashboards keyed on `principal_uri`
match the SPIFFE workload identity standard many
organizations already have policies on.

## Decision

### `AuditEntry` schema

Two new optional fields alongside the existing
ADR 0398 `phase_engine_us`:

```rust
pub struct AuditEntry {
    …
    pub principal_ou:    Option<String>,  // NEW
    pub principal_uri:   Option<String>,  // NEW
    pub phase_engine_us: Option<u64>,
}
```

Serde `skip_serializing_if = "Option::is_none"`
on both so the JSONL doesn't gain noise when a
request wasn't XFCC-authenticated.

### Middleware

`require_bootstrap_admin`:

- When the trusted-upstream format is
  `XfccSubjectCn`, swap `parse_xfcc_subject_cn`
  → `parse_xfcc_full` and store the full
  `XfccDetails` struct in request extensions.
- Other formats (Raw, SubjectDnCn) don't carry
  OU/URI; no extension inserted.

### Handlers

`wire_execute` and `wire_stream` gain
`xfcc: Option<axum::Extension<auth::XfccDetails>>`.
Extract once at the top:

```rust
let (principal_ou_at, principal_uri_at) = match &xfcc {
    Some(axum::Extension(d)) => (d.ou.clone(), d.uri.clone()),
    None => (None, None),
};
```

Thread into every `AuditEntry` construction in the
handler (execute_rows / execute_command /
execute_error / pressure_deny branches).

### Non-XFCC paths

TCP wire handler + `audit_tail_endpoint.rs`
construction sites + ADR 0410's
`principal_evicted` write + Hello/Bye audits
construct `AuditEntry { principal_ou: None,
principal_uri: None, .. }` — no behaviour change,
just schema compatibility.

### Backward compatibility

- Pre-ADR 0416 audit JSONL remains valid under
  the new schema (serde `default` on both fields).
- Pre-ADR 0416 dashboards parsing
  `principal_id` / existing fields keep working.
- Only consumers that specifically read the new
  fields need to know about them.

## Three integration tests

Added to `crates/bradian-serving/tests/wire_execute_endpoint.rs`:

- `xfcc_ou_and_uri_land_in_audit_entry` —
  attached XFCC header with `OU=analysts` and
  `URI=spiffe://...` → audit entry's
  `principal_id`, `principal_ou`, and
  `principal_uri` all populated.
- `xfcc_without_ou_or_uri_omits_fields_in_audit`
  — Subject with only CN → `principal_id`
  populated; `principal_ou` and
  `principal_uri` absent (skip_serializing_if
  omits them).
- `no_xfcc_header_configured_leaves_fields_absent`
  — no `attach_xfcc_header` call → header is
  ignored even when sent; `principal_id`
  defaults to bearer, OU/URI absent. Fail-closed
  witness.

29 wire_execute_endpoint tests pass (was 26).

## Scope

**In scope:**
- Two new optional `AuditEntry` fields.
- Middleware swap from CN-only to full-detail
  parse.
- Two handler signature additions + one
  extraction-tuple each.
- 13 AuditEntry construction sites patched
  (default to None).
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Principal-role derivation from OU.** A
  future ADR maps `OU=admins` →
  `Role::Administrator` with an explicit
  allow-list config. Shipping it without a
  careful policy design would be a security
  footgun.
- **SPIFFE URI validation.** The handler stores
  the URI as opaque. A future ADR adds trust-
  domain allow-listing + SPIFFE-format
  validation (`spiffe://<trust>/<workload>`).
- **Studio Security page columns for OU / URI.**
  The audit tail endpoint serializes the fields;
  the Studio doesn't display them yet. UI
  follow-up when operators report wanting them.
- **nginx subject-DN OU extraction.** The
  `SubjectDnCn` format could also pull OU via a
  parallel helper; deferred until a non-XFCC
  nginx deployment reports the need.

## Consequences

- Workspace-wide default build unchanged (schema
  additions are backward-compatible).
- `cargo test -p bradian-serving --lib --locked`
  runs 152 tests, all passing.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 29 tests
  (was 26), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- Operators running Istio / Linkerd / Consul-
  Connect / Envoy get per-role audit
  aggregation out of the box; SPIFFE
  workload-identity dashboards work directly
  from audit JSONL without needing a
  cert-fingerprint join table.
