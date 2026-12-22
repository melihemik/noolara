//! Server-sent events (`ActionController::Live::SSE`).

use crate::http::Response;
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use serde::Serialize;

/// A server-sent event: JavaScript receives it with `new EventSource("/events")`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Event {
    data: String,
    name: Option<String>,
    id: Option<String>,
    retry: Option<u64>,
}

impl Event {
    pub fn new(data: impl Into<String>) -> Self {
        Event { data: data.into(), ..Default::default() }
    }

    pub fn json<T: Serialize + ?Sized>(data: &T) -> crate::Result<Self> {
        Ok(Event::new(serde_json::to_string(data)?))
    }

    /// The kind of event, for `addEventListener(name, ...)`; `message` when not given.
    pub fn name(mut self, name: &str) -> Self {
        self.name = Some(one_line(name));
        self
    }

    /// The browser sends the last id as `Last-Event-ID` when it connects again.
    pub fn id(mut self, id: impl ToString) -> Self {
        self.id = Some(one_line(&id.to_string()));
        self
    }

    /// How many milliseconds the browser waits before it connects again.
    pub fn retry(mut self, milliseconds: u64) -> Self {
        self.retry = Some(milliseconds);
        self
    }
}

fn one_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

impl std::fmt::Display for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(name) = &self.name {
            writeln!(f, "event: {name}")?;
        }
        if let Some(id) = &self.id {
            writeln!(f, "id: {id}")?;
        }
        if let Some(retry) = &self.retry {
            writeln!(f, "retry: {retry}")?;
        }
        for line in self.data.replace("\r\n", "\n").split(['\r', '\n']) {
            writeln!(f, "data: {line}")?;
        }
        writeln!(f)
    }
}

impl Response {
    /// Send events for as long as the stream has some and the browser is connected. When the server
    /// stops, the response ends, and the browser asks again.
    ///
    /// ```
    /// use noolara::controller::Event;
    /// use noolara::prelude::*;
    ///
    /// async fn clock(_c: Context) -> noolara::Result<Response> {
    ///     Ok(Response::events(futures_util::stream::unfold((), |()| async {
    ///         tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    ///         Some((Event::new(Utc::now().to_rfc3339()).name("time"), ()))
    ///     })))
    /// }
    /// ```
    pub fn events(events: impl Stream<Item = Event> + Send + 'static) -> Self {
        Response::stream("text/event-stream", events.map(|event| Ok(Bytes::from(event.to_string()))))
            .with_header("cache-control", "no-store")
            // Asks nginx not to collect them first.
            .with_header("x-accel-buffering", "no")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn events() {
        let events = [Event::new("a\nb").name("x\ny").id(5).retry(100), Event::json(&[1, 2]).unwrap()];
        let response = Response::events(futures_util::stream::iter(events));
        assert_eq!(response.content_type(), Some("text/event-stream"));
        let body = response.body.into_bytes().await.unwrap();
        assert_eq!(body, "event: x y\nid: 5\nretry: 100\ndata: a\ndata: b\n\ndata: [1,2]\n\n");
    }
}
