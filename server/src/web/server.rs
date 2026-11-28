//! HTTP server: the JSON API (same routes, checks, status codes, messages and cookies as the
//! Python `web.py`), plus static files and tiles (what Caddy did in the Python deployment).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use axum::routing::any;
use axum::Router;
use log::{error, info};
use serde_json::{json, Map, Value};
use tower_http::compression::CompressionLayer;
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeaderLayer;

use super::api::{self, Thread};
use crate::auth::{self, AuthFail, LoginThrottle};
use crate::db::{self, RowExt};
use crate::pyfmt;
use crate::store::Store;

pub const CSRF_HEADER: &str = "X-Requested-With";
pub const CSRF_VALUE: &str = "meshcore-mapper";
pub const MAX_BODY: usize = 4096;

pub struct AppState {
    pub db_path: PathBuf,
    pub throttle: LoginThrottle,
}

/// What the request handler decided: status, JSON body, optional Set-Cookie.
struct Reply {
    status: u16,
    body: Value,
    cookie: Option<String>,
}

fn reply(body: Value) -> Reply {
    Reply { status: 200, body, cookie: None }
}

fn error(msg: &str, status: u16) -> Reply {
    Reply { status, body: json!({"error": msg}), cookie: None }
}

fn json_response(r: Reply) -> Response {
    let body = pyfmt::dumps(&r.body, false);
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = StatusCode::from_u16(r.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(c) = r.cookie {
        if let Ok(v) = HeaderValue::from_str(&c) {
            h.insert(header::SET_COOKIE, v);
        }
    }
    resp
}

/// Python's BaseHTTPRequestHandler.send_error page.
pub fn html_error(code: u16) -> Response {
    let (short, long) = match code {
        404 => ("Not Found", "Nothing matches the given URI"),
        501 => ("Unsupported method", "Server does not support this operation"),
        403 => ("Forbidden", "Request forbidden -- authorization will not help"),
        _ => ("Error", ""),
    };
    let body = format!(
        "<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        \
         <title>Error response</title>\n    </head>\n    <body>\n        <h1>Error response</h1>\n        \
         <p>Error code: {code}</p>\n        <p>Message: {short}.</p>\n        \
         <p>Error code explanation: {code} - {long}.</p>\n    </body>\n</html>\n"
    );
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = StatusCode::from_u16(code).unwrap_or(StatusCode::NOT_FOUND);
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html;charset=utf-8"));
    resp.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("close"));
    resp
}

/// `urllib.parse.parse_qs` (blank values dropped), first value per key.
pub fn parse_qs(q: &str) -> Map<String, Value> {
    let mut out = Map::new();
    for part in q.split('&') {
        let Some((k, v)) = part.split_once('=') else { continue };
        let (k, v) = (unquote_plus(k), unquote_plus(v));
        if v.is_empty() {
            continue;
        }
        if !out.contains_key(&k) {
            out.insert(k, Value::String(v));
        }
    }
    out
}

fn unquote_plus(s: &str) -> String {
    let b = s.replace('+', " ");
    let bytes = b.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = ((bytes[i + 1] as char).to_digit(16), (bytes[i + 2] as char).to_digit(16)) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The session token from the Cookie header (SimpleCookie-like parsing).
fn cookie_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let part = part.trim();
        if let Some((k, v)) = part.split_once('=') {
            if k.trim() == auth::COOKIE {
                let v = v.trim();
                let v = v.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(v);
                return Some(v.to_string());
            }
        }
    }
    None
}

