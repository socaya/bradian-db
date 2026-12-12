# ADR 0441 — Prometheus counters for bearer 401 and non-admin 403

## Status

Accepted. Closes the "Prometheus counter for
bearer_401_total / role_403_total" follow-up
from ADR 0440 §Scope.

## Context

ADR 0424 added `bradian_spiffe_rejected_total`
for the SPIFFE strict-mode 403 path. ADR 0425
added `bradian_spiffe_suppressed_total` for the
fail-soft URI-drop path. Both let operators
alert on `rate()` without parsing audit
JSONL.

ADR 0440 shipped typed 401/403 bodies for the
bearer-token and non-admin-role paths but
deferred counters. Operators dashboarding
"where are my rejections coming from" still
have to grep audit logs to split bearer
rejections from SPIFFE rejections.

## Decision

Add two independent atomic counters mirroring
the ADR 0424/0425 shape:

| Counter | Bumps on |
| --- | --- |
| `bradian_bearer_unauthorized_total` | every ADR 0440 401 (missing or invalid bearer) |
| `bradian_forbidden_non_admin_total` | every ADR 0440 403 (valid bearer, non-admin role) |

Both surface on `/metrics` with HELP +
TYPE declarations.

### Why not merge the two sub-cases of bearer 401?

The ADR 0440 body distinguishes missing from
invalid via the message; both share `code:
"unauthorized"` and both bump the same
counter. Operators that need the sub-case
breakdown already have the body; a split
counter would mean two metrics most
dashboards wouldn't bother with. If a
real need emerges a future ADR can split it
(same shape as ADR 0425 splitting SPIFFE
reject vs suppress).

### Why a separate counter from SPIFFE?

The two gates have different operational
causes:
- `spiffe_rejected_total` = untrusted trust
  domain forwarded by Envoy / nginx.
- `forbidden_non_admin_total` = correctly
  authenticated principal using the wrong
  role.
Merging them would mask credential-role
misconfiguration under trust-domain noise.

### No audit entry

Same reasoning as ADR 0440 §Scope: bearer
401s under probe / health-check load would
spam audit. Counters are the lightweight
observable; audit on bearer 401s needs the
dedup + rate-limit design from ADR 0428.

## Three integration tests

- `bearer_unauthorized_counter_bumps_on_missing_and_invalid`
  — fire a missing-header + invalid-token
  request; scrape `/metrics`; assert counter
  is 2 and `forbidden_non_admin_total` stays
  at 0.
- `forbidden_non_admin_counter_bumps_on_analyst_token`
  — register an `Analyst` principal, fire
  three requests with its token; counter is
  3; `bearer_unauthorized_total` stays at 0
  (tokens resolved, just to the wrong role).
- `admin_success_does_not_bump_any_adr_0441_counter`
  — baseline witness: a successful admin
  request leaves both counters at 0.

59 wire_execute_endpoint tests pass (was 56).

## Scope

**In scope:**
- Two new `AtomicU64` fields on `ServerState`.
- Two counter bumps in
  `auth::require_bootstrap_admin`.
- Two HELP+TYPE+value blocks in `/metrics`.
- Three integration tests.

**Out of scope — explicit follow-ups:**
- **Split `bearer_unauthorized` into
  `missing` vs `invalid`.** Same reasoning as
  ADR 0440 §Scope; deferred until needed.
- **Cause/source labels on the bearer
  counter** (noted in ADR 0424/0425
  deferrals). Prometheus label cardinality
  design still open.
- **Audit entry on bearer 401 / role 403.**
  Still blocked on dedup + rate-limit design
  from ADR 0428.
- **Histogram of bearer 401 lag.** Not
  useful — the middleware is sub-ms.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 59
  tests (was 56), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- `/metrics` now exposes a 4-counter
  auth-rejection panel: SPIFFE strict/soft
  + bearer 401 + role 403. Operators get
  a complete gate-by-gate view without
  touching audit JSONL.
