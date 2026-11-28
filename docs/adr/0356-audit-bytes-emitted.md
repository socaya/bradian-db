# ADR 0356 — Structured `bytes_emitted` field on audit entries

## Status

Accepted. Closes the ADR 0355 follow-up by adding a
structured `bytes_emitted: Option<u64>` field so
operators find wire-byte-heavy statements with the
same `jq` ergonomics as `duration_ms` and
`rows_returned`.

## Context

ADR 0337 already computes the serialised payload size
(sum of column-name bytes plus per-cell byte cost)
for the memory-pressure admission gate. The number
was gated behind `if let Some(h) = &self.memory_pressure`
— if no harness was installed, it wasn't computed and
no field surfaced in audit. ADR 0355 called this out
as explicit follow-up work:

> **Bytes-emitted field.** The memory-pressure gate
> already computes the row-set byte cost at
> emission time; surfacing it on `execute_rows`
> would let operators find wire-byte-heavy queries
> without row-counting bias.

A SELECT returning few rows of large JSON documents
is wire-heavy; a SELECT returning many rows of tiny
Int64 cells is row-heavy. Both are useful to spot;
row counting alone catches only one.

## Decision

Two coordinated changes:

**1. `AuditEntry` field.**

```rust
/// ADR 0356 — payload bytes the wire handler
/// serialised for emission.
#[serde(default, skip_serializing_if = "Option::is_none")]
pub bytes_emitted: Option<u64>,
```

Present on `execute_rows` and `pressure_deny`
(the refusal case still knows the payload size it
was about to admit); absent on every other action.

**2. Wire handler.**

The payload-bytes calculation is hoisted above the
memory-pressure branch so it runs unconditionally
per `execute_rows`:

```rust
let payload_bytes: u64 =
    (columns.iter().map(|c| c.len()).sum::<usize>()
        + rows.iter().flatten()
            .map(wire_value_bytes).sum::<usize>()) as u64;
```

Memory pressure continues to consume the same
number (cast back to `usize`), so no admission
semantics change. `audit_record` grows a new
`bytes_emitted: Option<u64>` parameter plumbed
through all ten call sites.

## Scope

**In scope:**
- `bytes_emitted` on `AuditEntry` with
  `skip_serializing_if` and `#[serde(default)]`.
- Hoist the payload-bytes computation out of the
  memory-pressure branch so it's always available.
- Wire handler threads `Some(payload_bytes)` into
  `execute_rows` and `pressure_deny`; `None` into
  the eight other action sites.
- 2 new tests (77 wire tests total):
  1. `audit_bytes_emitted_is_populated_on_execute_rows`
     — a SELECT of two BIGINT rows audits a
     bounded `bytes_emitted` (lower bound guards
     the fix, upper bound catches runaway
     accounting); `execute_command`, `session_open`,
     `session_close` carry no `bytes_emitted`.
  2. `audit_bytes_emitted_populated_on_pressure_deny`
     — a tiny memory-pressure budget (4 bytes)
     against a 2-row SELECT triggers an
     `ErrorMsg(4)` and the audit entry records
     `bytes_emitted > budget`.

**Out of scope** (dedicated follow-up):
- **Per-column-type bytes breakdown.** `bytes_emitted`
  is a scalar; drilling down into Int64 vs String
  vs Decimal bytes-per-column is a separate
  observability slice.
- **Pre-emit byte estimation.** We compute bytes
  *after* building the per-cell `WireValue` vector,
  so memory-pressure admission is already past the
  allocation cost. A streaming estimator that
  could refuse *before* materialisation is out of
  scope — the current one-shot `RowSet` wire
  format forces materialisation anyway.

## Consequences

- An operator running
  `jq 'select(.bytes_emitted > 1048576) | .duration_ms, .target, .detail' audit.log`
  gets a list of wire-heavy statements with their
  timing, target, and SQL.
- JSONL stays forward- and backward-compatible.
- Workspace is green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`. 77 wire tests pass.
- Pre-existing `base_expression_bundle::cast_bad_target_rejected`
  failure remains unrelated.