fn hget<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// Behind a proxy on 127.0.0.1 the real client is the last X-Forwarded-For entry.
fn client_ip(peer: &SocketAddr, headers: &HeaderMap) -> String {
    let ip = peer.ip();
    let ip = match ip {
        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().map(std::net::IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    };
    let mut s = ip.to_string();
    if let Some(xff) = hget(headers, "X-Forwarded-For") {
        if !xff.is_empty() && (s == "127.0.0.1" || s == "::1") {
            s = xff.rsplit(',').next().unwrap_or("").trim().to_string();
        }
    }
    s
}

fn cookie_for(headers: &HeaderMap, token: &str, max_age: i64) -> String {
    let secure = if hget(headers, "X-Forwarded-Proto") == Some("https") { "; Secure" } else { "" };
    format!("{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}", auth::COOKIE, token, max_age, secure)
}

/// `urlparse(origin).netloc`.
fn netloc(origin: &str) -> &str {
    let rest = if let Some(r) = origin.strip_prefix("//") {
        r
    } else if let Some(i) = origin.find("://") {
        let scheme = &origin[..i];
        let ok = scheme.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false)
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
        if !ok {
            return "";
        }
        &origin[i + 3..]
    } else {
        return "";
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    &rest[..end]
}

/// POSTs must come from this page: custom header, JSON body, and matching Origin.
fn cross_site_ok(headers: &HeaderMap) -> bool {
    if hget(headers, CSRF_HEADER) != Some(CSRF_VALUE) {
        return false;
    }
    if !hget(headers, "Content-Type").unwrap_or("").starts_with("application/json") {
        return false;
    }
    if let Some(origin) = hget(headers, "Origin").filter(|o| !o.is_empty()) {
        let host = hget(headers, "X-Forwarded-Host").filter(|h| !h.is_empty())
            .or_else(|| hget(headers, "Host").filter(|h| !h.is_empty()))
            .unwrap_or("");
        if netloc(origin) != host {
            return false;
        }
    }
    true
}

fn fail(e: AuthFail, path: &str) -> Reply {
    match e {
        AuthFail::Api(a) => error(&a.message, a.status),
        AuthFail::Other(e) => {
            error!("request failed: {}: {:#}", path, e);
            error("internal error", 500)
        }
    }
}

const SEND_PATHS: [&str; 6] =
    ["/api/send", "/api/radio/import-contacts", "/api/radio/trace", "/api/radio/advert", "/api/radio/telemetry", "/api/telemetry/watch"];

fn do_post(st: &AppState, path: &str, headers: &HeaderMap, body: Map<String, Value>, client: &str) -> Result<Reply, AuthFail> {
    let store = Store::open(&st.db_path)?;
    let token = cookie_token(headers);
    let token = token.as_deref();
    if path == "/api/login" {
        let Some(Value::String(pw)) = body.get("password") else { return Ok(error("password required", 400)) };
        let (tok, must_change) = auth::login(&store, pw, client, &st.throttle)?;
        info!("login from {}{}", client, if must_change { " (default password)" } else { "" });
        return Ok(Reply {
            status: 200,
            body: json!({"ok": true, "must_change": must_change}),
            cookie: Some(cookie_for(headers, &tok, auth::SESSION_DAYS * 86400)),
        });
    }
    if path == "/api/logout" {
        auth::logout(&store, token)?;
        return Ok(Reply { status: 200, body: json!({"ok": true}), cookie: Some(cookie_for(headers, "", 0)) });
    }
    if path == "/api/password" {
        let (Some(Value::String(cur)), Some(Value::String(new))) = (body.get("current"), body.get("new")) else {
            return Ok(error("current and new password required", 400));
        };
        auth::change_password(&store, token, cur, new)?;
        info!("password changed from {}", client);
        return Ok(reply(json!({"ok": true})));
    }
    if SEND_PATHS.contains(&path) {
        let Some(s) = auth::session(&store, token)? else { return Ok(error("Log in first.", 401)) };
        if s.must_change {
            return Ok(error("Change the default password first.", 403));
        }
        if path == "/api/send" {
            return Ok(reply(api::queue_send(&store, &body, client)?));
        }
        let key = body.get("key").filter(|k| !k.is_null());
        let key_ok = |k: &Value| k.as_str().map(api::is_key).unwrap_or(false);
        if (path == "/api/radio/telemetry" || path == "/api/telemetry/watch") && key.is_some() && !key_ok(key.unwrap()) {
            return Ok(error("key must be a 64-char hex public key", 400));
        }
        if path == "/api/telemetry/watch" {
            let Some(on) = body.get("on").and_then(|v| v.as_bool()).filter(|_| key.is_some()) else {
                return Ok(error("key and on (true/false) required", 400));
            };
            let k = key.unwrap().as_str().unwrap();
            let r = api::set_watch(&store, k, on, client)?;
            info!("telemetry logging {} for {} by {}", if on { "on" } else { "off" }, db::head(k, 12), client);
            return Ok(reply(r));
        }
        if path == "/api/radio/telemetry" {
            if let Some(k) = key {
                let k = k.as_str().unwrap();
                let r = api::queue_remote_telemetry(&store, k, client)?;
                info!("telemetry request for {} by {} (job {})", db::head(k, 12), client, r["id"]);
                return Ok(reply(r));
            }
            let r = api::queue_telemetry_read(&store, client)?;
            info!("telemetry reading requested by {} (job {})", client, r["id"]);
            return Ok(reply(r));
        }
        if path == "/api/radio/advert" {
            let Some(flood) = body.get("flood").and_then(|v| v.as_bool()) else {
                return Ok(error("flood must be true or false", 400));
            };
            let r = api::queue_advert(&store, flood, client)?;
            info!("{} advert requested by {} (job {})", if flood { "flood" } else { "zero-hop" }, client, r["id"]);
            return Ok(reply(r));
        }
        if path == "/api/radio/trace" {
            let Some(k) = body.get("key").and_then(|v| v.as_str()).filter(|k| api::is_key(k)) else {
                return Ok(error("key must be a 64-char hex public key", 400));
            };
            let r = api::queue_route_job(&store, k, client)?;
            info!("{} requested for {} by {} (job {})", r["kind"].as_str().unwrap_or(""), db::head(k, 12), client, r["id"]);
            return Ok(reply(r));
        }
        let jid = store.queue_job("import_contacts", Some(client), None, None)?;
        info!("contact import requested by {} (job {})", client, jid);
        return Ok(reply(json!({"id": jid, "status": "queued"})));
    }
    Ok(error("not found", 404))
}

enum GetOut {
    Json(Reply),
    NotFound,
}

fn do_get(st: &AppState, path: &str, query: &str, headers: &HeaderMap) -> Result<GetOut, AuthFail> {
    let q = parse_qs(query);
    let qs = |k: &str| q.get(k).and_then(|v| v.as_str()).map(|s| s.to_string());
    let token = cookie_token(headers);
    let j = |v: Value| Ok(GetOut::Json(reply(v)));
    let e = |m: &str, s: u16| Ok(GetOut::Json(error(m, s)));
    match path {
        "/api/auth" => {
            let store = Store::open(&st.db_path)?;
            let s = auth::session(&store, token.as_deref())?;
            // Deliberately does not reveal whether the default password is still set.
            j(json!({"logged_in": s.is_some(), "must_change": s.map(|s| s.must_change).unwrap_or(false)}))
        }
        "/api/radio/job" => {
            let store = Store::open(&st.db_path)?;
            let s = auth::session(&store, token.as_deref())?;
            if s.map(|s| s.must_change).unwrap_or(true) {
                return e("Log in first.", 401);
            }
            let jid = qs("id").unwrap_or_default();
            if jid.is_empty() || !jid.chars().all(|c| c.is_ascii_digit()) {
                return e("id required", 400);
            }
            let id: i64 = jid.parse().map_err(|_| AuthFail::Other(anyhow::anyhow!("Python int too large to convert to SQLite INTEGER")))?;
            let job = db::row(&store.db, "SELECT * FROM radio_jobs WHERE id = ?", [id])?;
            let kind = job.as_ref().and_then(|j| j.s("kind")).unwrap_or("").to_string();
            match (job, kind.as_str()) {
                (Some(job), "advert" | "telemetry") => j(api::advert_job_view(&job)?),
                (Some(job), "telemetry_remote") => j(api::remote_job_view(Some(&job))?),
                (Some(job), "trace" | "discover") => j(api::route_job_view(&store, Some(&job))?),
                _ => e("not found", 404),
            }
        }
        "/api/telemetry" => {
            let rng = qs("range").unwrap_or_else(|| "24h".into());
            if api::range_span(&rng).is_none() {
                let all: Vec<&str> = api::TELEMETRY_RANGES.iter().map(|(k, _)| *k).collect();
                return e(&format!("range must be one of {}", all.join(", ")), 400);
            }
            let node = qs("node");
            if let Some(n) = &node {
                if !api::is_prefix(n) {
                    return e("node must be 12 hex characters", 400);
                }
            }
            let store = Store::open(&st.db_path)?;
            j(api::telemetry_data(&store, &rng, None, node.as_deref())?)
        }
        "/api/settings" => {
            let store = Store::open(&st.db_path)?;
            let Some(s) = auth::session(&store, token.as_deref())? else { return e("Log in first.", 401) };
            if s.must_change {
                return e("Change the default password first.", 403);
            }
            j(api::settings_data(&store)?)
        }
        "/api/node" => {
            let key = qs("key").unwrap_or_default().to_lowercase();
            if !api::is_key(&key) {
                return e("key must be a 64-char hex public key", 400);
            }
            let store = Store::open(&st.db_path)?;
            match api::node_routes(&store, &key)? {
                Some(d) => j(d),
                None => e("unknown node", 404),
            }
        }
        "/api/chats" => {
            let store = Store::open(&st.db_path)?;
            j(api::chats(&store)?)
        }
        "/api/chat" => {
            let (ch, dm) = (qs("channel"), qs("dm"));
            let which = if let Some(c) = ch.filter(|c| (1..=3).contains(&c.len()) && c.chars().all(|x| x.is_ascii_digit())) {
                Thread::Channel(c.parse().unwrap())
            } else if let Some(d) = dm.map(|d| d.to_lowercase()).filter(|d| api::is_prefix(d)) {
                Thread::Dm(d)
            } else {
                return e("need channel=<number> or dm=<12 hex>", 400);
            };
            let store = Store::open(&st.db_path)?;
            j(api::chat_thread(&store, &which, 500)?)
        }
        "/api/map" => {
            let store = Store::open(&st.db_path)?;
            j(api::map_data(&store)?)
        }
        "/api/messages" => {
            let store = Store::open(&st.db_path)?;
            j(api::messages(&store, 100)?)
        }
        "/api/health" => j(json!({"ok": true})),
        _ => Ok(GetOut::NotFound),
    }
}

async fn api_handler(State(st): State<Arc<AppState>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, req: Request) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let headers = req.headers().clone();
    let client = client_ip(&peer, &headers);
    if method == Method::GET {
        let st2 = st.clone();
        let p2 = path.clone();
        let r = tokio::task::spawn_blocking(move || do_get(&st2, &p2, &query, &headers)).await;
        return match r {
            Ok(Ok(GetOut::Json(r))) => json_response(r),
            Ok(Ok(GetOut::NotFound)) => html_error(404),
            Ok(Err(e)) => json_response(fail(e, &path)),
            Err(e) => {
                error!("request failed: {}: {}", path, e);
                json_response(error("internal error", 500))
            }
        };
    }
    if method != Method::POST {
        return html_error(501);
    }
    if !cross_site_ok(&headers) {
        return json_response(error("request refused (cross-site check)", 403));
    }
    let n: usize = match hget(&headers, "Content-Length") {
        None => 0,
        Some(v) => match v.trim().parse() {
            Ok(n) => n,
            Err(_) => return json_response(error("internal error", 500)),
        },
    };
    if n > MAX_BODY {
        return json_response(error("request too large", 413));
    }
    let bytes = match axum::body::to_bytes(req.into_body(), MAX_BODY).await {
        Ok(b) => b,
        Err(_) => return json_response(error("request too large", 413)),
    };
    let raw = &bytes[..bytes.len().min(n)];
    let parsed: Option<Map<String, Value>> = if raw.is_empty() {
        Some(Map::new())
    } else {
        match serde_json::from_slice::<Value>(raw) {
            Ok(Value::Object(m)) => Some(m),
            _ => None,
        }
    };
    let Some(body) = parsed else { return json_response(error("body must be a JSON object", 400)) };
    let p2 = path.clone();
    let r = tokio::task::spawn_blocking(move || do_post(&st, &p2, &headers, body, &client)).await;
    match r {
        Ok(Ok(r)) => json_response(r),
        Ok(Err(e)) => json_response(fail(e, &path)),
        Err(e) => {
            error!("request failed: {}: {}", path, e);
            json_response(error("internal error", 500))
        }
    }
}

