//! The HTTP server (Puma's role): actix-web transport, static files from `public/`,
//! fingerprinted assets under `/assets`, the `/cable` WebSocket and CORS.

use crate::app::App;
use crate::error::{Error, Result};
use crate::http::Request;
use actix_web::http::StatusCode;
use actix_web::{HttpRequest, HttpResponse, web};
use futures_util::StreamExt;
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Start the server and block until it stops.
pub async fn serve(app: App) -> Result<()> {
    let (host, port) = (app.config().server.host.clone(), app.config().server.port);
    serve_on(app, &host, port).await
}

/// Start the server on a specific address.
pub async fn serve_on(app: App, host: &str, port: u16) -> Result<()> {
    let config = app.config().clone();
    let bind = (host.to_string(), port);
    log::info!(
        "=> Booting noolara {} ({} environment)\n* Listening on http://{}:{}\nUse Ctrl-C to stop",
        env!("CARGO_PKG_VERSION"),
        config.env.as_str(),
        bind.0,
        bind.1
    );
    let max_payload = config.security.max_payload_bytes;
    let cors = config.cors.clone();
    let data = web::Data::new(app);
    let server = actix_web::HttpServer::new(move || {
        let cors_mw = if cors.allow_origin.is_empty() {
            actix_cors::Cors::default().allowed_origin_fn(|_, _| false)
        } else {
            let mut c = actix_cors::Cors::default()
                .allowed_methods(cors.allowed_methods.iter().map(|s| s.as_str()).collect::<Vec<_>>())
                .allow_any_header()
                .max_age(cors.max_age);
            if cors.allow_origin == "*" {
                c = c.allow_any_origin();
            } else {
                for o in cors.allow_origin.split(',') {
                    c = c.allowed_origin(o.trim());
                }
            }
            c
        };
        actix_web::App::new()
            .app_data(data.clone())
            .app_data(web::PayloadConfig::new(max_payload))
            .wrap(actix_web::middleware::Condition::new(!cors.allow_origin.is_empty(), cors_mw))
            .route("/cable", web::get().to(cable))
            .default_service(web::to(dispatch))
    })
    .workers(config.server.workers.max(1))
    .bind(bind)
    .map_err(Error::Io)?;
    server.run().await.map_err(Error::Io)
}

