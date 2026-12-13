# ADR 0446 — Strip nginx `$ssl_client_san` type-prefix (`URI:`, `DNS:`, …)

## Status

Accepted. Closes the "Parse `Type:value` prefix
convention" follow-up from ADR 0435 §Scope.

## Context

nginx's `$ssl_client_san` variable emits
SubjectAltNames with a leading type tag:

```
URI:spiffe://cluster.local/ns/db/sa/alice
DNS:alice.internal
email:alice@acme
IP:10.0.0.1
```

Under ADR 0421/0435 the Bradian middleware
trimmed CSV entries but kept the type prefix
verbatim. Audit entries therefore recorded
`principal_uri = "URI:spiffe://..."` — and
the ADR 0418 trust-domain gate's
`starts_with("spiffe://cluster.local/")`
check silently failed to match because the
raw value began with `URI:`.

ADR 0435 §Scope deferred the fix with the
proxy-side workaround in mind:

> Parse `Type:value` prefix convention
> (DNS:..., URI:..., email:...). nginx
> typically forwards the type prefix.
> Current impl leaves it in the string;
> operators stripping it should do so at the
> proxy.

In practice many operators can't modify their
proxy (shared infrastructure, managed service
mesh), and the SPIFFE path is silently broken
on the default nginx configuration. Fixing
Bradian-side is a 7-line helper.

## Decision

Introduce `strip_san_type_prefix(&str) ->
&str` as the single parsing seam. The
nginx-sibling SAN reader passes every trimmed
CSV entry through the helper before picking
the first non-empty value.

Rules:

- Strip ONE of the known SAN-type prefixes
  (`URI:`, `DNS:`, `email:`, `IP:`),
  case-insensitively on the tag.
- Trim whitespace after the stripped tag so
  `"URI: spiffe://x"` yields `"spiffe://x"`.
- Values with no recognised prefix pass
  through verbatim (backward-compat for
  proxies that already strip).
- `spiffe://...` is NOT a type prefix even
  though its leading segment ends in `:` —
  must be preserved whole.
- Unknown prefixes (`FOO:bar`) are NOT
  stripped — would silently mangle values
  with legitimate colon-containing leading
  segments.

### Not a config flag

Rejected: a `strip_san_type_prefixes: bool`
toggle would require every operator to
discover and enable it. The default
`$ssl_client_san` output is unambiguous
nginx behaviour; keeping raw `URI:` in
audit is a bug, not a configurable choice.
Proxies that pre-strip remain unaffected
(the helper is a no-op on bare values).

### Only on nginx-sibling path

The Envoy XFCC `URI=` field (ADR 0416) is
ADR-RFC-defined as the bare URI — no type
prefix. Stripping would be at best a
no-op there and at worst wrongly trim a
legitimate value. Keep the helper scoped
to `ssl-client-san-uri`-style sibling
headers.

### Multi-value interaction (ADR 0435)

Multi-value SAN selection picks the first
non-empty entry AFTER stripping. So
`"DNS:alice.internal, URI:spiffe://..."`
yields `"alice.internal"` — the first
entry, now bare. Operators who want the
SPIFFE identity to win can filter in the
proxy or use Envoy XFCC (which is
single-URI by design).

### Audit field unchanged

`principal_uri` continues to be
`Option<String>`. Pre-0446 deployments
that already received bare values see no
difference.

## Nine tests

**Unit (parser helper, 6):**
- `strip_san_type_prefix_handles_known_prefixes`
  — URI / DNS / email / IP table.
- `strip_san_type_prefix_is_case_insensitive_on_prefix`
  — `uri:`, `Uri:` all strip.
- `strip_san_type_prefix_leaves_bare_values_verbatim`
  — backward-compat witness.
- `strip_san_type_prefix_does_not_eat_spiffe_scheme_colon`
  — critical: `spiffe://...` passes through
  despite its leading-segment colon.
- `strip_san_type_prefix_trims_whitespace_after_tag`
  — `URI:  value` → `value`.
- `strip_san_type_prefix_unknown_type_passes_through`
  — `FOO:bar` stays `FOO:bar`.

**Integration (nginx header path, 3):**
- `nginx_san_uri_strips_uri_type_prefix_before_audit`
  — `URI:spiffe://...` header yields audit
  `principal_uri = "spiffe://..."`.
- `nginx_san_uri_multi_value_picks_first_after_stripping_prefixes`
  — `"DNS:alice, URI:spiffe://..."` yields
  `"alice.internal"` (first entry, stripped).
- `nginx_san_uri_bare_value_still_works_as_before`
  — backward-compat witness; already-bare
  deployments are unaffected.

## Scope

**In scope:**
- One new `strip_san_type_prefix` helper.
- One call site in the nginx SAN reader.
- Six unit tests + three integration tests.

**Out of scope — explicit follow-ups:**
- **"Prefer first SPIFFE URI" across
  non-SPIFFE SANs.** Deferred per ADR 0435
  §Context as policy-layer concern;
  rejected here too because the stripping
  happens before SPIFFE discrimination.
- **Expose every SAN in audit as a Vec.**
  ADR 0435 §Scope deferral; still
  deferred.
- **Strip on XFCC `URI=` field.** By-spec
  the value there is already bare; adding
  the helper would be a no-op or risky.
- **Config toggle for stripping.** Rejected
  (see §Decision — not a configurable
  choice).

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 68
  tests (was 65), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Default nginx `$ssl_client_san`
  deployments now populate `principal_uri`
  and pass the ADR 0418 trust-domain gate
  without a proxy-side rewrite.
