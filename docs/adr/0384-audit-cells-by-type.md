# ADR 0384 — Per-type cell count on audit entries

## Status

Accepted. Closes the explicit ADR 0373 follow-up:

> **Cell-count-by-type.** Operators asking "how many
> Json cells were there" would need a count per
> type alongside bytes. Dual struct; low priority
> given bytes_by_type / rows_returned already give
> both totals.

Paired with ADR 0373's `bytes_by_type`, an operator
can now compute mean cell size per type from the audit
JSONL alone.

## Context

ADR 0373 shipped `bytes_by_type` — a per-WireType
breakdown of `bytes_emitted`. Useful but one-sided: it
tells an operator "the cost sits in Json" but not
"across how many cells". Two statements with
`bytes_by_type.json = 10_000_000` are very different:

- One row × 10 MB Json: parse-bound, allocation-heavy.
- 10,000 rows × 1 KB Json each: scan-bound.

The missing signal is the cell count per type. With
both bytes and cells per type, operators divide to get
mean cell size — the discriminating number.

## Decision

New `CellsByType` struct in
`bradian-security::audit`, shape identical to
`BytesByType`:

```rust
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CellsByType {
    #[serde(default, skip_serializing_if = "is_zero")] pub null:         u64,
    #[serde(default, skip_serializing_if = "is_zero")] pub bool:         u64,
    #[serde(default, skip_serializing_if = "is_zero")] pub int32:        u64,
    …
}
```

New `AuditEntry` field:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub cells_by_type: Option<CellsByType>,
```

Present whenever `bytes_by_type` is populated
(`execute_rows` + `pressure_deny`). Zero-valued
buckets omitted via the shared `is_zero` helper so the
JSONL stays compact.

### One-pass computation

The old `compute_bytes_by_type` is renamed to
`compute_by_type` and returns a `(BytesByType,
CellsByType)` tuple. The function walks the rows
once, bumping the byte bucket with the cell's
`wire_value_bytes` AND the cell bucket by 1 per
visit — same traversal cost as before.

### Why dual struct, not combined

A combined `BytesAndCellsByType { bytes: u64, cells:
u64 }` per WireType was tempting but the JSONL shape
would become `"int64": {"bytes": 32, "cells": 4}` —
less greppable. Keeping two parallel structs lets
operators query each independently:
`jq '.cells_by_type.json' audit.log` cleanly.

## Scope

**In scope:**
- `CellsByType` struct in `bradian-security`, re-exported.
- `cells_by_type: Option<CellsByType>` on `AuditEntry`.
- `WireAuditFields` builder gains `cells_by_type`.
- `compute_by_type(rows)` returns both in one pass.
- Both Execute-path call sites (`execute_rows` and
  `pressure_deny`) emit `cells_by_type: Some(...)`.
- 2 new tests (120 wire tests total):
  1. `audit_cells_by_type_counts_per_wire_type` —
     2-row 2-BIGINT SELECT produces
     `cells_by_type.int64 = 4` with every other key
     omitted; paired consistency check:
     `bytes_by_type.int64 / cells_by_type.int64 = 8`
     (the ADR 0338 wire byte cost of Int64).
  2. `audit_session_lifecycle_entries_still_omit_cells_by_type`
     — regression guard: `session_open` /
     `session_close` entries don't accidentally
     carry the new field.

**Out of scope** (dedicated follow-ups):
- **Per-column cell counts.** The ADR 0373
  `Vec<(String, BytesByType)>` idea extended to
  cells too. Same cardinality concern on wide
  tables; a planner-side tool is a better home.
- **Prometheus metric parity.** `bytes_by_type` isn't
  Prometheus-labeled either (cardinality), so
  neither is `cells_by_type`. Both live in the JSONL.

## Consequences

- `jq '.cells_by_type.json / 1' audit.log` combined
  with `jq '.bytes_by_type.json / 1'` gives mean
  Json cell size for every `execute_rows` entry.
- The ADR 0373 follow-up list loses the "cell count"
  item.
- Zero hot-path cost — same traversal walk as
  before, just one extra `+= 1` per cell per bucket.
- 120 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
