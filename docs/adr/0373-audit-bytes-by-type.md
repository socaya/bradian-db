# ADR 0373 — Per-type `bytes_emitted` breakdown

## Status

Accepted. Closes the explicit ADR 0356 follow-up:

> **Per-column-type bytes breakdown.** `bytes_emitted`
> is a scalar; per-column cost hides whether a slow
> result set was one giant JSON cell or a million
> small ints.

An operator looking at a 50 MB `execute_rows` entry can
now tell at a glance whether it's one 50 MB JSON column
or ten million `Int64` cells.

## Context

ADR 0356 shipped `bytes_emitted` on every `execute_rows`
and `pressure_deny` audit entry. The scalar answers
"how big" but not "where". Two statements with the
same `bytes_emitted: 10_000_000` can have very
different performance characteristics:

- 10,000 rows × 1,000-byte `Json` cells → maybe
  serialization-bound, maybe memory-bound.
- 1,250,000 rows × 8-byte `Int64` cells → likely
  scan-bound.

Operators chasing either case have to pull the actual
rows before they know which one they have. A
per-`WireType` breakdown gives them that signal in the
audit entry directly.

## Decision

New `BytesByType` struct in `bradian-security::audit`
with one `u64` per `WireType`:

```rust
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BytesByType {
    #[serde(default, skip_serializing_if = "is_zero")] pub null:         u64,
    #[serde(default, skip_serializing_if = "is_zero")] pub bool:         u64,
    #[serde(default, skip_serializing_if = "is_zero")] pub int32:        u64,
    #[serde(default, skip_serializing_if = "is_zero")] pub int64:        u64,
    #[serde(default, skip_serializing_if = "is_zero")] pub decimal:      u64,
    #[serde(default, skip_serializing_if = "is_zero")] pub string:       u64,
    #[serde(default, skip_serializing_if = "is_zero")] pub timestamp_tz: u64,
    #[serde(default, skip_serializing_if = "is_zero")] pub uuid:         u64,
    #[serde(default, skip_serializing_if = "is_zero")] pub json:         u64,
}
```

Zero-valued buckets are omitted from the JSONL via
`skip_serializing_if`. A result set with only `Int64`
cells produces `"bytes_by_type":{"int64":24}` — tight.

New `AuditEntry` field:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub bytes_by_type: Option<BytesByType>,
```

Present whenever `bytes_emitted` is populated:
`execute_rows` and `pressure_deny`. Absent on every
other action.

### Hot-path cost

`compute_bytes_by_type(&rows)` runs one pass over the
result set — the same pass `wire_value_bytes` already
walks for the scalar `bytes_emitted`. Nine
`AtomicU64`-sized accumulators; no allocations. Execute
latency impact is below the noise floor of the SQL
itself.

### Why fixed-field struct over `HashMap<String, u64>`

The `WireType` set is closed (nine variants). A struct
gives type-safe access (`entry.bytes_by_type.int64`
vs `entry.bytes_by_type.get("int64")`), round-trips
through serde without heap allocation, and makes the
JSONL readable (`{"int64":24}` vs
`{"int64":24,"int32":0,"bool":0,…}`).

## Scope

**In scope:**
- `BytesByType` struct with nine `u64` fields;
  `skip_serializing_if` on each; re-exported from
  `bradian_security`.
- `bytes_by_type: Option<BytesByType>` on `AuditEntry`.
- `bytes_by_type: Option<BytesByType>` on the wire
  handler's `WireAuditFields` builder.
- `compute_bytes_by_type(rows)` helper.
- Call sites: `execute_rows` and `pressure_deny` both
  populate `bytes_by_type: Some(...)`.
- 2 new tests (102 wire tests total):
  1. `audit_bytes_by_type_breaks_down_payload_by_wire_type`
     — 2-row BIGINT SELECT produces
     `bytes_by_type.int64 == 32` and every other key
     is omitted from the JSONL.
  2. `audit_session_lifecycle_entries_still_omit_bytes_by_type`
     — regression guard: the new field doesn't
     accidentally land on `session_open` /
     `session_close`.

**Out of scope** (dedicated follow-ups):
- **Per-column breakdown.** Would be `Vec<(String,
  BytesByType)>` or similar. Blows up JSONL size for
  wide tables; useful only for query-plan
  investigation which the planner tooling already
  covers. Separate slice.
- **Cell-count-by-type.** Operators asking "how
  many Json cells were there" would need a count per
  type alongside bytes. Dual struct; low priority
  given bytes_by_type / rows_returned already give
  both totals.

## Consequences

- An operator running
  `jq 'select(.action == "execute_rows") | {target, bytes_emitted, bytes_by_type}' audit.log`
  gets a precise breakdown with per-type distribution
  for every result set.
- JSONL stays compact: empty buckets omit via
  `skip_serializing_if`; a typical BIGINT-only SELECT
  adds just `"bytes_by_type":{"int64":N}` to the
  entry.
- 102 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
