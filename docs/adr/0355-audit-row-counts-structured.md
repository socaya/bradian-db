# ADR 0355 — Structured row-count fields on audit entries

## Status

Accepted. Promotes `rows_returned` (for SELECT) and
`affected_rows` (for DML) from free-text embeddings
inside the `detail` string to first-class structured
`Option<u64>` fields on `AuditEntry`. Operators can
now sort/filter the JSONL by row count via `jq`
without text parsing.

## Context

ADR 0339 shipped the audit log and encoded result
size inside the free-form `detail` field:

- `execute_rows` → `"rows=2; sql=SELECT …"`
- `execute_command` → `"affected=1; sql=INSERT …"`

To find the five largest result sets, an operator had
to parse those strings. ADR 0354 added structured
`duration_ms`; this slice gives row counts the same
treatment.

## Decision

Two new optional fields on
`bradian_security::AuditEntry`:

```rust
/// ADR 0355 — count of rows emitted by a SELECT.
#[serde(default, skip_serializing_if = "Option::is_none")]
pub rows_returned: Option<u64>,
/// ADR 0355 — count of rows affected by INSERT / UPDATE / DELETE.
#[serde(default, skip_serializing_if = "Option::is_none")]
pub affected_rows: Option<u64>,
```

Shape rules:

- `rows_returned` is present only on `execute_rows`
  entries.
- `affected_rows` is present only on `execute_command`
  entries.
- Both fields are absent on `authz_deny`,
  `pressure_deny`, `execute_error`, `session_open`,
  `session_close`, `session_cancel` — none of those
  actions have a meaningful row count.

The free-text `detail` string is preserved for
back-compat (existing operator queries that parse it
continue to work); it is no longer the authoritative
source.

## Scope

**In scope:**
- `rows_returned` and `affected_rows` on
  `AuditEntry` with `skip_serializing_if` for JSONL
  compactness and `#[serde(default)]` for
  forward/backward parse compatibility.
- Wire handler threads both fields through
  `audit_record(...)`: `Some(rows_returned as u64)`
  on `execute_rows`, `Some(affected)` on
  `execute_command`, `None` elsewhere.
- 2 new tests:
  1. `audit::tests::row_count_fields_round_trip_structurally`
     — JSON contains the right field on the right
     action and omits it on the other; round-trip
     deserialise preserves the shape.
  2. `wire::tests::audit_rows_returned_and_affected_rows_are_structured_per_action`
     — end-to-end: a SELECT of 2 rows reports
     `rows_returned == 2` with no `affected_rows`;
     an INSERT of 1 row reports `affected_rows == 1`
     with no `rows_returned`; `session_open` /
     `session_close` carry neither.

**Out of scope** (dedicated follow-ups):
- **Bytes-emitted field.** The memory-pressure gate
  already computes the row-set byte cost at
  emission time; surfacing it on `execute_rows`
  would let operators find wire-byte-heavy queries
  without row-counting bias. Separate slice.
- **Per-row-type counts.** A single statement can
  stream Null / Int64 / String cells of varying
  cost; richer per-column accounting is out of
  scope.

## Consequences

- An operator running
  `jq 'select(.rows_returned > 1000) | .duration_ms, .detail' audit.log`
  gets a precise list of big-result queries with
  their timing and SQL.
- JSONL stays forward- and backward-compatible: old
  readers ignore unknown fields; new readers
  tolerate their absence.
- Workspace is green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`. 75 wire tests pass; 81 security
  tests pass.
- Pre-existing `base_expression_bundle::cast_bad_target_rejected`
  failure remains unrelated.
