# ADR 0375 — Prometheus text exposition for `WireServer`

## Status

Accepted. Closes the explicit ADR 0374 follow-up:

> **`/metrics` endpoint.** `stats()` is the primitive;
> wiring it into Prometheus text or OTLP is a separate
> adapter.

Not an HTTP server; just the string formatter. Operators
mount it behind their own HTTP handler and get a real
`/metrics` endpoint their existing Prometheus / Grafana
stack can scrape.

## Context

ADR 0374 shipped `WireServer::stats() -> WireServerStats`
with five cumulative AtomicU64 counters. Useful as a Rust
API; useless to Prometheus, VictoriaMetrics, OTLP, or any
operator's existing observability stack. Those consumers
speak the Prometheus text exposition format (format
§4.1): `# HELP`, `# TYPE`, one sample per line.

Writing the formatting adapter outside this crate would
mean every downstream project duplicates the metric
names + types + help strings. Having it here means the
server's own tests pin the metric shape so a future
counter rename can't silently drift the endpoint.

## Decision

Add `WireServer::stats_prometheus() -> String`:

```rust
pub fn stats_prometheus(&self) -> String;
```

Caller mounts it behind their own HTTP handler:

```rust,ignore
async fn metrics(State(s): State<Arc<WireServer>>) -> String {
    s.stats_prometheus()
}
```

The emitted text covers six metrics:

| Metric                                      | Type    | Labels          | Source                                |
|---------------------------------------------|---------|-----------------|---------------------------------------|
| `bradian_executes_total`                    | counter | `status=ok|err` | ADR 0374 `executes_ok` / `executes_err` |
| `bradian_execute_duration_us_total`         | counter | —               | ADR 0374 `duration_us_total`          |
| `bradian_execute_bytes_emitted_total`       | counter | —               | ADR 0374 `bytes_emitted_total`        |
| `bradian_execute_rows_returned_total`       | counter | —               | ADR 0374 `rows_returned_total`        |
| `bradian_sessions_active`                   | gauge   | —               | len of session registry               |
| `bradian_sessions_in_execute`               | gauge   | —               | count of sessions with `in_execute`   |

Every metric carries `# HELP` and `# TYPE` lines so
scrapers parse unambiguously.

### Session gauges

The two gauges are computed from the ADR 0346 / 0368
cancellations registry under a single lock acquisition
— snapshot `len()` + filter for `in_execute` in one
pass. Operators can tell "we have N open sessions and K
of them are running SQL right now".

### Label cardinality

`status=ok|err` is the only label used, and it's
bounded to two values. No per-session or per-principal
labels — those would explode cardinality in a
multi-tenant deployment.

### No deadline sanity

No units label (Prometheus best-practice is to encode
units in the metric name — `_us_total`, `_bytes_total`
— which these do).

## Scope

**In scope:**
- `stats_prometheus(&self) -> String`.
- Six metrics with HELP + TYPE + samples.
- 2 new tests (107 wire tests total):
  1. `stats_prometheus_on_a_fresh_server_emits_zeros_and_valid_format`
     — every metric name present with HELP + TYPE
     lines; all counters / gauges at zero.
  2. `stats_prometheus_reflects_counters_and_live_sessions`
     — after one SELECT + one INSERT with a live
     client: `executes_total{status="ok"} 2`,
     `sessions_active 1`, `rows_returned_total 2`,
     `duration_us_total > 0`.

**Out of scope** (dedicated follow-ups):
- **HTTP handler.** The caller's choice (axum, hyper,
  warp, tokio-http). Example in the ADR body stays
  example-only.
- **OTLP exporter.** Different protocol (gRPC +
  protobuf). Separate adapter.
- **Per-principal labels.** Cardinality risk in a
  multi-tenant deployment. Needs a bounded-cardinality
  decision before shipping.
- **Histogram metrics for duration / bytes.** Needs
  the ADR 0374 "per-tile sketches" primitive first.
- **Exemplars** (Prometheus exemplars tying a bucket
  to a trace ID). Nice to have; needs the OpenTelemetry
  wiring that doesn't exist yet.

## Consequences

- Operators drop in a four-line HTTP handler and
  Prometheus / Grafana / Datadog pick up the engine
  immediately.
- Metric names and types are owned by the crate; a
  future refactor can't silently rename them because
  the ADR 0375 test matrix pins the shape.
- Hot-path cost: `stats_prometheus` runs one
  `WireServer::stats()` (5 atomic loads) + one
  registry mutex acquire (snapshot + filter). Not
  on the data path; scraped every few seconds in
  practice.
- 107 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
