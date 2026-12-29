//! The HTTP server (Puma's role): it reads requests from the network, gives them to
//! [`App::handle`] and writes the responses.

use crate::app::App;
use crate::cable;
use crate::error::{Error, Result};
use crate::http::{Body, Request, Response};
use crate::monitoring::ErrorReport;
use actix_web::body::{BodyStream, SizedStream};
use actix_web::dev::{Server, ServerHandle};
use actix_web::http::StatusCode;
use actix_web::http::header::{HeaderName, HeaderValue};
use actix_web::middleware::{Compress, Condition};
use actix_web::{HttpRequest, HttpResponse, HttpResponseBuilder, web};
use bytes::{Bytes, BytesMut};
use futures_util::{StreamExt, stream};
use std::future::pending;
use std::net::TcpListener;
use std::time::Duration;

/// Start the server and block until it stops.
pub async fn serve(app: App) -> Result<()> {
    let (host, port) = (app.config().server.host.clone(), app.config().server.port);
    serve_on(app, &host, port).await
}

/// Start the server on a specific address.
pub async fn serve_on(app: App, host: &str, port: u16) -> Result<()> {
    serve_at(app, Place::Address(host, port)).await
}

/// Where a server listens.
pub(crate) enum Place<'a> {
    /// At this port of a host.
    Address(&'a str, u16),
    /// At a socket that isn't its own: `noolara dev` has lent it. When the code has changed, this
    /// program ends, and the next one goes on with the requests that wait there.
    Lent(TcpListener),
}

pub(crate) async fn serve_at(app: App, place: Place<'_>) -> Result<()> {
    let address = match &place {
        Place::Address(host, port) => format!("{host}:{port}"),
        Place::Lent(socket) => socket.local_addr()?.to_string(),
    };
    log::info!(
        "=> Booting noolara {} ({} environment)\n* Listening on http://{address}\nUse Ctrl-C to stop",
        env!("CARGO_PKG_VERSION"),
        app.config().env,
    );
    let (_, server) = bind(&app, place, app.config().server.workers, || {})?;
    // These run here instead of between the requests of one of the server's threads.
    app.jobs().start_in_server();
    app.cable().start_in_server();
    let stopping = tokio::spawn(stop_when_asked(app.clone(), server.handle()));
    let outcome = server.await;
    stopping.abort();
    app.jobs().stop().await;
    Ok(outcome?)
}

/// A server that starts to answer when it's awaited, and its port: a free one instead of 0. Each of
/// its threads does something at its start.
pub(crate) fn bind(app: &App, place: Place<'_>, workers: usize, on_start: impl Fn() + Clone + Send + 'static) -> Result<(u16, Server)> {
    let config = app.config().server.clone();
    let data = web::Data::new(app.clone());
    let server = actix_web::HttpServer::new(move || {
        on_start();
        actix_web::App::new()
            .app_data(data.clone())
            .wrap(Condition::new(config.compress, Compress::default()))
            .default_service(web::to(dispatch))
    });
    let server = server.workers(workers.max(1)).disable_signals().shutdown_timeout(config.shutdown_timeout);
    let server = match place {
        Place::Address(host, port) => server.bind((host, port)).map_err(|e| cannot_listen(host, port, &e))?,
        // Somebody is waiting for the next program.
        Place::Lent(socket) => server.shutdown_timeout(config.shutdown_timeout.min(2)).listen(socket)?,
    };
    let port = server.addrs().first().map_or(0, |address| address.port());
    Ok((port, server.run()))
}

pub(crate) fn cannot_listen(host: &str, port: u16, error: &std::io::Error) -> Error {
    let is_used = error.kind() == std::io::ErrorKind::AddrInUse;
    let reason = if is_used { "another program is using this port".into() } else { error.to_string() };
    Error::Config(format!("can't listen on {host}:{port}: {reason}"))
}

/// Take no more requests as soon as the process is asked to end. Those that are being answered
/// have some time, unless somebody is in a hurry and has pressed Ctrl-C.
async fn stop_when_asked(app: App, server: ServerHandle) {
    let is_patient = asked_to_end().await == Asked::Politely;
    log::info!("Stopping");
    if is_patient {
        close_door(&server).await;
    }
    app.end();
    if is_patient {
        // Ctrl-C, or being asked once more, ends the waiting.
        tokio::select! {
            _ = server.stop(true) => return,
            _ = asked_to_end() => {}
        }
    }
    server.stop(false).await;
}