fn trusted_proxy(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
        IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// Convert an actix request into a noolara [`Request`].
fn to_request(req: &HttpRequest, body: web::Bytes) -> Request {
    let peer = req.peer_addr().map(|a| a.ip());
    let trusted = peer.as_ref().map(trusted_proxy).unwrap_or(false);
    let header = |name: &str| req.headers().get(name).and_then(|v| v.to_str().ok()).map(String::from);
    // Like Rails' remote_ip: only believe X-Forwarded-* when the peer is a trusted proxy.
    let remote_ip = if trusted {
        header("x-forwarded-for")
            .and_then(|v| {
                v.split(',').map(|s| s.trim().to_string()).rfind(|s| s.parse::<IpAddr>().map(|ip| !trusted_proxy(&ip)).unwrap_or(false))
            })
            .or_else(|| peer.map(|p| p.to_string()))
    } else {
        peer.map(|p| p.to_string())
    };
    let scheme = if trusted {
        header("x-forwarded-proto").unwrap_or_else(|| req.connection_info().scheme().to_string())
    } else {
        req.connection_info().scheme().to_string()
    };
    let host = header("host").unwrap_or_else(|| req.connection_info().host().to_string());
    Request {
        method: req.method().as_str().to_string(),
        path: req.path().to_string(),
        query: req.query_string().to_string(),
        headers: req
            .headers()
            .iter()
            .filter_map(|(k, v)| v.to_str().ok().map(|v| (k.as_str().to_ascii_lowercase(), v.to_string())))
            .collect(),
        body,
        remote_ip,
        scheme,
        host,
    }
}

fn to_actix(res: crate::http::Response) -> HttpResponse {
    let mut builder = HttpResponse::build(StatusCode::from_u16(res.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR));
    for (k, v) in &res.headers {
        builder.append_header((k.as_str(), v.as_str()));
    }
    for c in &res.cookies {
        builder.append_header(("set-cookie", c.to_header()));
    }
    builder.body(res.body)
}

/// Resolve a request path inside `dir` without escaping it.
pub(crate) fn safe_join(dir: &Path, request_path: &str) -> Option<PathBuf> {
    let decoded = percent_encoding::percent_decode_str(request_path).decode_utf8().ok()?;
    let rel = Path::new(decoded.trim_start_matches('/'));
    if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    let full = dir.join(rel);
    if full.is_dir() {
        let index = full.join("index.html");
        return index.is_file().then_some(index);
    }
    full.is_file().then_some(full)
}

/// A static file for this request, from `public/` or the asset directories.
fn static_file(app: &App, path: &str) -> Option<PathBuf> {
    if path == "/" || path.contains('\0') {
        return None;
    }
    if let Some(asset) = path.strip_prefix("/assets/") {
        for dir in app.asset_dirs() {
            if let Some(f) = safe_join(dir, asset) {
                return Some(f);
            }
        }
    }
    safe_join(&app.config().path("public"), path)
}

async fn dispatch(req: HttpRequest, body: web::Bytes, app: web::Data<App>) -> HttpResponse {
    let request = to_request(&req, body);
    // Host authorization comes first, as in Rails' middleware stack.
    if matches!(req.method().as_str(), "GET" | "HEAD") && app.is_host_allowed(&request.host)
        && let Some(file) = static_file(&app, req.path())
            && let Ok(named) = actix_files::NamedFile::open_async(&file).await {
                let mut res = named.use_etag(true).use_last_modified(true).into_response(&req);
                if req.path().starts_with("/assets/") && req.query_string().starts_with("v=") {
                    res.headers_mut().insert(
                        actix_web::http::header::CACHE_CONTROL,
                        actix_web::http::header::HeaderValue::from_static("public, max-age=31536000, immutable"),
                    );
                }
                return res;
            }
    to_actix(app.handle(request).await)
}

/// `/cable`: ActionCable WebSocket endpoint.
async fn cable(req: HttpRequest, stream: web::Payload, app: web::Data<App>) -> std::result::Result<HttpResponse, actix_web::Error> {
    let app: App = app.get_ref().clone();
    let request = to_request(&req, web::Bytes::new());
    // Reject cross-site WebSocket hijacking (ActionCable's allowed_request_origins).
    if let Some(origin) = request.header("origin") {
        let origin_host = origin.split("://").nth(1).unwrap_or(origin);
        if origin_host != request.host && !app.config().env.is_development() {
            log::warn!("[ActionCable] rejected origin {origin}");
            return Ok(HttpResponse::Forbidden().finish());
        }
    }
    let session = app.session_from_request(&request);
    let (mut response, mut ws, msg_stream) = actix_ws::handle(&req, stream)?;
    let offered = request.header("sec-websocket-protocol").unwrap_or("");
    if offered.split(',').any(|p| p.trim() == crate::cable::PROTOCOL) {
        response.headers_mut().insert(
            actix_web::http::header::SEC_WEBSOCKET_PROTOCOL,
            actix_web::http::header::HeaderValue::from_static(crate::cable::PROTOCOL),
        );
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let mut msg_stream = msg_stream.max_frame_size(1 << 20).aggregate_continuations();

    actix_web::rt::spawn(async move {
        let mut conn = crate::cable::Connection::open(app, session, tx);
        let mut ping = tokio::time::interval(Duration::from_secs(3));
        loop {
            tokio::select! {
                Some(out) = rx.recv() => {
                    if ws.text(out).await.is_err() { break; }
                }
                _ = ping.tick() => {
                    if ws.text(crate::cable::Connection::ping_frame()).await.is_err() { break; }
                }
                msg = msg_stream.next() => {
                    match msg {
                        Some(Ok(actix_ws::AggregatedMessage::Text(text))) => conn.receive(&text).await,
                        Some(Ok(actix_ws::AggregatedMessage::Ping(bytes))) => {
                            if ws.pong(&bytes).await.is_err() { break; }
                        }
                        Some(Ok(actix_ws::AggregatedMessage::Close(_))) | None | Some(Err(_)) => break,
                        Some(Ok(_)) => {}
                    }
                }
            }
        }
        conn.close().await;
        let _ = ws.close(None).await;
    });
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_traversal_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("robots.txt"), "x").unwrap();
        assert!(safe_join(dir.path(), "/robots.txt").is_some());
        assert!(safe_join(dir.path(), "/../etc/passwd").is_none());
        assert!(safe_join(dir.path(), "/%2e%2e/etc/passwd").is_none());
        assert!(safe_join(dir.path(), "/missing.txt").is_none());
    }
}
