//! The HTTP server (Puma's role): it reads requests from the network, gives them to
//! [`App::handle`] and writes the responses. WebSockets connect at `/cable`.

use crate::app::App;
use crate::error::{Error, Result};
use crate::http::{Request, Response, url};
use actix_web::body::{BodyStream, SizedStream};
use actix_web::http::StatusCode;
use actix_web::http::header::{HeaderName, HeaderValue, SEC_WEBSOCKET_PROTOCOL};
use actix_web::middleware::{Compress, Condition};
use actix_web::{HttpRequest, HttpResponse, HttpResponseBuilder, web};
use bytes::{Bytes, BytesMut};
use futures_util::{StreamExt, stream};
use std::time::Duration;

/// Start the server and block until it stops.
pub async fn serve(app: App) -> Result<()> {
    let (host, port) = (app.config().server.host.clone(), app.config().server.port);
    serve_on(app, &host, port).await
}

/// Start the server on a specific address.
pub async fn serve_on(app: App, host: &str, port: u16) -> Result<()> {
    let config = app.config().clone();
    log::info!(
        "=> Booting noolara {} ({} environment)\n* Listening on http://{host}:{port}\nUse Ctrl-C to stop",
        env!("CARGO_PKG_VERSION"),
        config.env,
    );
    let data = web::Data::new(app.clone());
    let server = actix_web::HttpServer::new(move || {
        actix_web::App::new()
            .app_data(data.clone())
            .wrap(Condition::new(config.server.compress, Compress::default()))
            .route("/cable", web::get().to(cable))
            .default_service(web::to(dispatch))
    });
    let server = server.workers(config.server.workers.max(1)).bind((host, port)).map_err(|e| {
        let reason = if e.kind() == std::io::ErrorKind::AddrInUse { "another program is using this port".into() } else { e.to_string() };
        Error::Config(format!("can't listen on {host}:{port}: {reason}"))
    })?;
    // Jobs run here instead of between the requests of one of the server's threads.
    app.jobs().start_in_server();
    let outcome = server.run().await;
    app.jobs().stop().await;
    Ok(outcome?)
}

