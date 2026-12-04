# ADR 0381 — Prometheus per-principal label metrics

## Status

Accepted. Closes the explicit ADR 0375 follow-up:

> **Per-principal labels.** Cardinality risk in a
> multi-tenant deployment. Needs a bounded-cardinality
> decision before shipping.

ADR 0380's `PrincipalRegistry` provides the bounded
cardinality. This slice adds four new Prometheus
metrics that expose the per-principal counters.

## Context

ADR 0379 shipped `WireServer::stats_by_principal()` as
a Rust API; ADR 0375's Prometheus adapter stayed
aggregate-only because per-principal labels could
explode cardinality in a multi-tenant deployment with
rotating tokens. ADR 0380 then capped the per-principal
map at a configurable `max_tracked_principals` (default
1024), removing the blocker.

## Decision

### Separate metric names, not label addition

The straightforward approach would be to add a
`principal="…"` label to the existing aggregate
metrics (`bradian_executes_total` etc.). That's a
breaking change for scrapers: the same observation now
appears once per principal, and a query that already
counted the metric would double-count if it also
summed across principals. Prometheus convention is that
a metric is either labeled or not — not both.

Instead, add four parallel per-principal metrics with
their own names:

```
# HELP bradian_executes_by_principal_total …
# TYPE bradian_executes_by_principal_total counter
bradian_executes_by_principal_total{principal="alice",status="ok"} 42
bradian_executes_by_principal_total{principal="alice",status="err"} 3
bradian_executes_by_principal_total{principal="bob",status="ok"} 7
…
bradian_execute_duration_us_by_principal_total{principal="alice"} 1234567
bradian_execute_bytes_emitted_by_principal_total{principal="alice"} 89012
bradian_execute_rows_returned_by_principal_total{principal="alice"} 150
```

The aggregate `bradian_executes_total{status="ok"}`
etc. are unchanged. Scrapers that sum the per-principal
metric with `sum by ()` get the same number as the
aggregate — but they're distinct series and can't
accidentally double-count.

### Label-value escaping

Prometheus text exposition format §4.1 requires label
values to escape `\\`, `"`, and newlines. New
`escape_prom_label(&str) -> String` handles the three
replacements; UTF-8 passes through unchanged. A
mischievous principal name like `mal"icious\name`
emits as `principal="mal\"icious\\name"`.

### Cardinality bound

Each new metric emits one series per principal. With
the default ADR 0380 cap of 1024:

- `bradian_executes_by_principal_total`:
  up to 1024 × 2 statuses = 2048 series.
- Each of the other three:
  up to 1024 series.
- Total: ~5120 extra series per scrape.

For comparison, kube-state-metrics emits tens of
thousands of series per node. 5K is small, and the
operator controls the cap.

### No opt-out flag

Deliberately no `with_per_principal_metrics(false)`
builder — the cap is the knob. An operator who truly
wants aggregate-only can `with_max_tracked_principals(1)`
to keep the per-principal section trivial.

## Scope

**In scope:**
- Four new per-principal metrics with HELP + TYPE
  headers, emitted after the existing aggregates.
- `escape_prom_label` helper for Prometheus §4.1
  label-value escaping.
- 3 new tests (115 wire tests total):
  1. `stats_prometheus_emits_per_principal_lines_after_activity`
     — fresh server emits the HELP/TYPE but no samples
     for the per-principal metrics; after one SELECT,
     the "anonymous" sample appears with the right
     counts.
  2. `escape_prom_label_escapes_backslash_quote_and_newline`
     — unit test for the three special-case escapes;
     plain ASCII and UTF-8 pass through.
  3. `stats_prometheus_escapes_principal_names_with_quotes`
     — end-to-end: a principal called `mal"icious\name`
     emits as `principal="mal\"icious\\name"` in the
     scrape output.

**Out of scope** (dedicated follow-ups):
- **An opt-out flag.** Operators adjust the cap
  instead.
- **Per-tile histograms** (p50/p95/p99 of `duration_us`
  per principal). Would need a bounded-memory sketch
  per principal; multiplies memory cost by the cap.
  Separate slice if a real consumer appears.
- **OTLP / OpenMetrics exporter.** Prometheus is the
  lingua franca; OTLP is a protobuf wire format and
  a dedicated adapter.

## Consequences

- Operators with multi-tenant deployments can rank
  callers by load, latency, and payload size from
  their existing Prometheus / Grafana stacks.
- Cardinality is bounded by ADR 0380's cap.
- JSON Lines format stays unchanged — this ADR is
  purely about the `/metrics` text output.
- 115 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
