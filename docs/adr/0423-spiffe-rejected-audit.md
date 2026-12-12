# ADR 0423 — `spiffe_rejected` audit on strict 403

## Status

Accepted. Closes the "Audit on reject" follow-up
from ADR 0422 §Scope.

## Context

ADR 0422 shipped SPIFFE strict-mode rejection:
mismatched URIs trigger `403 Forbidden`. The
response has no body and the request leaves no
audit trace — operators investigating an SIEM
alert or a suspicious pattern can see the 403 in
access logs but not the WHAT (which CN
attempted, which trust-domain was targeted,
which bad URI landed).

ADR 0422 §Scope flagged:

> **Audit on reject.** A `spiffe_rejected`
> action would preserve the request attempt in
> audit. The current 403 leaves no server-side
> trace; deferred to a future ADR that defines
> the audit shape for mid-middleware
> rejections.

## Decision

Before returning `Err(StatusCode::FORBIDDEN)`,
write an audit entry when an `AuditLog` is
attached:

```json
{
  "action":       "spiffe_rejected",
  "principal_id": "alice",                 // the CN from the attempted request
  "target":       "trust-domain",
  "detail":       "attempted_uri=spiffe://evil.example/alice expected_prefix=spiffe://cluster.local/",
  "cancel_cause": "spiffe_mismatch",
  "principal_ou": "ops",                   // from Subject DN if present
  "principal_uri": null                    // never populated; it was the reason for rejection
}
```

The entry preserves everything an operator needs
to reconstruct the attempt: WHO (CN + OU), WHAT
(attempted URI), WHY (expected prefix). The
`cancel_cause: "spiffe_mismatch"` lets dashboards
filter alongside the ADR 0359 session-cancel
causes.

### No-op when no audit log

Rejection still fires 403 even when
`state.audit` is None — the audit write is
purely additional observability, not a gate.

### Fields reused from the ADR 0416 schema

No new `AuditEntry` fields; the ADR 0416
`principal_ou` carries the attempted OU. The
`detail` string carries the URI (it would be
misleading to put a rejected URI in
`principal_uri`).

## One integration test

`spiffe_strict_mode_writes_spiffe_rejected_audit_before_403`
— strict + mismatch → audit entry lands with
the attempted CN + OU + URI, plus
`cancel_cause: "spiffe_mismatch"`, then 403.

41 wire_execute_endpoint tests pass (was 40).

## Scope

**In scope:**
- One middleware branch writing an audit entry
  before the `Err(FORBIDDEN)` return.
- One integration test.

**Out of scope — explicit follow-ups:**
- **Typed `ApiErrorResponse` body on 403.**
  Still deferred from ADR 0422; the server-
  side audit now covers investigation needs
  without a typed body.
- **Audit on OTHER middleware rejections.** The
  bearer-token 401 / role-check 403 return
  values from `require_bootstrap_admin` don't
  write audit today. Same pattern applies;
  deferred until an operator reports needing
  per-path rejection audit.
- **Prometheus `bradian_spiffe_rejected_total`
  counter.** Dashboards would want a rate metric
  for alerting; deferred.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 41 tests
  (was 40), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- Operators running SPIFFE strict mode now get
  a server-side audit trace for every rejected
  request — SIEM investigation stops guessing
  at the forwarded headers.
