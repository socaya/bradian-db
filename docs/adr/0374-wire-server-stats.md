# ADR 0374 — `WireServer::stats()` cumulative counters

## Status

Accepted. Closes the explicit ADR 0370 follow-up:

> **Statement duration histograms.** Operators asking
> "what's the p95 statement duration" want a sketch over
> time. The audit log's `duration_ms` field can feed
> that; a sketch primitive on `WireServer` is a separate
> observability slice.

Not a full HDR histogram — this slice ships the smallest
useful primitive: five cumulative `AtomicU64` counters
operators can read with `stats()` to compute mean
duration, throughput, error rate, and mean payload size.

## Context

The audit JSONL already carries every per-Execute signal
an operator could want (`duration_us`, `bytes_emitted`,
`rows_returned`, `bytes_by_type`). Computing cumulative
stats from it means parsing the log file. Fine for
offline analysis, wrong for a liveness probe or a
`/metrics` endpoint that runs every N seconds.

The fix is a tiny set of atomic counters on `WireServer`,
incremented at every Execute exit. Operators snapshot
them, divide, and move on. For percentiles a real sketch
(HDR / t-digest) is still a dedicated follow-up.

## Decision

Five `AtomicU64` counters inside a private
`ServerCounters` struct, held in an `Arc<ServerCounters>`
field on `WireServer`:

```rust
pub(crate) struct ServerCounters {
    pub(crate) executes_ok:         AtomicU64,
    pub(crate) executes_err:        AtomicU64,
    pub(crate) duration_us_total:   AtomicU64,
    pub(crate) bytes_emitted_total: AtomicU64,
    pub(crate) rows_returned_total: AtomicU64,
}
```

Public snapshot:

```rust
pub struct WireServerStats {
    pub executes_ok:         u64,
    pub executes_err:        u64,
    pub duration_us_total:   u64,
    pub bytes_emitted_total: u64,
    pub rows_returned_total: u64,
}

impl WireServer {
    pub fn stats(&self) -> WireServerStats;
}
```

Five SeqCst loads inside `stats()`; per-counter
consistency is guaranteed, cross-counter is not (bounded
skew is one Execute's worth of time — operators
reading cumulative counters don't care).

### Increment sites

Every Execute exit path bumps the right counters from
the same `Instant` sample the audit entry's
`duration_us` field uses:

| Exit                 | `executes_ok` | `executes_err` | `duration_us` | `bytes_emitted` | `rows_returned` |
|----------------------|:-------------:|:--------------:|:-------------:|:---------------:|:---------------:|
| `execute_rows`       | +1            | —              | +N µs         | +payload_bytes  | +rows_returned  |
| `execute_command`    | +1            | —              | +N µs         | —               | —               |
| `execute_error`      | —             | +1             | +N µs         | —               | —               |
| `pressure_deny`      | —             | +1             | +N µs         | —               | —               |
| `authz_deny`         | —             | —              | —             | —               | —               |

`authz_deny` is explicitly NOT counted — it's a
pre-execution refusal that doesn't represent work the
server did. (Operators wanting authz rates can `jq`
the audit log; they're a security signal, not a
performance one.)

### Operator queries

```rust
let s = server.stats();
let total = s.executes_ok + s.executes_err;
let mean_us        = if total > 0 { s.duration_us_total / total } else { 0 };
let error_rate     = if total > 0 { s.executes_err as f64 / total as f64 } else { 0.0 };
let mean_bytes     = if s.executes_ok > 0 { s.bytes_emitted_total / s.executes_ok } else { 0 };
let mean_rows_sel  = /* approximate; execute_command contributes 0 to rows */;
```

## Scope

**In scope:**
- `ServerCounters` (crate-private) + `WireServerStats`
  (public).
- `stats()` method on `WireServer`.
- Increments at the five Execute exit sites with the
  documented contributions.
- 3 new tests (105 wire tests total):
  1. `stats_accumulates_executes_bytes_rows_duration` —
     fresh server reports zeros; SELECT + INSERT bumps
     `executes_ok` to 2, duration positive, SELECT
     contributes bytes + rows, INSERT contributes
     neither.
  2. `stats_counts_execute_error_as_err` — unknown-
     table SELECT bumps `executes_err` and duration
     only.
  3. `stats_counts_pressure_deny_as_err` — tight
     memory-pressure budget bumps `executes_err` on
     refusal.

**Out of scope** (dedicated follow-ups):
- **Per-tile sketches (p50/p95/p99).** A proper HDR
  histogram or t-digest for `duration_us`. Needs a
  bounded-memory sketch primitive and either a
  shared Mutex or a lock-free sketch (quanta /
  quanta_histogram crates). Separate slice.
- **Per-principal stats.** The current counters are
  server-wide; splitting by principal would need
  interior mutability on `SessionState` or a sibling
  map. Separate observability slice.
- **`/metrics` endpoint.** `stats()` is the primitive;
  wiring it into Prometheus text or OTLP is a
  separate adapter.
- **Reset primitive.** Current counters are
  monotonic. Operators running integration tests may
  want `stats_reset()`. Easy addition; deferred to
  when there's a concrete consumer.

## Consequences

- Admin code and `/metrics` adapters have a
  constant-time snapshot API — no audit-log
  scanning required for "how many queries have we
  served and how long did they take, cumulative".
- Hot-path cost per Execute: 2-4 SeqCst
  `fetch_add`s (depending on exit shape). Below
  the noise floor of the SQL itself.
- 105 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
