# ADR 0386 — Unified analytical + wire `/metrics`

## Status

Accepted. Closes the explicit ADR 0385 follow-up:

> **Unifying with the analytical `/metrics`.** Changing
> `SharedState` to carry the `WireServer` so one scrape
> covers both sources. Separate wiring ADR.

The axum `/metrics` endpoint now concatenates the
analytical-engine `MetricsRegistry` output with the
wire-server exposition when a `WireServer` is attached.
Operators scrape one URL and get both sources.

## Context

Before this slice the HTTP serving layer had two
separate Prometheus-shaped sources:

1. `state.metrics` — `bradian_relational::metrics::MetricsRegistry`
   (analytical engine). Already wired behind the public
   `/metrics` route (ADR 0169).
2. `WireServer::stats_prometheus()` — ADRs 0375 /
   0381 / 0382 / 0384 counters. Exposed through
   the ADR 0385 `stats_prometheus_response` helper
   but not wired into the server's router.

A deployment running both would need to mount two
scrape endpoints, double the Prometheus config, and
remember to re-check the two sources in Grafana. One
`/metrics` with both bodies solves that.

## Decision

### `ServerState::wire_server`

New optional field:

```rust
pub wire_server: RwLock<Option<Arc<crate::wire::WireServer>>>,
```

Plus a builder-style method:

```rust
pub fn attach_wire_server(&self, server: Arc<WireServer>);
```

`RwLock<Option<_>>` instead of a constructor parameter
so pre-0386 call sites that don't care about wire
metrics keep working. Attachment is a runtime decision
— operators who build the `AnalyticsEngine` first and
the `WireServer` second can still wire them together.

### `/metrics` concatenation

The route handler reads the analytical body, appends
a newline if needed, appends the wire body:

```rust
let mut body = state.metrics.render_prometheus();
if let Some(wire) = state.wire_server.read().as_ref() {
    if !body.is_empty() && !body.ends_with('\n') { body.push('\n'); }
    body.push_str(&wire.stats_prometheus());
}
```

The newline guard lets the two bodies parse cleanly
if the analytical registry happened to be empty or
didn't end in a newline. Content-Type uses the
shared ADR 0385 `PROMETHEUS_CONTENT_TYPE` constant so
a future version bump touches one place.

## Scope

**In scope:**
- `ServerState::wire_server` field (`RwLock<Option<Arc<WireServer>>>`)
  + `attach_wire_server` method.
- Route handler concatenation + the newline guard.
- 2 new tests (6 total in `tests/metrics_endpoint.rs`):
  1. `metrics_endpoint_includes_wire_server_lines_when_attached`
     — attach a wire server, assert both the
     analytical `sql_queries` counter AND the wire
     `bradian_executes_total` HELP lines appear
     in the same body.
  2. `metrics_endpoint_without_attached_wire_server_omits_wire_half`
     — pre-0386 deployments that never attach a
     wire server see the analytical body only,
     unchanged.

**Out of scope** (dedicated follow-ups):
- **Shared metric names across the two sources.**
  Right now `sql_queries` (analytical) and
  `bradian_executes_total` (wire) count conceptually
  similar things. Reconciling the taxonomy is a
  separate naming ADR.
- **OpenMetrics format.** Prometheus text format
  §4.1 is the lingua franca; OpenMetrics is a strict
  superset. Switching the content-type is a separate
  adapter decision.
- **Per-endpoint auth.** `/metrics` is deliberately
  public. If a deployment wants to gate it, that's a
  router-wiring change, not a metric-content change.

## Consequences

- Operators scrape one URL and get both sources.
- The ADR 0385 `stats_prometheus_response` helper
  stays — operators who want a *separate* wire-only
  endpoint (e.g. a different scrape interval) can
  still mount it at a dedicated path without the
  analytical body attached.
- Workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`; 6 metrics-endpoint tests pass,
  122 wire tests pass.
