//! What tests can hear about the app.

use super::TestClient;
use crate::app::{App, AppInner};
use crate::monitoring::{Event, OnError};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};

/// What was heard so far.
struct Heard<T>(Arc<Mutex<Vec<T>>>);

impl<T: Send + 'static> Heard<T> {
    fn new() -> Self {
        Heard(Arc::default())
    }

    fn listener(&self) -> impl Fn(T) + Send + Sync + 'static {
        let heard = self.0.clone();
        move |item| heard.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(item)
    }

    fn take(&self) -> Vec<T> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
    }
}

/// Listens until it's dropped, also by a test that fails.
struct Listening {
    app: Weak<AppInner>,
    listener: Arc<OnError>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        if let Some(app) = App::upgrade(&self.app) {
            app.watchers().forget(&self.listener);
        }
    }
}

impl TestClient {
    /// Do something, and hear about the [events](crate::monitoring#events) that happen meanwhile
    /// (`capture_notifications`):
    ///
    /// ```no_run
    /// # use noolara::testing::TestClient;
    /// # async fn f(client: TestClient) {
    /// let (page, queries) = client.capture_events("sql.record", client.get("/posts")).await;
    /// page.assert_ok();
    /// assert_eq!(queries.len(), 2, "one for the posts, and one for all of their authors");
    /// # }
    /// ```
    #[track_caller]
    pub fn capture_events<'a, T>(
        &'a self,
        names: &'a str,
        work: impl Future<Output = T> + 'a,
    ) -> impl Future<Output = (T, Vec<Event>)> + 'a {
        let heard = Heard::new();
        let listen = heard.listener();
        let subscriber = self.app().subscribe(names, move |event| listen(event.clone())).unwrap_or_else(|error| panic!("{error}"));
        async move {
            let outcome = work.await;
            drop(subscriber);
            (outcome, heard.take())
        }
    }

    /// Do something, and get the [errors](crate::monitoring#errors) that are reported meanwhile, as
    /// JSON (`capture_error_reports`):
    ///
    /// ```no_run
    /// # use noolara::testing::TestClient;
    /// # async fn f(client: TestClient) {
    /// let (page, errors) = client.capture_errors(client.get("/forecast")).await;
    /// page.assert_ok().assert_contains("There is no forecast");
    /// assert_eq!(errors[0]["message"], "the weather service doesn't answer");
    /// # }
    /// ```
    pub async fn capture_errors<T>(&self, work: impl Future<Output = T>) -> (T, Vec<Value>) {
        let heard = Heard::new();
        let listen = heard.listener();
        let listener = self.app().watchers().on_error(Box::new(move |report| listen(json!(report))));
        let listening = Listening { app: self.app().downgrade(), listener };
        let outcome = work.await;
        drop(listening);
        (outcome, heard.take())
    }
}
