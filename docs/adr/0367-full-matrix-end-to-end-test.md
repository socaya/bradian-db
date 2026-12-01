# ADR 0367 — Full-matrix Execute observability test

## Status

Accepted. Closes the fourth and last §3 observation in
`REVIEW-ADR-0344-0361.md`:

> No end-to-end test exercises the full matrix:
> `(deadline=Some, large scan, memory-pressure installed,
> audit log installed)`. The individual axes are each
> tested; the interaction isn't. Worth one test.

With this slice, every unflagged observation in the review
doc is now shipped.

## Context

The Execute path through the wire handler has grown four
production observability knobs across ADRs 0337 → 0366:

- **Memory pressure** (ADR 0337) — admits/refuses the
  result-set payload bytes.
- **Audit log** (ADRs 0339, 0354–0359) — writes a
  JSONL entry with up to eight optional fields per
  action.
- **Client deadline** (ADRs 0357, 0358) — threads
  `deadline_ms` through the Execute frame AND the
  audit entry.
- **Typed result** (ADR 0366) — collapses the client-side
  reply match from 4 lines to 3.

Each axis has unit tests of its own. What's missing is a
test that installs **all four** at once and pins the
interaction. In particular:

1. When all four are installed and the statement
   succeeds, the audit entry's payload must carry every
   applicable field and omit every inapplicable one.
2. When memory pressure refuses the payload, the audit
   entry must still carry the *attempted* bytes and the
   client's deadline, but NOT `rows_returned` (nothing
   was emitted).

A silent regression on either shape would mean
operators see a diagnostic hole exactly when they need
it most — a refused query with no timing or size data,
or a successful query missing its fingerprint.

## Decision

Two new end-to-end tests in `wire.rs` (92 wire tests
total). Each installs memory pressure + audit + a
client deadline, then issues the SELECT through
`execute_typed_with_deadline` and asserts the
resulting audit entry's shape.

### Happy path

```rust
full_matrix_happy_path_populates_every_observability_field
```

- Memory pressure: 1 MiB budget (comfortable).
- Audit: temp file.
- Deadline: 5 000 ms.
- Statement: `SELECT id, value FROM t.public.items`
  (2 rows, both BIGINT).

Asserts the `execute_rows` audit entry has:

| Field              | Value / shape                               |
|--------------------|---------------------------------------------|
| `plan_fingerprint` | 64-char BLAKE3 hex                          |
| `detail`           | contains `rows=2`                           |
| `duration_ms`      | `< 5_000`                                   |
| `rows_returned`    | `Some(2)`                                   |
| `bytes_emitted`    | `> 0`                                       |
| `deadline_ms`      | `Some(5_000)`                               |
| `affected_rows`    | **absent**                                  |
| `cancel_cause`     | **absent**                                  |

### Pressure-refusal path

```rust
full_matrix_pressure_deny_carries_the_same_audit_shape_minus_row_count
```

- Memory pressure: 4-byte budget (guaranteed to refuse).
- Audit: temp file.
- Deadline: 5 000 ms.
- Same SELECT.

Asserts the typed reply is `ExecuteResult::Error { code: 4, .. }`
and the `pressure_deny` audit entry has:

| Field              | Value / shape                                      |
|--------------------|----------------------------------------------------|
| `plan_fingerprint` | 64-char BLAKE3 hex                                 |
| `duration_ms`      | present                                            |
| `bytes_emitted`    | `> 4` (what would have been emitted; exceeds budget)|
| `deadline_ms`      | `Some(5_000)`                                      |
| `rows_returned`    | **absent**                                         |
| `affected_rows`    | **absent**                                         |
| `cancel_cause`     | **absent**                                         |

## Scope

**In scope:**
- Two new end-to-end tests exercising the full matrix,
  one per success/refusal shape.
- Explicit assertions on every applicable field AND
  every inapplicable field (the latter catches field
  bleed between actions).

**Out of scope** (dedicated follow-ups):
- **Deadline-triggered cancel-cause attribution.** A
  deterministic test where the deadline actually fires
  (producing `cancel_cause: "deadline"` in the
  `session_cancel` entry) still needs the ADR 0362
  `cancellation-test-hooks` wiring at the wire layer,
  which today's handler doesn't expose to tests. Not
  in this slice.
- **Migration of the 79 legacy match sites to
  `execute_typed`.** ADR 0366 shipped the typed API
  additively; the migration is its own test-cleanup
  slice.

## Consequences

- Any future audit field addition that lands on the
  wrong action (e.g. a new DML field surfacing on
  `execute_rows`) fails one of these two tests loudly
  instead of drifting into the JSONL.
- The review document's §3 "unflagged gaps" section is
  now fully closed: 0362 (mid-scan cancel harness),
  0364 (audit fields builder), 0365 (deadline guard),
  0366 (typed result), 0367 (full-matrix test).
- 92 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
