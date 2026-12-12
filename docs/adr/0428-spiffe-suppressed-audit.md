# ADR 0428 — `spiffe_suppressed` audit entries

## Status

Accepted. Closes the "Audit on suppress"
follow-up from ADR 0425 §Scope.

## Context

ADR 0423 shipped per-request `spiffe_rejected`
audit entries for the strict-mode 403 path.
ADR 0425 shipped the matching
`bradian_spiffe_suppressed_total` counter for
the fail-soft default — but no per-request
audit. Operators running the default couldn't
investigate specific attempts that got silently
dropped; they only had the rate signal.

ADR 0425 §Scope:

> **Audit on suppress.** Today the suppress
> path is silent (no audit entry). A sibling
> `spiffe_suppressed` audit action would mirror
> ADR 0423. Deferred until operators report
> needing per-request suppress trace; the
> counter is enough for rate-based alerting.

Finishing the symmetry.

## Decision

On every ADR 0418 fail-soft suppression write
an audit entry whose shape mirrors ADR 0423's
`spiffe_rejected`:

```jsonl
{"action":"spiffe_suppressed",
 "principal_id":"alice",
 "target":"trust-domain",
 "detail":"attempted_uri=spiffe://evil.example/alice expected_prefix=spiffe://cluster.local/",
 "cancel_cause":"spiffe_mismatch",
 "principal_ou":"ops"}
```

Writes happen immediately after bumping the ADR
0425 counter and before setting `d.uri = None`.
The ADR 0427 URI length-cap applies — a
4-KiB header can't fill the audit log line.

Mutually exclusive with `spiffe_rejected`:
strict mode bumps rejected counter + writes
rejected audit; fail-soft bumps suppressed
counter + writes suppressed audit. Dashboards
distinguish the two paths without parsing.

### Different from the ADR 0416/0420 flow

The suppressed URI never lands in
`principal_uri` (it was dropped by the gate).
`principal_uri: null` on the audit entry
documents this explicitly. The `detail` string
preserves the attempted URI for investigation.

### Fail-soft serves the request

A suppressed-URI request still continues to the
Execute handler — the audit now carries TWO
entries per request: the `spiffe_suppressed`
pre-handler + the normal `execute_rows`
(or `execute_error` / `execute_command`)
post-handler. Operators correlating by
`timestamp_ms` + `principal_id` see both.

## Two integration tests

- `spiffe_fail_soft_writes_spiffe_suppressed_audit_entry`
  — fail-soft + mismatched URI → audit has
  `spiffe_suppressed` with attempted URI + OU +
  cancel_cause; an Execute-path entry also
  lands.
- `spiffe_strict_mode_does_not_write_suppressed_audit`
  — strict mode + mismatch → `spiffe_rejected`
  lands but NOT `spiffe_suppressed`. Mutual-
  exclusivity witness.

50 wire_execute_endpoint tests pass (was 48).

## Scope

**In scope:**
- One audit-write block in the auth middleware's
  fail-soft suppress branch.
- Two integration tests.

**Out of scope — explicit follow-ups:**
- **Rate-limit the audit writes.** A burst of
  suppressed requests writes one audit entry
  each; under sustained attack this could grow
  the log. Current ADR 0387 tail / ADR 0401
  cursor pagination are adequate; dedicated
  audit rate-limit remains a future ADR.
- **Deduplicate by `(cn, uri)` tuple over a
  window.** A persistent misconfigured proxy
  forwards the same bad URI on every request;
  the audit log sees N copies. A sliding-window
  dedup could collapse them. Deferred.
- **Audit on OTHER middleware rejections.**
  Still open from ADR 0423 §Scope — bearer 401
  and role 403 don't write audit today.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 50 tests
  (was 48), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- Operators running fail-soft get per-request
  audit trace for suppressed URIs, closing the
  observability gap vs strict mode.
