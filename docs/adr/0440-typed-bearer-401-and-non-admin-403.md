# ADR 0440 — Typed JSON body for bearer-token 401 and non-admin 403

## Status

Accepted. Closes the "typed body for bearer
401 / role 403" follow-up from ADR 0426
§Scope.

## Context

ADR 0426 introduced a typed `ApiErrorResponse`
({code, message}) and used it for the SPIFFE
trust-domain 403. Its §Scope explicitly
deferred the two other auth-path rejections:

> **Typed body for bearer-token 401 /
> role-check 403.** Only the SPIFFE 403 gets
> a typed envelope. The upstream bearer path
> keeps its bare `StatusCode.into_response()`
> which produces an empty body. Clients
> parsing errors must handle both shapes.

Client code and operator playbooks had to
switch on status alone to distinguish:

- `401 (empty body)` — bearer missing or
  bearer wrong.
- `403 (empty body)` — bearer OK, role wrong.
- `403 {code, message}` — SPIFFE trust-domain
  mismatch.

That asymmetry forced clients to special-case
the SPIFFE 403 path.

## Decision

Replace both `StatusCode::*.into_response()`
sites in `auth::require_bootstrap_admin` with
typed `ApiErrorResponse`:

| Case | Status | Body |
| --- | --- | --- |
| Missing `Authorization: Bearer` header | 401 | `{"code":"unauthorized","message":"missing Authorization: Bearer <token> header"}` |
| Bearer header present but token not registered | 401 | `{"code":"unauthorized","message":"invalid bearer token"}` |
| Bearer token valid, principal role ≠ Administrator | 403 | `{"code":"forbidden","message":"administrator role required"}` |
| SPIFFE trust-domain mismatch (strict mode) | 403 | `{"code":"forbidden_spiffe_trust_domain","message":...}` (ADR 0426) |

### Distinct messages, shared code

Missing-header and invalid-token both map to
`code: "unauthorized"`. Clients that want to
branch can inspect the message; operators who
just want a canonical label keep one code.
Avoids proliferating codes that most callers
don't care about.

### No audit entry (yet)

Writing an audit entry on every missing-
bearer poll would be noisy (health checks,
probes). ADR 0423 writes audit on SPIFFE
rejections because they carry a workload
identity worth investigating; bearer 401/403
gets no identity attached, so dedup + sampling
design is deferred to its own ADR.

## Three integration tests

- `missing_bearer_returns_typed_unauthorized_body`
  — no `Authorization` header → 401 with
  typed body and "missing" in message.
- `invalid_bearer_returns_typed_unauthorized_body`
  — wrong-token → 401 with typed body and
  "invalid" in message (sub-case distinction
  witness).
- `non_admin_role_returns_typed_forbidden_body`
  — registers an `Analyst` principal
  directly, sends its token → 403 with typed
  body and "administrator" in message.

Plus the ADR 0426 guard test
(`bearer_401_and_role_403_stay_bare`) is
updated to its post-ADR-0440 form
(`bearer_401_now_returns_typed_body_per_adr_0440`),
asserting the typed envelope now holds. The
old assertion that body is empty was correct
under ADR 0426 and must flip here —
reflects the decision reversal, not test
weakening.

56 wire_execute_endpoint tests pass (was 53;
+3 new, 1 refreshed).

## Scope

**In scope:**
- Replace two `StatusCode::*.into_response()`
  sites with `ApiErrorResponse`.
- Three new integration tests + one updated
  guard.

**Out of scope — explicit follow-ups:**
- **Audit entry on bearer 401 / role 403.**
  Noisy under health-check load; needs a
  dedup + rate-limit design before landing.
- **Separate code for missing vs invalid
  bearer (`unauthorized_missing` vs
  `unauthorized_invalid`).** Current callers
  don't branch on it; defer until an
  operator reports needing it.
- **Prometheus counter for
  bearer_401_total / role_403_total.**
  Mirror of ADR 0425 for SPIFFE; deferred.

## Consequences

- Workspace-wide default build unchanged.
- `cargo test -p bradian-serving --test
  wire_execute_endpoint --locked` runs 56
  tests (was 53), all passing.
- `cargo test --workspace --locked` remains
  green modulo the pre-existing jwks timing
  flake; clippy clean.
- UI typecheck + 12 vitest tests pass.
- Clients get one consistent `{code,
  message}` envelope shape for all
  auth-path rejections from
  `require_bootstrap_admin`. The bare-body
  branch from ADR 0426 §Scope is closed.
