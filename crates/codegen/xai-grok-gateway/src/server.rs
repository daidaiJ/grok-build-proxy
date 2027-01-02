use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};

use crate::core::now_ms;
use crate::runtime::Gateway;
use crate::types::{ApiError, EventCategory, EventEnvelope, MAX_REQUEST_BODY_BYTES};

const INDEX_HTML: &str = include_str!("../web/index.html");
const APP_JS: &str = include_str!("../web/app.js");
const STYLES_CSS: &str = include_str!("../web/styles.css");
const MANIFEST: &str = include_str!("../web/manifest.webmanifest");
const ICON_SVG: &str = include_str!("../web/icon.svg");

const CSP: &str = "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; script-src 'self'; connect-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub(crate) async fn serve(gateway: Arc<Gateway>, bind: &str) -> anyhow::Result<()> {
    let app = Router::new()
        .route("/", get(index_handler))
        .route("/index.html", get(index_handler))
        .route("/app.js", get(app_js_handler))
        .route("/styles.css", get(styles_css_handler))
        .route("/manifest.webmanifest", get(manifest_handler))
        .route("/icon.svg", get(icon_svg_handler))
        .route("/v1/rpc/{method}", post(rpc_handler))
        .route("/v1/events", get(global_events_handler))
        .route("/v1/sessions/{session_id}/events", get(session_events_handler))
        .fallback(not_found_handler)
        .layer(middleware::from_fn(security_headers))
        .with_state(gateway);

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .map_err(|err| anyhow::anyhow!("failed to bind {bind}: {err}"))?;
    if let Ok(addr) = listener.local_addr() {
        let host = crate::pairing_host(addr.ip());
        println!("Grok Gateway listening on http://{addr}");
        println!(
            "Pair this device: http://{host}:{}/#token={}",
            addr.port(),
            gateway.config.secret
        );
    }
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|err| anyhow::anyhow!("server error: {err}"))?;
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

async fn security_headers(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("DENY"),
    );
    headers.insert(
        header::HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    response
}

fn static_response(content_type: &'static str, body: &'static str, cache_control: &'static str) -> Response {
    let mut resp = Response::new(Body::from(body));
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
    resp
}

async fn index_handler() -> Response {
    static_response("text/html; charset=utf-8", INDEX_HTML, "no-cache")
}

async fn app_js_handler() -> Response {
    static_response("text/javascript; charset=utf-8", APP_JS, "no-cache")
}

async fn styles_css_handler() -> Response {
    static_response("text/css; charset=utf-8", STYLES_CSS, "no-cache")
}

async fn manifest_handler() -> Response {
    static_response("application/manifest+json; charset=utf-8", MANIFEST, "no-cache")
}

async fn icon_svg_handler() -> Response {
    static_response("image/svg+xml", ICON_SVG, "public, max-age=3600")
}

async fn not_found_handler() -> Response {
    json_response(
        StatusCode::NOT_FOUND,
        &json!({"ok": false, "error": ApiError::new("NOT_FOUND", "resource not found")}),
    )
}

