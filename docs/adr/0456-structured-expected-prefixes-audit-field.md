# ADR 0456 — Structured `expected_prefixes` audit field

## Status

Accepted. Closes the "structured
`expected_prefixes: Vec<String>` audit
field" follow-up from ADR 0455 §Scope.

## Context

ADR 0455 pluralised the human-readable
`detail` string on `spiffe_rejected` /
`spiffe_suppressed` audit entries to list
every ADR 0454 federated zone. SIEM
pipelines want the same information
without regexing a string that may evolve
— structured data is query-friendly and
survives future rewording.

## Decision

Add one new audit field:

```rust
#[serde(default, skip_serializing_if = "Vec::is_empty")]
pub expected_prefixes: Vec<String>,
```

- Populated on `spiffe_rejected` and
  `spiffe_suppressed` audit entries with
  the effective allow-list at the moment
  of rejection (primary + every ADR 0454
  extra in registration order).
- Omitted (via `Vec::is_empty` skip) on
  every other audit path (`execute_rows`,
  `execute_command`, `session_*`, etc) —
  backward-compat preserved for existing
  SIEM queries.
- The ADR 0455 human-readable `detail`
  string continues to carry the same list
  so dashboards that already regex
  `detail` keep working.

### Why both detail and structured field

`detail` is human-first; the structured
field is tool-first. Deprecating `detail`
would churn existing dashboards for no
gain. Duplication is cheap — the vector
is cloned once per rejection into an
audit entry that's already being
constructed.

### Why in registration order, not sorted

Matches `detail` byte-for-byte; sorting
would surprise operators who read both.

### Empty-vec serialisation

The `skip_serializing_if = "Vec::is_empty"`
attribute means pre-0456 audit readers
see no new key on non-SPIFFE entries.
Only operators who look at
`spiffe_rejected` / `spiffe_suppressed`
need to update tooling.

## Three integration tests

- `spiffe_rejected_audit_carries_structured_expected_prefixes`
  — strict-mode reject with primary + extra;
  audit JSONL carries
  `expected_prefixes: ["spiffe://cluster-a.local/", "spiffe://cluster-b.local/"]`
  in header order.
- `spiffe_suppressed_audit_carries_structured_expected_prefixes`
  — fail-soft suppress path also records
  the structured field (single prefix in
  this case).
- `non_spiffe_audit_omits_expected_prefixes_field`
  — `execute_rows` entry omits the field
  entirely (serde Vec::is_empty skip
  witness; backward-compat).

86 wire_execute_endpoint tests pass (was 83).

## Scope

**In scope:**
- One new `AuditEntry.expected_prefixes:
  Vec<String>` field with
  `skip_serializing_if`.
- Population in the two SPIFFE audit
  sites in `auth.rs`.
- Empty-vec plumbing at every other
  construction site (ten sites across
  routes, wire, tests, and the audit
  crate's own tests).
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Audit tail filter on `expected_prefixes`.**
  (e.g. "show all rejections where
  cluster-b was in the allow-list"). Natural
  follow-up; deferred one ADR.
- **Prometheus counter per-prefix.**
  Cardinality; same deferral as ADR 0424.
- **Deprecate `detail` in favour of
  structured fields.** Would churn existing
  dashboards; keep both.
- **Add structured `attempted_uri` field.**
  Already in `principal_uri` on
  non-rejection entries; for reject
  entries, the URI is caller-controlled
  and ADR 0427 length-caps the string
  version. A structured field without the
  cap would reintroduce the ADR 0427
  amplification risk; deferred until the
  URI-hash-only variant is spec'd.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 86
  tests (was 83), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- SIEM queries can filter `spiffe_rejected` /
  `spiffe_suppressed` by allow-listed zone
  without regexing `detail`.
