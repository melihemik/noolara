//! The WebSocket itself.

use super::connection::{Command, End, Link, open};
use crate::app::App;
use crate::http::{Request, url};
use crate::monitoring::fault;
use actix_web::http::header::{HeaderValue, SEC_WEBSOCKET_PROTOCOL};
use actix_web::{HttpRequest, HttpResponse, web};
use actix_ws::{AggregatedMessage, AggregatedMessageStream, Session};
use futures_util::StreamExt;
use std::future::Future;
use std::time::Duration;
use tokio::time::{Instant, interval_at, timeout};

const PROTOCOL: &str = "actioncable-v1-json";

/// The largest message that a client may send.
const MAX_MESSAGE: usize = 1 << 20;

/// How often clients hear that the connection works. They open another after twice that time.
const BEAT: Duration = Duration::from_secs(3);

/// How often they are asked to answer, and when to give up on those that don't. Networks vanish
/// without a word.
const CHECK: Duration = Duration::from_secs(30);
const SILENCE: Duration = Duration::from_secs(75);

/// Whether this is a request for the cable.
pub(crate) fn wants_cable(app: &App, http: &HttpRequest) -> bool {
    let path = &app.config().cable.path;
    let upgrade = http.headers().get("upgrade").and_then(|value| value.to_str().ok()).unwrap_or_default();
    !path.is_empty() && http.path() == path && upgrade.eq_ignore_ascii_case("websocket")
}

/// Whether a page may open a WebSocket. Browsers let every page try, and send the cookies along.
fn is_allowed_origin(app: &App, request: &Request) -> bool {
    let Some(origin) = request.header("origin") else { return true };
    let host = url::host_of(origin).unwrap_or_default();
    host == request.host_name() || app.trusts_origin(origin) || app.config().env.is_development() && app.is_host_allowed(&host)
}

pub(crate) fn accept(app: &App, http: &HttpRequest, payload: web::Payload, request: Request) -> actix_web::Result<HttpResponse> {
    let ip = request.remote_ip.clone().unwrap_or_else(|| "-".into());
    if !app.is_host_allowed(&request.host) || !is_allowed_origin(app, &request) {
        log::warn!("[ActionCable] refused a connection to {} from {} for {ip}", request.host, request.header("origin").unwrap_or("-"));
        return Ok(HttpResponse::Forbidden().finish());
    }
    let (mut response, session, messages) = actix_ws::handle(http, payload)?;
    let offered = request.header("sec-websocket-protocol").unwrap_or_default();
    if offered.split(',').any(|protocol| protocol.trim() == PROTOCOL) {
        response.headers_mut().insert(SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(PROTOCOL));
    }
    log::info!("Started GET \"{}\" [WebSocket] for {ip} at {}", request.path, chrono::Local::now().format("%Y-%m-%d %H:%M:%S %z"));
    let messages = messages.max_frame_size(MAX_MESSAGE).aggregate_continuations().max_continuation_size(MAX_MESSAGE);
    let (app, ending) = (app.clone(), app.ending());
    actix_web::rt::spawn(async move {
        match app.context_for_cable(request).await {
            Ok(c) => carry(open(c), session, messages, ending).await,
            // The client is going to try again.
            Err(error) => {
                fault(Some(app), "cable", "[ActionCable] can't read the session of a new connection", &error);
                let _ = session.close(None).await;
            }
        }
    });
    Ok(response)
}

/// Carry messages back and forth until one side has enough.
async fn carry(mut link: Link, mut session: Session, mut messages: AggregatedMessageStream, ending: impl Future<Output = ()>) {
    let start = Instant::now();
    let (mut beat, mut check) = (interval_at(start + BEAT, BEAT), interval_at(start + CHECK, CHECK));
    let mut last_heard = start;
    // While the app is busy with earlier messages of the client.
    let mut waiting: Option<Command> = None;
    let (mut ending, mut ended) = (std::pin::pin!(ending), std::pin::pin!(link.ended()));
    let end = loop {
        let frame = tokio::select! {
            end = &mut ended => break end,
            _ = &mut ending => break End::Restart,
            _ = beat.tick() => Some(format!(r#"{{"type":"ping","message":{}}}"#, chrono::Utc::now().timestamp())),
            frame = link.frames.next() => match frame {
                Some(frame) => Some(frame),
                None => break link.ended().await,
            },
            place = link.commands.reserve(), if waiting.is_some() => {
                if let (Ok(place), Some(command)) = (place, waiting.take()) {
                    place.send(command);
                }
                None
            }
            message = messages.next(), if waiting.is_none() => {
                last_heard = Instant::now();
                match message {
                    Some(Ok(AggregatedMessage::Text(text))) => waiting = Some(Command::Frame(text.into())),
                    Some(Ok(AggregatedMessage::Ping(bytes))) => {
                        if session.pong(&bytes).await.is_err() {
                            break End::Gone;
                        }
                    }
                    Some(Ok(AggregatedMessage::Close(_)) | Err(_)) | None => break End::Gone,
                    Some(Ok(_)) => {}
                }
                None
            }
            _ = check.tick(), if waiting.is_none() => {
                if last_heard.elapsed() > SILENCE || session.ping(b"").await.is_err() {
                    break End::Gone;
                }
                None
            }
        };
        if let Some(frame) = frame {
            // This takes a while if the client doesn't read.
            let sent = tokio::select! {
                sent = timeout(SILENCE, session.text(frame)) => sent,
                end = &mut ended => break end,
                _ = &mut ending => break End::Restart,
            };
            if !matches!(sent, Ok(Ok(()))) {
                break End::Gone;
            }
        }
    };
    let farewell = async {
        if let Some(frame) = end.frame() {
            let _ = session.text(frame).await;
        }
        // Until then the server doesn't stop.
        link.hang_up().await;
        let _ = session.close(None).await;
    };
    let _ = timeout(Duration::from_secs(5), farewell).await;
}
