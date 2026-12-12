# ADR 0413 — RFC 4514 escaped DN parsing

## Status

Accepted. Closes the "RFC 4514 full DN parsing"
follow-up from ADR 0402 and the "RFC 4514
escaped characters" follow-up from ADR 0412
§Scope.

## Context

ADR 0402's XFCC parser and ADR 0412's
nginx-style subject-DN parser both used
`split_top_level(s, ',')` for DN component
splits. That split only honours `\` escapes
INSIDE double-quoted strings. An unquoted DN
with an escaped comma — perfectly legal per
RFC 4514 — truncated:

```
CN=Doe\, John,O=acme  →  CN  →  "Doe\"  (wrong)
```

Real-world enterprise DNs (certificates for
employees with legal names containing commas,
organizations with embedded commas) regularly
hit this. The ADR 0402 §Scope note was explicit:

> **RFC 4514 full DN parsing.** `CN=Doe\, John`
> with escaped comma would be truncated at
> `Doe\`. Not observed in practice given Envoy's
> typical workload identities. Dedicated parser
> is a future ADR.

Shipping that dedicated parser.

## Decision

Two new helpers in `auth.rs`:

### `split_dn_components(s) -> Vec<&str>`

Splits a DN string on top-level commas,
honouring backslash escapes anywhere (not just
inside quotes). An unquoted `CN=Doe\, John,O=acme`
yields two components — the escaped comma stays
with CN. Still quote-aware: `CN="a,b",O=acme`
yields two components.

### `unescape_dn_value(s) -> String`

Collapses `\<char>` → `<char>` and `\XX` →
`<hex-byte>` in an attribute value. RFC 4514
§2.4 defines the two escape forms:

- `\` + one of `,` `+` `"` `\` `<` `>` `;` ` `
  `#` `=` → literal character.
- `\` + two hex digits → the byte with that
  value.

Our implementation accepts ANY character after
`\` (not just the §2.4 subset) as a literal.
That's intentionally permissive — a malformed DN
like `CN=foo\Z` yields `fooZ` rather than
erroring, matching the spirit of ADR 0402's
"shape error → fall back to bearer" policy.

Invalid hex pairs (`\ZZ`) round-trip as the
single-char fallback (`ZZ` → `Z`) so no
panic-on-malformed path exists.

### Callers

- `parse_subject_dn_cn` (ADR 0412): use
  `split_dn_components` + `unescape_dn_value`.
- `parse_xfcc_subject_cn` (ADR 0402) DN inner
  parser: same.
- `split_top_level` (ADR 0402) is UNTOUCHED —
  it still handles XFCC's outer top-level
  comma-split for proxy-chain entries, where
  escapes aren't used.

## Five new tests

- `parse_subject_dn_cn_handles_escaped_comma_in_cn`
  — `CN=Doe\, John,O=acme` → `Doe, John`.
- `parse_subject_dn_cn_handles_hex_escape`
  — `CN=Doe\2C John` → `Doe, John` (0x2C = ',').
- `parse_xfcc_subject_cn_handles_escaped_comma_in_subject_cn`
  — Envoy chain shape with escaped comma works
  too.
- `parse_subject_dn_cn_handles_escaped_backslash_and_quote`
  — `CN=Alice\\\" Bob` → `Alice\" Bob`.
- `parse_subject_dn_cn_hex_escape_malformed_pair_passes_through`
  — `\ZZ` → `Z` (single-char fallback;
  never panics).

146 lib tests pass (was 141).

## Scope

**In scope:**
- One `split_dn_components` helper.
- One `unescape_dn_value` helper.
- Two parser call sites updated
  (`parse_subject_dn_cn`, `parse_xfcc_subject_cn`'s
  DN inner loop).
- Five unit tests.

**Out of scope — explicit follow-ups:**
- **UTF-8 preservation across hex escapes.** The
  current `unescape` pushes a `char` via `as
  char` cast, which maps the raw byte to a
  single codepoint. A multi-byte UTF-8 sequence
  encoded as `\XX\XX\XX` would become three
  separate codepoints instead of one. Deferred
  — real certificates use the single-char escape
  for non-ASCII; the hex-escape path is for
  control characters.
- **Validation against RFC 4514 §2.4 subset.**
  A strict parser would reject `\Z` instead of
  passing through. Deferred — permissive is the
  right default for a trust-but-verify auth path
  where fallback to bearer is safe.
- **Keyword attributes vs numeric OIDs.** RFC
  4514 allows `1.3.6.1.4.1.5923.1.1.1.6=alice`
  as an alternate CN spelling. Not observed in
  practice with Envoy/nginx forwarded headers;
  deferred.
- **DN component ordering.** RFC 4514 specifies
  most-specific-first (CN before O). We don't
  care about order; we find CN wherever it is.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --lib --locked`
  runs 146 tests (was 141), all passing.
- `cargo test --workspace --locked` remains green
  modulo the pre-existing jwks timing flake;
  clippy clean.
- Operators with enterprise DNs containing
  commas, quotes, or backslashes now get the
  correct CN in audit entries. The permissive
  malformed-DN handling preserves the
  trust-but-verify fallback contract.
