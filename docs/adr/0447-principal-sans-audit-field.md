# ADR 0447 — `principal_sans` audit field: full SAN set

## Status

Accepted. Closes the "Expose ALL SAN URIs"
follow-up from ADR 0435 §Scope.

## Context

ADR 0435 shipped multi-value SAN header
parsing but kept only the FIRST entry as
`principal_uri`. If a cert carries three
SANs — e.g.
`URI:spiffe://..., DNS:alice.internal,
email:alice@acme` — the DNS and email tags
were silently dropped. Dashboards wanting
to attribute activity on "any cert
containing email:alice@acme" had no handle.

ADR 0435 §Scope flagged the fix:

> Expose ALL SAN URIs. Currently only the
> first wins. If operators report needing
> attribution on e.g. "any URI contains
> DNS:alice.internal", a `principal_sans:
> Vec<String>` audit field would be needed.

Now that ADR 0446 strips `URI:`/`DNS:`/
`email:` type tags at parse time, the
natural follow-up is to expose the stripped
list in audit.

## Decision

Add one new audit field:

```rust
#[serde(default, skip_serializing_if = "Vec::is_empty")]
pub principal_sans: Vec<String>,
```

- Populated from the nginx-sibling
  `ssl-client-san-uri` header: every
  non-empty entry after ADR 0446 stripping,
  in header order.
- `principal_uri` continues to hold the
  FIRST entry (byte-for-byte unchanged).
- Mirrors `principal_ou_all` (ADR 0442):
  empty-vec serialization is skipped so
  pre-0447 readers see no new field until a
  cert actually carries SANs.

### XFCC normalisation

The Envoy XFCC `URI=` field is single by
spec. ADR 0447 normalises it to a
one-element `principal_sans` when present,
so operators have a uniform cross-path
handle on "every SAN on the cert" without
having to branch on which header style
produced the entry.

### Audit tail filters: unchanged

The existing `uri_prefix`, `uri_eq`,
`uri_eq_in`, `uri_not_eq`, `uri_not_eq_in`
filters continue to match `principal_uri`
(the first SAN). Cross-SAN match predicates
(`uri_any_prefix_in`, `uri_any_eq_in`) are
a separate follow-up — same deferral
pattern as ADR 0443/0444's `ou_any_in`.

### Trust-domain gate: unchanged

The ADR 0418 SPIFFE gate still checks
`principal_uri`'s prefix. "Allow if ANY SAN
is in the trust domain" is a policy choice
that belongs in a separate ADR.

## Three integration tests

- `nginx_multi_san_populates_principal_sans_in_audit`
  — three SANs (URI, DNS, email) with
  stripping; audit carries `principal_uri`
  (first) AND `principal_sans` (full three
  in header order).
- `xfcc_single_uri_normalises_principal_sans_to_one_element`
  — XFCC single-URI path: audit carries
  both `principal_uri` and a length-1
  `principal_sans` with the same value
  (cross-path normalisation witness).
- `no_san_header_omits_principal_sans_from_json`
  — no-SAN cert: new field ABSENT from
  JSONL (serde skip witness).

71 wire_execute_endpoint tests pass (was 68).

## Scope

**In scope:**
- New `XfccDetails.sans: Vec<String>`.
- New `AuditEntry.principal_sans: Vec<String>`.
- nginx reader collects all stripped
  entries; XFCC reader normalises single
  URI to one-element vec.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Cross-SAN audit tail filters**
  (`uri_any_eq_in`, `uri_any_prefix_in`).
  Natural follow-up; deferred.
- **Trust-domain gate matching any SAN.**
  Policy layer; deferred.
- **SAN-type labeling** — the stripped
  list loses the original type tag.
  Operators who need it can tell from the
  shape (URL scheme, email `@`, etc) or
  we can add a parallel `principal_san_types:
  Vec<String>` if an operator reports
  needing it.
- **Prometheus label by SAN** —
  cardinality blow-up.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 71
  tests (was 68), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Audit JSONL now reflects every SAN on
  the client cert — operators can attribute
  activity on any SAN without losing the
  primary-SAN semantics everything else
  relies on.
