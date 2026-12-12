# ADR 0415 — XFCC full-detail parser (cn + ou + uri)

## Status

Accepted. Partial closure of the "Richer XFCC
Principal fields (role, SPIFFE ID)" follow-up
from ADR 0402 §Scope. Scoped to the PARSER half;
audit / RBAC integration stays an explicit
follow-up.

## Context

ADR 0402 shipped `parse_xfcc_subject_cn` which
pulled only the CN out of the Envoy-style
`x-forwarded-client-cert` header. §Scope
noted:

> **Hash / URI / SPIFFE ID extraction.** XFCC
> carries other components; only Subject CN is
> extracted today. Mapping to a richer
> `Principal` (role, ou_scope) is a separate
> ADR.

Istio / Linkerd / Consul-Connect certs typically
include:

- **OU** inside the Subject DN — operators often
  encode roles here (`OU=analysts`, `OU=ops`).
- **URI** — the top-level XFCC `URI=` key
  mirrors the cert's SubjectAltName URI, which
  under SPIFFE is `spiffe://<trust-domain>/<workload-id>`
  (Istio writes `spiffe://cluster.local/ns/foo/sa/bar`).

A richer identity surface lets future RBAC / RBAC
audit map CN directly to a role without rewriting
tokens at the proxy.

## Decision

Add a new parser + struct in `auth.rs`:

```rust
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct XfccDetails {
    pub cn:  String,
    pub ou:  Option<String>,
    pub uri: Option<String>,
}

pub(crate) fn parse_xfcc_full(raw: &str) -> Option<XfccDetails>
```

Same shape as `parse_xfcc_subject_cn`:
- Top-level split on `,` → take LAST entry (ADR
  0402's chain-of-proxies convention).
- Within the entry, `;`-separated key=value
  pairs.
- `Subject="..."` DN → extract CN **and** OU (if
  present) via the ADR 0413 escape-aware split
  + unescape.
- `URI=...` → extract directly (strip optional
  surrounding quotes).
- Returns `None` when no CN is found — same
  contract as `parse_xfcc_subject_cn`.

`parse_xfcc_subject_cn` is unchanged and
continues to be the middleware's entry point.
Callers who want OU/URI pick up `parse_xfcc_full`.

### Why not thread into the audit or Principal today

- `AuditEntry` schema change touches ~10
  construction sites (ADR 0398 did this pattern
  twice already); doing it speculatively for
  OU/URI without an immediate consumer is
  scope-creep.
- `Principal` schema change touches
  `bradian-security` + every call site that
  constructs or reads Principals — much broader
  blast radius.

The parser is annotated `#[allow(dead_code)]` with
a comment pointing at the ADR so the follow-up is
a one-line swap when an RBAC / audit ADR is
ready. Six unit tests validate the parser surface
area now, so the follow-up ADR ships a drop-in.

## Seven unit tests

- `parse_xfcc_full_extracts_cn_ou_uri_from_istio_style_entry`
  — Istio-typical cert with all three.
- `parse_xfcc_full_without_ou_returns_none_for_ou`
  — missing OU → `ou: None`, cn still
  populated.
- `parse_xfcc_full_quoted_uri` — Envoy
  quotes some values; `URI="..."` strips.
- `parse_xfcc_full_chain_takes_last_entry` —
  two-proxy chain with full details on both;
  last-entry wins (origin client).
- `parse_xfcc_full_handles_rfc4514_escaped_comma_in_ou`
  — `OU=Ops\, SRE` → `Ops, SRE` via ADR 0413
  parser. Correctness witness for the ADR 0413
  reuse.
- `parse_xfcc_full_none_without_cn` — Subject
  without CN → `None`.
- `parse_xfcc_subject_cn_still_returns_just_the_cn`
  — backward-compat witness: ADR 0402's thin
  accessor keeps its signature.

152 lib tests pass (was 146).

## Scope

**In scope:**
- One `XfccDetails` struct (`pub(crate)`).
- One `parse_xfcc_full` function.
- Seven unit tests.

**Out of scope — explicit follow-ups:**
- **AuditEntry schema extension.** Add
  `principal_ou` / `principal_uri` fields to
  `AuditEntry`; patch all ~10 construction sites
  (middleware, handler paths, test fixtures). A
  separate ADR documents the format + rollout.
- **Principal-role derivation from OU.** A
  future ADR maps `OU=admins` → `Role::Administrator`
  with an explicit allow-list config. Shipping
  it without a careful policy design would be a
  security footgun.
- **SPIFFE URI validation.** The parser treats
  URI as opaque. A future ADR adds trust-domain
  allow-listing + SPIFFE-format validation
  (`spiffe://<trust>/<workload>`).
- **nginx `ssl-client-s-dn` OU / nginx URI
  extraction.** ADR 0412's plain-DN parser can
  pick up OU too with a similar refactor;
  nginx doesn't typically forward SAN URIs in
  that header, so URI is N/A.
- **Mapping to request-extension Principal.**
  Store `XfccDetails` alongside Principal in
  request extensions so handlers can read it.
  Needed before the audit / RBAC integration
  ADRs ship.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --lib --locked`
  runs 152 tests (was 146), all passing.
- `cargo test --workspace --locked` remains green
  modulo the pre-existing jwks timing flake;
  clippy clean (dead-code warnings explicitly
  allowed on the deferred-integration surface).
- Operators running Istio / Linkerd / Consul-
  Connect now have a validated parser ready to
  thread richer identity into audit and RBAC
  when those ADRs ship.
