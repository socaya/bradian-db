# ADR 0453 — Rewrite `principal_uri` to the matched SAN when ADR 0452 match-any fires

## Status

Accepted. Closes the "Rewrite principal_uri
to matching SPIFFE URI" follow-up from ADR
0452 §Scope.

## Context

ADR 0452 shipped opt-in `match_any_san`:
when the primary SAN isn't in the trust
zone but a secondary is, the request still
passes the ADR 0418 gate. §Scope deferred
the natural audit question:

> **Rewrite principal_uri to the matching
> SPIFFE URI.** Bigger semantic shift;
> deferred until an operator reports
> needing it.

In practice, with the ADR 0452 default
behaviour, `principal_uri` records the
arbitrary first SAN — often a DNS value
like `alice.internal` — and dashboards
filtering by `uri_prefix=spiffe://cluster.local/`
silently miss the match-any certs. The
secondary SAN that actually got trusted
is buried in `principal_sans`
(ADR 0447).

An operator building a "which SPIFFE
identity was trusted here" dashboard
reported the mismatch. Fixing it is a
3-line change.

## Decision

In the ADR 0452 match-any pass-through
path (primary didn't match, but a
secondary did), overwrite `d.uri` with
the matched SAN BEFORE insertion into
request extensions.

```rust
} else if let Some(matched) = any_san_match {
    if !uri.starts_with(&expected) {
        d.uri = Some(matched);
    }
}
```

- Primary-match path: `d.uri` unchanged
  (no-op).
- Match-any pass via secondary: `d.uri`
  rewritten to the first SAN in header
  order that matches the trusted prefix.
- Reject / suppress paths: unchanged.

### `principal_sans` stays as-is

The full SAN list is preserved so operators
can still see what the cert actually
carried. ADR 0447's audit semantics are
unchanged.

### Flag off → no rewrite

When `spiffe_trust_match_any_san` is off
(the ADR 0452 default), `any_san_match` is
always `None` and this branch is dead.
Backward-compat preserved for every
deployment that didn't opt in to ADR 0452.

### Which SAN wins if multiple match

Header order. If a cert carries both
`spiffe://cluster.local/sa/alice` and
`spiffe://cluster.local/sa/alice-admin`
and the operator only trusts
`spiffe://cluster.local/`, the first match
wins. Operators needing more specific
disambiguation should narrow the
`trusted_spiffe_trust_domain`.

## Three integration tests

- `spiffe_match_any_san_rewrites_principal_uri_to_matched_identity`
  — flag ON, DNS primary + SPIFFE
  secondary; audit `principal_uri` is the
  SPIFFE SAN; `principal_sans` keeps the
  full list in header order.
- `spiffe_match_any_san_leaves_primary_match_untouched`
  — flag ON, SPIFFE primary + DNS
  secondary; `principal_uri` remains the
  already-matching primary (no-op
  witness).
- `spiffe_match_any_san_off_does_not_rewrite_principal_uri`
  — flag OFF + SPIFFE primary;
  `principal_uri` is the primary; proves
  the rewrite branch is dead when match-any
  is off.

77 wire_execute_endpoint tests pass (was 74).

## Scope

**In scope:**
- One `else if let Some(matched)` branch
  in the ADR 0418 gate.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Audit field recording the ORIGINAL
  primary SAN alongside the matched one.**
  `principal_sans` already carries the full
  set; a dedicated `principal_primary_san`
  would be low-value.
- **Metric labeling the rewrite path.**
  No operator has requested it; deferred.
- **Multi-trust-domain list.** Still
  deferred from ADR 0452.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 77
  tests (was 74), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Dashboards that filter audit by
  `uri_prefix=spiffe://<zone>/` now catch
  match-any certs — `principal_uri` reflects
  the actual trusted identity, not the
  arbitrary first SAN.
