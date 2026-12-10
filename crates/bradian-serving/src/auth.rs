//! Temporary fail-closed bootstrap administrator gate.
//! This is not a substitute for production identity, RBAC or TLS.
use axum::extract::{Request, State};
use axum::http::{header, HeaderName, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use crate::state::SharedState;

pub async fn require_bootstrap_admin(
    State(state): State<SharedState>,
    mut request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let token = request.headers().get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|value| !value.is_empty());
    let mut principal = token
        .and_then(|value| state.api_tokens.resolve(value))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !matches!(principal.role, bradian_security::Role::Administrator) {
        return Err(StatusCode::FORBIDDEN);
    }
    // ADR 0400 — trusted-upstream mTLS principal
    // override. If `state.trusted_principal_header`
    // is configured AND the request carries that
    // header AND the value is a non-empty UTF-8
    // string, derive the principal id from the
    // header value. The admin bearer still gates
    // access (bootstrap-admin role), but audit
    // records and per-request attribution use the
    // real CN. Intended for deployments where TLS
    // terminates upstream (Envoy, nginx) and the
    // reverse proxy forwards the verified client
    // certificate's CN to Bradian. **DO NOT** set
    // this header-name on an unprotected loopback;
    // the middleware trusts whatever arrives.
    let hdr_name = state.trusted_principal_header.read().clone();
    if let Some(hdr) = hdr_name {
        if let Ok(name) = HeaderName::try_from(hdr.as_str()) {
            if let Some(cn) = request.headers().get(&name)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                principal.id = cn.to_string();
            }
        }
    }
    request.extensions_mut().insert(principal);
    Ok(next.run(request).await)
}
