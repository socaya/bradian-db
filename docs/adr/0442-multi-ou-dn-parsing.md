# ADR 0442 — Multi-value OU parsing in Subject DN + `principal_ou_all` audit field

## Status

Accepted. Closes the "multi-OU DN parsing"
follow-up from ADR 0417 §Scope.

## Context

ADR 0417 shipped single-OU extraction: the
DN parser keeps the first `OU=` RDN and
drops any others. X.509 Subject DNs can
legitimately carry MULTIPLE OUs — e.g. a cert
issued to an analyst assigned to several
departments:

```
CN=alice,OU=analysts,OU=finance,OU=remote,O=acme
```

Under ADR 0417 only `OU=analysts` reaches
audit; the finance and remote tags are
silently dropped. Dashboards that filter by
OU were missing attribution.

ADR 0417 §Scope flagged this:

> Multi-OU: a DN with `OU=A,OU=B` currently
> picks the first OU. Future work: expose a
> multi-value `principal_ou_set` audit field.

## Decision

**Parse all OUs; keep the first-OU field
backward-compatible; add a sibling array
field.**

### Parser changes

- `XfccDetails.ou_all: Vec<String>` — every
  `OU=` RDN in Subject order.
- `SubjectDnDetails.ou_all: Vec<String>` —
  same for nginx's `ssl-client-s-dn` path.
- `.ou: Option<String>` continues to hold
  the FIRST OU (byte-for-byte unchanged).

### Audit entry

- New `AuditEntry.principal_ou_all:
  Vec<String>` with
  `#[serde(default, skip_serializing_if =
  "Vec::is_empty")]`.
- `principal_ou` (first OU) unchanged.
- Empty-vec serialization is skipped so
  pre-0442 JSONL readers see no new field
  until a multi-OU cert shows up.

### Audit tail filters: unchanged

The ADR 0420–0434 OU filter family (`ou`,
`ou_in`, `ou_not_in`, `ou_case_insensitive`,
`require_ou`) continues to match
`principal_ou` — i.e. the first OU. Matching
across the full `principal_ou_all` set is a
separate follow-up:

- Semantically distinct: "does the cert carry
  OU=analysts somewhere" vs "is the primary OU
  analysts." Confusing those breaks dashboards
  silently.
- Needs new filter names (`ou_any`,
  `ou_all_in`) + tests; out of scope here.

### Nothing policy-sensitive

This slice touches ONLY parsing + audit
emission. Role derivation from OU (ADR 0416
§Scope) is unchanged — still blocked on the
policy design.

## Seven tests

**Unit (parser):**

- `parse_xfcc_full_collects_every_ou_in_order`
  — `CN=alice,OU=analysts,OU=finance,OU=remote`
  → `ou="analysts"`, `ou_all=[analysts,
  finance, remote]`.
- `parse_subject_dn_full_collects_every_ou_in_order`
  — same for the nginx DN path.
- `parse_xfcc_full_single_ou_still_sets_both_fields`
  — single OU populates both `ou` and
  one-element `ou_all` (backward-compat
  witness).
- `parse_xfcc_full_no_ou_leaves_both_fields_empty`
  — zero OUs → both None/empty.

**Integration (audit emission):**

- `xfcc_multi_ou_populates_principal_ou_all_in_audit`
  — three-OU cert → audit JSONL carries
  `principal_ou="analysts"` AND
  `principal_ou_all=[analysts, finance,
  remote]`.
- `xfcc_single_ou_omits_principal_ou_all_from_json`
  — Actually keeps a one-element array
  (skip only applies at zero length); witness
  that the array is present + length 1.
- `xfcc_no_ou_omits_principal_ou_all_from_json`
  — no-OU cert → field is ABSENT from JSONL
  (serde skip witness).

## Scope

**In scope:**
- Multi-OU collection in both DN parsers.
- New `AuditEntry.principal_ou_all` field.
- Four new unit tests + three integration
  tests.

**Out of scope — explicit follow-ups:**
- **Filter predicates against the full OU
  set** (`ou_any_in`, `ou_all_in`). Needs
  careful name split from the existing first-
  OU filters; a separate ADR.
- **Role derivation from OU.** Still policy-
  sensitive — ADR 0416 §Scope.
- **OU ordering** — currently preserves
  Subject order; some orgs put the primary OU
  LAST (reverse DN convention). Leave as-is;
  operators who need re-ordering can do it in
  the proxy/mesh.
- **Prometheus label by OU.** Cardinality
  risk; deferred.

## Consequences

- Workspace default build unchanged.
- Four new unit tests in `auth::tests`;
  three new integration tests in
  `wire_execute_endpoint.rs`.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Audit JSONL now reflects every OU attached
  to the client cert — operators can see the
  full role/department set without losing
  fidelity to the primary OU.
