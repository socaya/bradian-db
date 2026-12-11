# ADR 0404 — Chunked transfer on `/wire/v1/stream`

## Status

Accepted. Partial closure of the ADR 0395 §Scope
"HTTP `/wire/v1/stream` rewrite to
`Body::from_stream` + `mpsc`" follow-up — the
transport half is done; backpressure via mpsc +
`spawn_blocking` is deliberately deferred until the
engine is lazy (replaces the ADR 0399 shim).

## Context

ADR 0395 shipped the NDJSON streaming endpoint by
assembling a `Vec<u8>` of all frames and calling
`Body::from(body)`. Axum converts a `Vec<u8>` body
to a Content-Length response: the browser waits
for the full body to arrive before it can parse
the first frame. §Scope flagged:

> **Chunked transfer-encoding tuning.** Axum
> currently concats the whole body before writing;
> switching to `Body::from_stream` with a
> per-frame mpsc would flush each frame
> independently and reduce peak buffer size
> further. Deferred.

Operators streaming a 50_000-row result set see no
response rendering progress on the browser side —
even though the server has the data, it ships
only on body completion. That's a UX regression
compared to true chunked streaming.

## Decision

Collect frames into a `Vec<WireStreamFrame>` (as
before) but build the response via
`futures_util::stream::iter` + `Body::from_stream`:

```rust
fn ndjson_response(frames: Vec<WireStreamFrame>) -> Response {
    let chunks: Vec<Result<Bytes, Infallible>> = frames.into_iter()
        .map(|frame| {
            let mut line = serde_json::to_vec(&frame).unwrap();
            line.push(b'\n');
            Ok(Bytes::from(line))
        })
        .collect();
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/x-ndjson")
        .body(Body::from_stream(futures_util::stream::iter(chunks)))
        .unwrap()
}
```

Each frame becomes its own HTTP transfer-encoding
chunk. Axum writes chunks as they're pulled from
the stream, so the browser can parse the header +
first rows as soon as they land instead of waiting
for the full body.

### What the ADR DOES

- Removes `Content-Length` from the response
  envelope.
- Introduces `Transfer-Encoding: chunked`.
- Delivers one HTTP chunk per NDJSON frame.
- Lets client-side readers (`fetch` + `ReadableStream`)
  process the header + first row before the full
  response body arrives.

### What the ADR does NOT do

- **Peak server memory is unchanged.** The engine
  still materializes `SqlResultSet::Rows` via
  `execute_with_control`; the full frame list
  still lives in memory before `ndjson_response`
  returns. True incremental scan remains a
  separate follow-up tracked by ADR 0399.
- **No backpressure.** `stream::iter` yields
  chunks as fast as axum can take them, so the
  browser's read speed doesn't gate the server's
  serialization rate. A proper mpsc + spawn_blocking
  worker would wire backpressure in — intentionally
  deferred since the benefit only lands when the
  engine itself streams.

### Why not spawn_blocking + mpsc today

The handler's current linear flow (engine → build
frames → return response) would need to be split
into (engine → push frames into mpsc) + (handler
returns the stream from the receiver) — moving all
audit, pressure-deny, and cancel-cause attribution
logic into the worker. That refactor is the right
shape once the engine is lazy; shipping it today
over a materialized engine is a layer of
complexity that buys no additional benefit — the
server-side memory profile is dominated by the
materialized Vec, not the response buffer.

## One new integration test

Added to `crates/bradian-serving/tests/wire_stream_endpoint.rs`:

- `stream_response_is_chunked_transfer_encoding_not_content_length`
  — assert the response carries NO Content-Length
  header; axum's Body::from_stream path emits
  Transfer-Encoding: chunked by default. The
  pre-0404 Body::from(Vec<u8>) path emitted
  Content-Length; this test guards the new
  behaviour.

All 7 existing stream tests continue to pass
(semantics unchanged — just the transport layer).

## Scope

**In scope:**
- One workspace dep add: `futures-util = "0.3"
  { default-features = false, features = ["std"] }`.
- One crate dep add: `bradian-serving/Cargo.toml`
  gets `futures-util = { workspace = true }`.
- `ndjson_response` signature changes from
  `(Vec<u8>)` to `(Vec<WireStreamFrame>)`; helper
  `push` closure now stores frames instead of
  bytes.
- One new integration test.

**Out of scope — still-open follow-ups:**
- **True incremental scan** (ADR 0399 shim
  replacement). The engine still materializes
  above us.
- **mpsc + spawn_blocking worker.** The right
  shape once the engine streams; cosmetic until
  then.
- **TCP wire path chunked writes.** The TCP wire
  handler already writes frame-by-frame (not a
  Content-Length concern); no change needed.
- **Client-side progressive rendering in the
  Studio.** The existing `streamSql` async
  generator already handles per-frame arrival;
  the Query Workbench shows a "streaming" pill
  until the end frame arrives, which pairs with
  the new chunked transfer for a visible
  improvement on real result sets.

## Consequences

- Workspace-wide default build unchanged; one new
  explicit dep (`futures-util`) that was already
  transitively present.
- `cargo test -p bradian-serving --test
  wire_stream_endpoint --locked` runs 8 tests
  (was 7), all passing.
- `cargo test --workspace --locked` remains green;
  clippy clean.
- Operators streaming large result sets now see
  progressive browser rendering. Server-side
  memory profile unchanged; the real memory win
  waits on the engine-lazy ADR.