/// Wait for Ctrl-C, or for SIGTERM, which is how servers are asked to end.
pub(crate) async fn asked_to_end() {
    #[cfg(unix)]
    if let Ok(mut terminate) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

async fn dispatch(http: HttpRequest, payload: web::Payload, app: web::Data<App>) -> HttpResponse {
    let mut request = to_request(&http, &app);
    let method = request.method.clone();
    let response = match read_body(&request, payload, app.config().security.max_payload_bytes).await {
        Ok(body) => {
            request.body = body;
            app.handle(request).await
        }
        Err(e) => app.refuse(request, e).await,
    };
    to_http(response, &method, app.config().server.compress)
}

/// The body, unless it is larger than allowed. That is often clear before it's there.
async fn read_body(request: &Request, mut payload: web::Payload, limit: usize) -> Result<Bytes> {
    let too_large = || Error::Status(413, format!("The request is larger than {}", crate::support::number_to_human_size(limit as u64)));
    let announced = request.header("content-length").and_then(|size| size.trim().parse::<usize>().ok()).unwrap_or(0);
    if announced > limit {
        return Err(too_large());
    }
    let mut body = BytesMut::with_capacity(announced);
    while let Some(chunk) = payload.next().await {
        let chunk = chunk.map_err(|e| Error::BadRequest(format!("the body could not be read: {e}")))?;
        if body.len() + chunk.len() > limit {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

/// The request, as it was before the proxies in front of the app passed it on.
fn to_request(http: &HttpRequest, app: &App) -> Request {
    let text = |value: &HeaderValue| String::from_utf8_lossy(value.as_bytes()).into_owned();
    let host = http.headers().get("host").map(text).or_else(|| http.uri().authority().map(|host| host.to_string()));
    let peer = http.peer_addr().map(|address| address.ip().to_canonical());
    let mut request = Request {
        method: http.method().as_str().to_string(),
        path: http.path().to_string(),
        query: http.query_string().to_string(),
        headers: http.headers().iter().map(|(name, value)| (name.as_str().to_string(), text(value))).collect(),
        body: Bytes::new(),
        remote_ip: None,
        scheme: "http".into(),
        host: host.unwrap_or_else(|| "localhost".into()),
    };
    let Some(peer) = peer else { return request };
    let proxies = app.trusted_proxies();
    request.remote_ip = Some(proxies.client(peer, request.header_values("x-forwarded-for")).to_string());
    if proxies.trusts(peer) {
        let list = |name| request.header_values(name).flat_map(|value| value.split(',')).map(|item| item.trim().to_ascii_lowercase());
        // The first proxy knows how the client has connected; the last one can't be fooled about the host.
        let scheme = list("x-forwarded-proto").find(|scheme| matches!(scheme.as_str(), "http" | "https"));
        let host = list("x-forwarded-host").rfind(|host| !host.is_empty());
        request.scheme = scheme.unwrap_or(request.scheme);
        request.host = host.unwrap_or(request.host);
    }
    request
}

fn to_http(mut response: Response, method: &str, compresses: bool) -> HttpResponse {
    // The compressed page isn't the same byte for byte, which a strong tag would promise.
    if compresses
        && let Some(etag) = response.header("etag").filter(|etag| etag.starts_with('"'))
        && response.content_type().is_some_and(|mime| mime.starts_with("text/") || mime.contains("javascript") || mime.contains("json"))
    {
        let etag = format!("W/{etag}");
        response.set_header("etag", etag);
    }
    let mut http = HttpResponse::build(StatusCode::from_u16(response.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR));
    let size = response.header("content-length").and_then(|size| size.parse::<u64>().ok());
    for (name, value) in response.headers.iter().filter(|(name, _)| name != "content-length") {
        append_header(&mut http, name, value);
    }
    for cookie in &response.cookies {
        append_header(&mut http, "set-cookie", &cookie.to_header());
    }
    if method == "HEAD" {
        // Without a body, but with the size that it has for GET.
        let nothing = stream::empty::<Result<Bytes, std::io::Error>>();
        return match size {
            Some(size) => http.body(SizedStream::new(size, nothing)),
            None if matches!(response.status, 204 | 304) => http.finish(),
            None => http.body(BodyStream::new(nothing)),
        };
    }
    match response.body.into_parts() {
        Ok(bytes) => http.body(bytes),
        Err((size, chunks)) => {
            let chunks = chunks.map(|chunk| chunk.inspect_err(|e| log::error!("a response broke off: {e}")));
            match size {
                Some(size) => http.body(SizedStream::new(size, chunks)),
                None => http.body(BodyStream::new(chunks)),
            }
        }
    }
}

/// A header with line breaks could smuggle in others, so it's left out.
fn append_header(http: &mut HttpResponseBuilder, name: &str, value: &str) {
    match (HeaderName::from_bytes(name.as_bytes()), HeaderValue::from_bytes(value.as_bytes())) {
        (Ok(name), Ok(value)) => {
            http.append_header((name, value));
        }
        _ => log::error!("the header {name:?} can't have the value {value:?}"),
    }
}

/// Whether a page may open a WebSocket. Browsers let every page try, and send the cookies along.
fn is_allowed_origin(app: &App, request: &Request) -> bool {
    let Some(origin) = request.header("origin") else { return true };
    let host = url::host_of(origin).unwrap_or_default();
    host == request.host_name() || app.trusts_origin(origin) || app.config().env.is_development() && app.is_host_allowed(&host)
}

/// `/cable`: ActionCable WebSocket endpoint.
async fn cable(http: HttpRequest, stream: web::Payload, app: web::Data<App>) -> std::result::Result<HttpResponse, actix_web::Error> {
    let app: App = app.get_ref().clone();
    let request = to_request(&http, &app);
    if !app.is_host_allowed(&request.host) || !is_allowed_origin(&app, &request) {
        log::warn!("[ActionCable] refused a connection to {} from {}", request.host, request.header("origin").unwrap_or("-"));
        return Ok(HttpResponse::Forbidden().finish());
    }
    let session = app.session_from_request(&request);
    let (mut response, mut ws, msg_stream) = actix_ws::handle(&http, stream)?;
    let offered = request.header("sec-websocket-protocol").unwrap_or("");
    if offered.split(',').any(|p| p.trim() == crate::cable::PROTOCOL) {
        response.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(crate::cable::PROTOCOL));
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