/// Take no more connections, and leave the threads a moment for those that are there already. They
/// would be dropped when the server stops.
pub(crate) async fn close_door(server: &ServerHandle) {
    server.pause().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
}

#[derive(Debug, PartialEq)]
pub(crate) enum Asked {
    /// SIGTERM, which is how servers are asked to end.
    Politely,
    /// Ctrl-C
    ByHand,
}

/// Wait until the process is asked to end.
pub(crate) async fn asked_to_end() -> Asked {
    #[cfg(unix)]
    if let Ok(mut terminate) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        return tokio::select! {
            _ = tokio::signal::ctrl_c() => Asked::ByHand,
            _ = terminate.recv() => Asked::Politely,
        };
    }
    let _ = tokio::signal::ctrl_c().await;
    Asked::ByHand
}

async fn dispatch(http: HttpRequest, payload: web::Payload, app: web::Data<App>) -> actix_web::Result<HttpResponse> {
    let mut request = to_request(&http, &app);
    if cable::wants_cable(&app, &http) {
        return cable::accept(&app, &http, payload, request);
    }
    let method = request.method.clone();
    if app.storage().receives(&request) {
        let response = pass_on(&app, request, payload).await;
        return Ok(to_http(&app, response, &method));
    }
    let limit = app.mailboxes().limit_for(&request).unwrap_or(app.config().security.max_payload_bytes);
    let response = match read_body(&request, payload, limit).await {
        Ok(body) => {
            request.body = body;
            app.handle(request).await
        }
        Err(e) => app.refuse(request, e).await,
    };
    Ok(to_http(&app, response, &method))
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

/// Files for a service can be large, so it gets them while they arrive.
async fn pass_on(app: &App, mut request: Request, mut payload: web::Payload) -> Response {
    let (sender, mut receiver) = tokio::sync::mpsc::channel::<Result<Bytes>>(4);
    request.arriving = Some(Body::stream(stream::poll_fn(move |context| receiver.poll_recv(context))));
    let forward = async move {
        while let Some(chunk) = payload.next().await {
            let chunk = chunk.map_err(|e| Error::BadRequest(format!("the body could not be read: {e}")));
            let is_last = chunk.is_err();
            if sender.send(chunk).await.is_err() || is_last {
                break;
            }
        }
    };
    let mut handled = std::pin::pin!(app.handle(request));
    tokio::select! {
        response = &mut handled => response,
        _ = forward => handled.await,
    }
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
        arriving: None,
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

fn to_http(app: &App, mut response: Response, method: &str) -> HttpResponse {
    // The compressed page isn't the same byte for byte, which a strong tag would promise.
    if app.config().server.compress
        && let Some(etag) = response.header("etag").filter(|etag| etag.starts_with('"'))
        && response.content_type().is_some_and(|mime| mime.starts_with("text/") || mime.contains("javascript") || mime.contains("json"))
    {
        let etag = format!("W/{etag}");
        response.set_header("etag", etag);
    }
    let mut http = HttpResponse::build(StatusCode::from_u16(response.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR));
    let size = response.header("content-length").and_then(|size| size.parse::<u64>().ok());
    let id = response.header("x-request-id").map(String::from);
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
    // Browsers ask for the events again, and then another process may answer.
    let is_endless = response.content_type().is_some_and(|mime| mime.starts_with("text/event-stream"));
    match response.body.into_parts() {
        Ok(bytes) => http.body(bytes),
        Err((size, chunks)) => {
            let ending = app.ending();
            let chunks = chunks.take_until(async move { if is_endless { ending.await } else { pending().await } });
            let app = app.clone();
            let chunks = chunks.map(move |chunk| {
                chunk.inspect_err(|error| {
                    log::error!("a response broke off: {error}");
                    ErrorReport::unhandled(error, "controller").with("request_id", &id).tell_about(&app);
                })
            });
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
