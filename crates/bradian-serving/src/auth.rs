//! Temporary fail-closed bootstrap administrator gate.
//! This is not a substitute for production identity, RBAC or TLS.
use axum::extract::{Request, State};
use axum::http::{header, HeaderName, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use crate::state::{SharedState, TrustedHeaderFormat};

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
    // ADR 0400 + 0402 — trusted-upstream mTLS
    // principal override. When configured, read
    // the header per its format and override the
    // principal's id. The admin bearer still
    // gates access.
    let cfg = state.trusted_principal_header.read().clone();
    if let Some(cfg) = cfg {
        if let Ok(name) = HeaderName::try_from(cfg.name.as_str()) {
            if let Some(raw) = request.headers().get(&name)
                .and_then(|v| v.to_str().ok())
            {
                let cn: Option<String> = match cfg.format {
                    TrustedHeaderFormat::Raw => {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() { None } else { Some(trimmed.to_string()) }
                    }
                    TrustedHeaderFormat::XfccSubjectCn => parse_xfcc_subject_cn(raw),
                    TrustedHeaderFormat::SubjectDnCn   => parse_subject_dn_cn(raw),
                };
                if let Some(cn) = cn {
                    principal.id = cn;
                }
            }
        }
    }
    request.extensions_mut().insert(principal);
    Ok(next.run(request).await)
}

/// ADR 0402 — parse an Envoy-style
/// `x-forwarded-client-cert` header:
///
/// ```text
/// Hash=468ed...;Subject="CN=alice,O=acme,C=US";URI=...
/// ```
///
/// Chained proxies append entries separated by `,`
/// at the TOP level (outside Subject quotes):
///
/// ```text
/// Hash=a;Subject="CN=proxy,C=US", Hash=b;Subject="CN=alice,C=US"
/// ```
///
/// Per the RFC 7239 chain-of-proxies convention,
/// the LAST entry represents the furthest-in-chain
/// (origin client); we take that entry, find its
/// `Subject="..."`, and return the `CN=` value
/// until the next unquoted `,` or end.
///
/// Returns `None` when the header can't be parsed
/// (no Subject, no CN, unterminated quotes, etc.)
/// — the middleware falls back to the bearer-token
/// identity in that case, same as an absent
/// header.
pub(crate) fn parse_xfcc_subject_cn(raw: &str) -> Option<String> {
    // Split top-level entries on unquoted ','. We
    // track whether we're inside a double-quoted
    // string so a `,` inside Subject="..." stays
    // with its entry.
    let entries = split_top_level(raw, ',');
    let last = entries.into_iter().last()?;
    // Within an entry, pairs are k=v separated by
    // unquoted ';'.
    let pairs = split_top_level(last.trim(), ';');
    for pair in pairs {
        let (k, v) = pair.split_once('=')?;
        if k.trim().eq_ignore_ascii_case("subject") {
            // Strip surrounding quotes if present.
            let subject = v.trim();
            let subject = subject.strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(subject);
            // Find CN=... until the next unquoted
            // ',' or end. Subject DN components are
            // comma-separated; our top-level split
            // can reuse itself here because the DN
            // itself has no further nesting in
            // Envoy's format.
            for dn_pair in split_top_level(subject, ',') {
                let (k2, v2) = dn_pair.split_once('=')?;
                if k2.trim().eq_ignore_ascii_case("cn") {
                    let cn = v2.trim();
                    if cn.is_empty() { return None; }
                    return Some(cn.to_string());
                }
            }
        }
    }
    None
}

/// ADR 0412 — parse a plain DN like
/// `CN=alice,O=acme,C=US` and return the CN
/// value. Matches nginx's `ssl-client-s-dn`
/// variable default shape. Case-insensitive on the
/// attribute name; whitespace around components
/// is tolerated. Returns `None` when the DN has
/// no CN attribute or the value is empty after
/// trimming.
pub(crate) fn parse_subject_dn_cn(raw: &str) -> Option<String> {
    for dn_pair in split_top_level(raw, ',') {
        let (k, v) = dn_pair.split_once('=')?;
        if k.trim().eq_ignore_ascii_case("cn") {
            let cn = v.trim();
            if cn.is_empty() { return None; }
            return Some(cn.to_string());
        }
    }
    None
}

/// Split `s` on `sep` at the top level, i.e.
/// ignoring occurrences inside `"..."` quoted
/// substrings. Backslash-escape inside a quoted
/// string is honoured so `"a\"b"` is one chunk.
fn split_top_level(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut in_quote = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2; continue;
            }
            if b == b'"' { in_quote = false; }
        } else if b == b'"' {
            in_quote = true;
        } else if b == sep as u8 {
            out.push(&s[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_single_entry_subject_cn() {
        let got = parse_xfcc_subject_cn(
            r#"Hash=468ed;Subject="CN=alice,O=acme,C=US""#);
        assert_eq!(got.as_deref(), Some("alice"));
    }

    #[test]
    fn parse_chain_takes_last_entry() {
        let got = parse_xfcc_subject_cn(
            r#"Hash=a;Subject="CN=proxy,C=US", Hash=b;Subject="CN=bob,C=US""#);
        assert_eq!(got.as_deref(), Some("bob"));
    }

    #[test]
    fn parse_subject_without_cn_returns_none() {
        let got = parse_xfcc_subject_cn(r#"Hash=a;Subject="O=acme,C=US""#);
        assert_eq!(got, None);
    }

    #[test]
    fn parse_empty_header_returns_none() {
        assert_eq!(parse_xfcc_subject_cn(""), None);
    }

    #[test]
    fn parse_cn_with_comma_in_value_stops_at_dn_separator() {
        // The CN itself can't contain a comma in a
        // well-formed DN, but our top-level split
        // tolerates the pattern: `CN=foo` ends
        // when the next unquoted `,` arrives.
        let got = parse_xfcc_subject_cn(
            r#"Subject="CN=alice,OU=engineering""#);
        assert_eq!(got.as_deref(), Some("alice"));
    }

    // ---------- ADR 0412: nginx ssl-client-s-dn ----------

    #[test]
    fn parse_subject_dn_cn_extracts_cn_from_plain_dn() {
        assert_eq!(parse_subject_dn_cn("CN=alice,O=acme,C=US").as_deref(),
            Some("alice"));
    }

    #[test]
    fn parse_subject_dn_cn_tolerates_whitespace_and_case() {
        assert_eq!(parse_subject_dn_cn("cn = alice , O=acme").as_deref(),
            Some("alice"));
    }

    #[test]
    fn parse_subject_dn_cn_none_when_no_cn_in_dn() {
        assert_eq!(parse_subject_dn_cn("O=acme,C=US"), None);
    }

    #[test]
    fn parse_subject_dn_cn_none_on_empty_header() {
        assert_eq!(parse_subject_dn_cn(""), None);
    }

    #[test]
    fn parse_whitespace_around_components_is_tolerated() {
        let got = parse_xfcc_subject_cn(
            r#"Hash=a ; Subject = "CN=alice , O=acme""#);
        assert_eq!(got.as_deref(), Some("alice"));
    }
}