fn json_response(status: StatusCode, value: &Value) -> Response {
    let body = serde_json::to_vec(value)
        .unwrap_or_else(|_| b"{\"ok\":false,\"error\":{\"code\":\"INTERNAL\",\"message\":\"serialize failed\"}}".to_vec());
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn api_error_response(err: ApiError) -> Response {
    let status = match err.code.as_str() {
        "INVALID_REQUEST" | "METHOD_NOT_FOUND" => StatusCode::BAD_REQUEST,
        "UNAUTHORIZED" => StatusCode::UNAUTHORIZED,
        "FORBIDDEN" | "FORBIDDEN_ORIGIN" => StatusCode::FORBIDDEN,
        "NOT_FOUND" | "SESSION_NOT_FOUND" | "OUTBOX_NOT_FOUND" | "INBOX_ITEM_NOT_FOUND"
        | "APPROVAL_GONE" | "REF_GONE" => StatusCode::NOT_FOUND,
        "PAYLOAD_TOO_LARGE" => StatusCode::PAYLOAD_TOO_LARGE,
        "AGENT_ERROR" => StatusCode::BAD_GATEWAY,
        "SESSION_EXISTS" | "STALE_REVISION" | "APPROVAL_ALREADY_RESOLVED" | "APPROVAL_EXPIRED"
        | "DIGEST_MISMATCH" | "AGENT_UNAVAILABLE" | "SESSION_OFFLINE" | "OUTBOX_NOT_QUEUED"
        | "TURN_NOT_ACTIVE" | "NO_ACTIVE_TURN" | "QUEUE_EMPTY" | "INTERJECT_FAILED"
        | "REF_HASH_MISMATCH" => StatusCode::CONFLICT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    json_response(status, &json!({"ok": false, "error": err}))
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let token = value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("bearer "))?
        .trim();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn origin_matches_host(origin: &str, host: &str) -> bool {
    let Some((_scheme, rest)) = origin.split_once("://") else {
        return false;
    };
    let authority = rest.trim_end_matches('/');
    if authority.contains('/') || authority.is_empty() || host.is_empty() {
        return false;
    }
    authority.eq_ignore_ascii_case(host)
}

fn authorize(gw: &Gateway, headers: &HeaderMap) -> Result<(), ApiError> {
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !origin_matches_host(origin, host) {
            return Err(ApiError::new(
                "FORBIDDEN_ORIGIN",
                "cross-origin requests are not allowed",
            ));
        }
    }
    let Some(token) = extract_bearer(headers) else {
        return Err(ApiError::new(
            "UNAUTHORIZED",
            "missing Authorization: Bearer token",
        ));
    };
    if !constant_time_eq(token.as_bytes(), gw.config.secret.as_bytes()) {
        return Err(ApiError::new("UNAUTHORIZED", "invalid bearer token"));
    }
    Ok(())
}

async fn rpc_handler(
    State(gw): State<Arc<Gateway>>,
    Path(method): Path<String>,
    request: Request,
) -> Response {
    let headers = request.headers().clone();
    if let Err(err) = authorize(&gw, &headers) {
        return api_error_response(err);
    }
    let header_client_id = headers
        .get("x-client-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let body = match axum::body::to_bytes(request.into_body(), MAX_REQUEST_BODY_BYTES + 1).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return api_error_response(ApiError::new(
                "PAYLOAD_TOO_LARGE",
                format!("request body exceeds {MAX_REQUEST_BODY_BYTES} bytes"),
            ))
        }
    };
    if body.len() > MAX_REQUEST_BODY_BYTES {
        return api_error_response(ApiError::new(
            "PAYLOAD_TOO_LARGE",
            format!("request body exceeds {MAX_REQUEST_BODY_BYTES} bytes"),
        ));
    }
    let params: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&body) {
            Ok(value) => value,
            Err(err) => {
                return api_error_response(ApiError::invalid(format!(
                    "invalid JSON body: {err}"
                )))
            }
        }
    };
    match gw
        .handle_rpc(&method, params, header_client_id)
        .await
    {
        Ok(result) => json_response(StatusCode::OK, &json!({"ok": true, "result": result})),
        Err(err) => api_error_response(err),
    }
}

fn parse_since(headers: &HeaderMap, query: &HashMap<String, String>) -> Result<Option<u64>, ApiError> {
    let raw = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            query
                .get("since")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    match raw {
        None => Ok(None),
        Some(value) => value
            .parse::<u64>()
            .map(Some)
            .map_err(|_| ApiError::invalid("since/Last-Event-ID must be an unsigned integer")),
    }
}

fn parse_categories(query: &HashMap<String, String>) -> Result<Option<Vec<EventCategory>>, ApiError> {
    let raw = query
        .get("category")
        .or_else(|| query.get("categories"))
        .map(|s| s.as_str());
    let Some(raw) = raw else {
        return Ok(None);
    };
    let mut list = Vec::new();
    for part in raw.split(',') {
        match part.trim().to_ascii_lowercase().as_str() {
            "" => {}
            "delta" => list.push(EventCategory::Delta),
            "control" => list.push(EventCategory::Control),
            other => {
                return Err(ApiError::invalid(format!(
                    "unknown event category: {other}"
                )))
            }
        }
    }
    if list.is_empty() {
        Ok(None)
    } else {
        Ok(Some(list))
    }
}

