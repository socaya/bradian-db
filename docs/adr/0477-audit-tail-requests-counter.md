# ADR 0477 — Prometheus counter `audit_tail_requests_total`

## Status

Accepted.

## Context

The `/api/analytics/v1/audit/tail` endpoint
has grown into the primary operator interface
for SIEM/dashboard integration (31+ filter
params across ADRs 0387–0471). But there's
no `/metrics` signal for how often it's
being hit. A runaway dashboard polling every
second can turn the audit log into the hot
spot without any observable warning.

## Decision

Add one counter:

```
bradian_audit_tail_requests_total
```

- Bumps **inside** the handler, at entry,
  under `SeqCst` ordering.
- Pre-filter semantics: a call that matches
  zero entries after filtering still counts
  (the point is to measure endpoint load,
  not useful-result rate).
- 400s rejected at the extractor (ADR
  0472/0473) do NOT bump — those never
  reach the handler body.

### Why pre-filter, not response-based

An operator debugging "why is my audit log
busy" wants to know how many times the
endpoint was queried, not how many non-
empty responses it generated. Zero-match
tail calls still represent:

- Read I/O on the audit log file.
- Filter CPU across the 31-param matcher.
- A dashboard that's spinning without
  useful output (potentially misconfigured).

### Not per-filter-combination

Prometheus label cardinality would blow up
across 31 filters × many values. One scalar
counter tells operators "the endpoint is
hot"; they drill into dashboard configs or
server logs to find which caller.

### Not latency histogram

Separate ADR. Latency histograms need the
HdrHistogram infrastructure (ADR 0374
backlog); this slice is the simplest
observable.

## Three integration tests

- `audit_tail_requests_counter_bumps_on_every_call`
  — 3 successful calls → counter = 3.
- `audit_tail_requests_counter_bumps_on_zero_entry_returns`
  — `?principal=nobody` matches nothing but
  still counts (pre-filter witness).
- `audit_tail_requests_counter_does_not_bump_on_400`
  — ADR 0472 unknown-field 400 rejects at
  the extractor before the handler runs;
  counter stays 0.

118 audit_tail_endpoint tests pass (was 115).

## Scope

**In scope:**
- One new `AtomicU64` on `ServerState`.
- One `fetch_add` at the top of
  `audit_tail`.
- One HELP+TYPE+value block in `/metrics`.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **`audit_tail_duration_seconds`
  histogram.** Needs HdrHistogram
  (ADR 0374 backlog).
- **Per-caller rate** (would need caller
  attribution). Separate ADR; depends on
  the audit-rate-limit design (ADR 0428
  backlog).
- **Response-based counters** (match
  count, error count). Current audit
  entries + the 3xx/4xx counters cover
  this adequately.
- **Counter for /metrics itself.** The
  endpoint is scrape-read-only; no need
  to measure Prometheus scraping
  Prometheus.

## Consequences

- Workspace default build unchanged.
- `cargo test -p bradian-serving --test
  audit_tail_endpoint --locked` runs 118
  tests (was 115), all passing.
- `cargo test --workspace --locked`
  remains green; clippy clean; UI
  typecheck + 12 vitest tests pass.
- `/metrics` now exposes 11 auth+tail
  counters: 6 auth-rejection + 1 rewrite
  + 3 SPIFFE-partition + 1 tail-requests.
- Operators can alert on
  `rate(bradian_audit_tail_requests_total[5m])`
  to catch runaway dashboard polling before
  the audit log becomes contested.
