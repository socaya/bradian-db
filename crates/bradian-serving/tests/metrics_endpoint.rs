//! ADR 0169 — HTTP /metrics endpoint integration test.

use std::sync::Arc;

use axum::body::to_bytes;
use axum::http::{Request, StatusCode};
use bradian_catalog::Catalog;
use bradian_serving::{router, AnalyticsEngine, ServerState};
use tempfile::tempdir;
use tower::ServiceExt;

fn make_state() -> bradian_serving::state::SharedState {
    let dir = tempdir().unwrap();
    let engine = Arc::new(AnalyticsEngine::new(
        dir.path().to_path_buf(), Arc::new(Catalog::new())));
    std::mem::forget(dir);  // keep the tempdir alive for the test
    ServerState::new(engine)
}

#[tokio::test]
async fn metrics_endpoint_is_public_and_serves_text_plain() {
    let state = make_state();
    let app = router(state.clone());
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let ct = response.headers()
        .get(axum::http::header::CONTENT_TYPE)
        .map(|v| v.to_str().unwrap_or("").to_string())
        .unwrap_or_default();
    assert!(ct.starts_with("text/plain"));
}

#[tokio::test]
async fn metrics_endpoint_renders_registered_counters() {
    let state = make_state();
    state.metrics.counter("sql.queries").add(7);
    let app = router(state.clone());
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = to_bytes(response.into_body(), 10 * 1024).await.unwrap();
    let text = std::str::from_utf8(&body).unwrap();
    assert!(text.contains("# TYPE sql_queries counter"));
    assert!(text.contains("sql_queries 7"));
}

#[tokio::test]
async fn metrics_endpoint_is_reachable_without_auth_token() {
    let state = make_state();
    let app = router(state);
    // Note: no Authorization header provided.
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn protected_analytics_endpoint_still_requires_auth() {
    // Sanity check — we haven't accidentally made all
    // routes public.
    let state = make_state();
    let app = router(state);
    let response = app.oneshot(
        Request::builder().uri("/api/analytics/v1/catalog")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_ne!(response.status(), StatusCode::OK);
}

// ---------- ADR 0386: unified /metrics scrape ----------

#[tokio::test]
async fn metrics_endpoint_includes_wire_server_lines_when_attached() {
    use bradian_serving::wire::WireServer;
    use bradian_relational::sql::SqlEngine;

    // Set up an analytical state WITH a wire server
    // attached. Bump both sources so the concatenated
    // body has observable samples from each.
    let state = make_state();
    state.metrics.counter("sql.queries").add(5);

    let wire_dir = tempdir().unwrap();
    let wire_engine = Arc::new(SqlEngine::open(wire_dir.path()).unwrap());
    std::mem::forget(wire_dir);
    let wire = Arc::new(WireServer::new(wire_engine));
    state.attach_wire_server(wire);

    let app = router(state.clone());
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let text = std::str::from_utf8(&body).unwrap();

    // The analytical counter is still there.
    assert!(text.contains("# TYPE sql_queries counter"),
        "analytical half missing:\n{text}");
    assert!(text.contains("sql_queries 5"));
    // AND the wire-server exposition joined it.
    assert!(text.contains("# HELP bradian_executes_total"),
        "wire half missing:\n{text}");
    assert!(text.contains("bradian_principal_cap"));
    // Fresh WireServer: no principals yet → the
    // per-principal section has HELP+TYPE but no
    // sample lines. Just verify the section header
    // made it through the concatenation.
    assert!(text.contains(
        "# TYPE bradian_executes_by_principal_total counter"
    ), "per-principal section header missing:\n{text}");
}

#[tokio::test]
async fn metrics_endpoint_without_attached_wire_server_omits_wire_half() {
    // ADR 0386 — a pre-0386 deployment that never
    // attaches a WireServer sees the analytical body
    // only, unchanged.
    let state = make_state();
    state.metrics.counter("sql.queries").add(1);
    let app = router(state);
    let response = app.oneshot(
        Request::builder().uri("/metrics")
            .body(axum::body::Body::empty()).unwrap()
    ).await.unwrap();
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let text = std::str::from_utf8(&body).unwrap();
    assert!(text.contains("sql_queries 1"));
    assert!(!text.contains("bradian_executes_total"),
        "wire half must be absent when no WireServer is attached:\n{text}");
}