async fn not_found() -> Response {
    html_error(404)
}

/// The whole site: /api/*, /tiles/* (Range requests, cached a day), and the page itself.
pub fn router(db_path: PathBuf, web_dir: Option<PathBuf>, tiles_dir: Option<PathBuf>) -> Router {
    let state = Arc::new(AppState { db_path, throttle: LoginThrottle::new() });
    let mut app = Router::new()
        .route("/api/", any(api_handler))
        .route("/api/{*rest}", any(api_handler))
        .with_state(state);
    if let Some(t) = tiles_dir {
        // Not re-compressed: PMTiles tiles are already compressed and fetched with Range requests.
        let tiles = tower::ServiceBuilder::new()
            .layer(SetResponseHeaderLayer::overriding(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400")))
            .service(ServeDir::new(t));
        app = app.nest_service("/tiles", tiles);
    }
    match web_dir {
        Some(w) => {
            // "no-cache" = always ask whether a file changed (a cheap 304 if not).
            let site = tower::ServiceBuilder::new()
                .layer(SetResponseHeaderLayer::overriding(header::CACHE_CONTROL, HeaderValue::from_static("no-cache")))
                .layer(CompressionLayer::new().gzip(true).zstd(true))
                .service(ServeDir::new(w).append_index_html_on_directories(true));
            app.fallback_service(site)
        }
        None => app.fallback(not_found),
    }
}

/// Serve until `shutdown` resolves.
pub async fn serve(
    listen: &str,
    db_path: PathBuf,
    web_dir: Option<PathBuf>,
    tiles_dir: Option<PathBuf>,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(listen).await.map_err(|e| anyhow::anyhow!("cannot listen on {listen}: {e}"))?;
    info!(
        "web on http://{} (static={} tiles={})",
        listener.local_addr()?,
        web_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "-".into()),
        tiles_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "-".into())
    );
    let app = router(db_path, web_dir, tiles_dir);
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}

/// For tests: serve on an already-bound listener.
pub async fn serve_on(
    listener: tokio::net::TcpListener,
    db_path: PathBuf,
    web_dir: Option<PathBuf>,
    tiles_dir: Option<PathBuf>,
) -> anyhow::Result<()> {
    let app = router(db_path, web_dir, tiles_dir);
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qs_and_netloc() {
        let q = parse_qs("channel=0%3Bdrop&dm=&x=a+b&x=c");
        assert_eq!(q.get("channel").unwrap(), "0;drop");
        assert!(q.get("dm").is_none());
        assert_eq!(q.get("x").unwrap(), "a b");
        assert_eq!(netloc("http://h:1/x"), "h:1");
        assert_eq!(netloc("null"), "");
    }
}