fn parse_epoch(headers: &HeaderMap, query: &HashMap<String, String>) -> Option<String> {
    query
        .get("epoch")
        .cloned()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get("x-log-epoch")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

enum DrainResult {
    Events(Vec<EventEnvelope>, u64),
    Resync {
        reason: String,
        log_epoch: String,
        latest_seq: u64,
    },
}

fn drain_events(gw: &Gateway, cursor: u64, epoch: Option<&str>) -> (DrainResult, u64) {
    let core = gw.lock_core();
    match core.stream_events_after(cursor, epoch) {
        Ok(events) => {
            let next = events.last().map(|e| e.seq).unwrap_or(cursor);
            let latest = core.latest_seq();
            (DrainResult::Events(events, next), latest)
        }
        Err(reason) => (
            DrainResult::Resync {
                reason: reason.to_string(),
                log_epoch: core.log_epoch().to_string(),
                latest_seq: core.latest_seq(),
            },
            0,
        ),
    }
}

fn event_to_sse(envelope: &EventEnvelope) -> Event {
    let data = serde_json::to_string(envelope).unwrap_or_else(|_| "{}".to_string());
    Event::default()
        .id(envelope.seq.to_string())
        .event(envelope.kind.clone())
        .data(data)
}

fn resync_to_sse(reason: &str, log_epoch: &str, latest_seq: u64) -> Event {
    let data = json!({
        "reason": reason,
        "log_epoch": log_epoch,
        "latest_seq": latest_seq,
        "server_time_ms": now_ms(),
    });
    Event::default()
        .event("resync")
        .data(data.to_string())
}

fn add_sse_headers(mut resp: Response) -> Response {
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp.headers_mut().insert(
        header::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    resp
}

async fn global_events_handler(
    State(gw): State<Arc<Gateway>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    events_stream_response(gw, headers, query, None)
}

async fn session_events_handler(
    State(gw): State<Arc<Gateway>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    events_stream_response(gw, headers, query, Some(session_id))
}

fn events_stream_response(
    gw: Arc<Gateway>,
    headers: HeaderMap,
    query: HashMap<String, String>,
    session_filter: Option<String>,
) -> Response {
    if let Err(err) = authorize(&gw, &headers) {
        return api_error_response(err);
    }
    let since = match parse_since(&headers, &query) {
        Ok(value) => value,
        Err(err) => return api_error_response(err),
    };
    let epoch = parse_epoch(&headers, &query);
    let category_filter = match parse_categories(&query) {
        Ok(value) => value,
        Err(err) => return api_error_response(err),
    };
    if let Some(sid) = &session_filter {
        let core = gw.lock_core();
        if !core.sessions.contains_key(sid) {
            return api_error_response(ApiError::not_found(
                "SESSION_NOT_FOUND",
                "session not found",
            ));
        }
    }
    let mut cursor = match since {
        Some(value) => value,
        None => {
            let core = gw.lock_core();
            core.latest_seq()
        }
    };
    let mut receiver = gw.subscribe_events();
    let stream = async_stream::stream! {
        {
            let (result, _latest) = drain_events(&gw, cursor, epoch.as_deref());
            match result {
                DrainResult::Resync { reason, log_epoch, latest_seq } => {
                    yield Ok::<Event, Infallible>(resync_to_sse(&reason, &log_epoch, latest_seq));
                    return;
                }
                DrainResult::Events(events, next) => {
                    for envelope in events {
                        cursor = envelope.seq;
                        if let Some(sid) = session_filter.as_deref() {
                            if envelope.session_id.as_deref() != Some(sid) {
                                continue;
                            }
                        }
                        if let Some(cats) = category_filter.as_ref() {
                            if !cats.contains(&envelope.category) {
                                continue;
                            }
                        }
                        yield Ok::<Event, Infallible>(event_to_sse(&envelope));
                    }
                    cursor = next;
                }
            }
        }
        loop {
            match receiver.recv().await {
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
            loop {
                let (result, latest) = drain_events(&gw, cursor, epoch.as_deref());
                match result {
                    DrainResult::Resync { reason, log_epoch, latest_seq } => {
                        yield Ok::<Event, Infallible>(resync_to_sse(&reason, &log_epoch, latest_seq));
                        return;
                    }
                    DrainResult::Events(events, next) => {
                        let had_events = !events.is_empty();
                        for envelope in events {
                            cursor = envelope.seq;
                            if let Some(sid) = session_filter.as_deref() {
                                if envelope.session_id.as_deref() != Some(sid) {
                                    continue;
                                }
                            }
                            if let Some(cats) = category_filter.as_ref() {
                                if !cats.contains(&envelope.category) {
                                    continue;
                                }
                            }
                            yield Ok::<Event, Infallible>(event_to_sse(&envelope));
                        }
                        cursor = next;
                        if !had_events || cursor >= latest {
                            break;
                        }
                    }
                }
            }
        }
    };
    let mut resp = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("keepalive"),
        )
        .into_response();
    resp = add_sse_headers(resp);
    resp
}
