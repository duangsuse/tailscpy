//! HTTP：静态页面 + 管理端点（背后的逻辑在 hj-session 的 admin.rs）。

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State, WebSocketUpgrade};
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::{get, post};
use hj_session::Host;
use hj_session::admin::Resp;

#[derive(Clone)]
struct St {
    host: Arc<Host>,
    webdir: Arc<PathBuf>,
}

type Q = Query<std::collections::HashMap<String, String>>;

fn into(r: Resp) -> Response {
    let mut res = Response::new(axum::body::Body::from(r.body));
    *res.status_mut() = StatusCode::from_u16(r.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(r.ctype));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    for (k, v) in r.headers {
        if let (Ok(k), Ok(v)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(&v)) {
            h.insert(k, v);
        }
    }
    res
}

/// 会阻塞的管理操作放到阻塞线程池，别占着异步运行时线程。
async fn blocking(f: impl FnOnce() -> Resp + Send + 'static) -> Response {
    into(tokio::task::spawn_blocking(f).await.unwrap_or_else(|_| Resp::text(500, "internal")))
}

pub fn router(host: Arc<Host>, webdir: PathBuf) -> Router {
    let st = St { host, webdir: Arc::new(webdir) };
    Router::new()
        .route("/ws", get(|State(s): State<St>, u: WebSocketUpgrade| async move { crate::ws::upgrade(s.host, u) }))
        .route("/stats", get(|State(s): State<St>| async move { into(s.host.http_stats()) }))
        .route("/frames", get(|State(s): State<St>| async move { into(s.host.http_frames()) }))
        .route("/info", get(|State(s): State<St>| async move { into(s.host.http_info()) }))
        .route("/cert", get(|State(s): State<St>| async move { into(s.host.http_cert()) }))
        .route("/tilemap", get(|State(s): State<St>| async move { into(s.host.http_tilemap()) }))
        .route("/tune", get(|State(s): State<St>, Query(q): Q| async move { into(s.host.http_tune_get(&q)) }).post(|State(s): State<St>, Query(q): Q| async move { blocking(move || s.host.http_tune_post(&q)).await }))
        .route("/shot", get(|State(s): State<St>| async move { into(s.host.http_shot(false)) }).post(|State(s): State<St>, b: Bytes| async move { into(s.host.http_post_blob("shot", b.to_vec())) }))
        .route("/shot-long", get(|State(s): State<St>| async move { into(s.host.http_shot(true)) }).post(|State(s): State<St>, b: Bytes| async move { into(s.host.http_post_blob("shot-long", b.to_vec())) }))
        .route("/report", post(|State(s): State<St>, b: Bytes| async move { into(s.host.http_post_blob("report", b.to_vec())) }))
        .route("/rec/start", post(|State(s): State<St>, Query(q): Q| async move { into(s.host.http_rec_start(&q)) }))
        .route("/rec/stop", post(|State(s): State<St>| async move { into(s.host.http_rec_stop()) }))
        .route("/", get(|State(s): State<St>| async move { file(&s.webdir, "index.html") }))
        .route("/{*p}", get(|State(s): State<St>, Path(p): Path<String>| async move { file(&s.webdir, &p) }))
        .layer(axum::extract::DefaultBodyLimit::max(16 << 20))
        .with_state(st)
}

fn mime(p: &str) -> &'static str {
    match p.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "wasm" => "application/wasm",
        "css" => "text/css",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

fn file(dir: &std::path::Path, p: &str) -> Response {
    if p.contains("..") || p.contains('\\') {
        return into(Resp::text(400, "bad path"));
    }
    match std::fs::read(dir.join(p.trim_start_matches('/'))) {
        Ok(b) => into(Resp::new(200, mime(p), b)),
        Err(_) => into(Resp::text(404, "not found")),
    }
}
