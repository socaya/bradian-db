# ADR 0385 — `stats_prometheus_response` HTTP helper

## Status

Accepted. Closes the "HTTP handler example" ADR 0375
follow-up:

> **HTTP handler.** The caller's choice (axum, hyper,
> warp, tokio-http). Example in the ADR body stays
> example-only.

The ADR body had a pseudo-example; operators who
copy-pasted it had to hunt for the right content-type
constant. This slice ships the concrete helper with a
documented axum snippet and an end-to-end test.

## Context

ADR 0375's `stats_prometheus()` returns a `String`.
Operators mounting it behind an HTTP framework also
need the standard Prometheus text exposition
media-type string (`text/plain; version=0.0.4`, per
Prometheus 2.0). Discovery is a mild friction point:
- Writing it as a literal invites typos and drift when
  Prometheus ever bumps the version suffix (unchanged
  since 2.0 but still a floating constant).
- The crate's current `/metrics` route hard-codes the
  string inline; copying that snippet is
  copy-paste-and-pray.

## Decision

Two tiny additions in `wire.rs`:

1. `pub const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4";`
2. `WireServer::stats_prometheus_response(&self) -> (String, &'static str)`

The method is a one-line wrapper around
`stats_prometheus()` returning the body paired with
the constant. Operators write two lines in their
axum handler:

```rust
async fn metrics(State(s): State<Arc<WireServer>>) -> impl IntoResponse {
    let (body, content_type) = s.stats_prometheus_response();
    ([(axum::http::header::CONTENT_TYPE, content_type)], body)
}
```

### Why not a built-in axum route helper

The crate's existing `/metrics` route serves a
different source — the analytical-engine
`MetricsRegistry` in `bradian-relational::metrics`.
Mounting `WireServer::stats_prometheus()` at the same
path would silently shadow it; adding a second route
would need `SharedState` to carry an `Arc<WireServer>`
reference. Both options are bigger than the operator
problem.

The helper + documented snippet lets operators mount
`WireServer` stats at `/wire/metrics` (or any path
they prefer) in their own router, next to whatever
other routes they already have. If a future slice
wants to unify both exposers into one `/metrics`
scrape, that's a separate opinionated wiring ADR.

## Scope

**In scope:**
- `PROMETHEUS_CONTENT_TYPE` constant.
- `stats_prometheus_response()` method on
  `WireServer`.
- Rustdoc with a copy-pasteable axum-handler snippet.
- 2 new tests (122 wire tests total):
  1. `stats_prometheus_response_returns_body_and_content_type`
     — unit: body equals the bare accessor; content-
     type equals the constant.
  2. `stats_prometheus_response_mounted_behind_axum_serves_a_scrape`
     — end-to-end: mount behind a real axum router,
     speak raw HTTP/1.1 over the socket (no reqwest
     dev-dep), verify `200 OK`, the Content-Type
     header, and at least one well-known metric in
     the body.

**Out of scope** (dedicated follow-ups):
- **Unifying with the analytical `/metrics`.** Changing
  `SharedState` to carry the `WireServer` so one
  scrape covers both sources. Separate wiring ADR.
- **OTLP exporter.** Protobuf wire format; separate
  adapter crate or feature-gate.
- **`healthz` probe.** A basic
  `stats_prometheus_response().0.contains("bradian_")`
  health check is a one-liner for operators;
  shipping a built-in isn't worth it.

## Consequences

- Operators drop in a two-line axum handler and
  Prometheus / Grafana / Datadog picks up the engine
  immediately — no content-type hunting.
- The constant is pinned via tests so a future
  refactor can't silently rename or re-version it.
- 122 wire tests pass; workspace green under
  `cargo clippy --workspace --all-targets --locked
  -- -D warnings`.
