//! The app on a port of its own, for browsers.

use crate::app::App;
use crate::error::{Error, Result};
use crate::monitoring::{Event, Subscriber};
use crate::server::{self, Place};
use crate::support::lock;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tokio::runtime::Builder;
use tokio::sync::oneshot;

thread_local! {
    /// Something in the threads that answer the requests of browsers. It's dropped at their end.
    static IN_SERVER: RefCell<Option<mpsc::Sender<()>>> = const { RefCell::new(None) };
}

/// A server for browsers, until this is dropped. Then nothing there holds on to the app.
pub(in crate::testing) struct Site {
    /// `http://localhost:1234`, where browsers allow all that they usually want HTTPS for.
    pub origin: String,
    /// The requests that the app has failed to answer.
    failures: Arc<Mutex<Vec<String>>>,
    are_expected: AtomicBool,
    _subscriber: Subscriber,
    ending: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Site {
    pub fn start(app: &App) -> Result<Site> {
        let failures = Arc::<Mutex<Vec<String>>>::default();
        let heard = failures.clone();
        let subscriber = app.subscribe("process_action.controller", move |event| {
            // The test can also send requests itself, and then it's its job to look at the answers.
            if IN_SERVER.with_borrow(Option::is_some) {
                lock(&heard).extend(failure(event));
            }
        })?;
        let (ready, is_ready) = mpsc::channel();
        let (ending, is_ending) = oneshot::channel();
        let app = app.clone();
        let thread = thread::spawn(move || {
            if let Err(e) = serve(app, &ready, is_ending) {
                let _ = ready.send(Err(e));
            }
        });
        let port = is_ready.recv().unwrap_or_else(|_| Err(Error::msg("the server for browsers doesn't start")))?;
        Ok(Site {
            origin: format!("http://localhost:{port}"),
            failures,
            are_expected: AtomicBool::new(false),
            _subscriber: subscriber,
            ending: Some(ending),
            thread: Some(thread),
        })
    }

    /// What has gone wrong in the app since the last time, unless the test wants it to.
    pub fn take_failures(&self) -> Option<String> {
        let failures = std::mem::take(&mut *lock(&self.failures));
        let is_problem = !failures.is_empty() && !self.are_expected.load(Ordering::Relaxed);
        is_problem.then(|| format!("the app has failed\n{}", failures.join("\n")))
    }

    pub fn expect_failures(&self) {
        self.are_expected.store(true, Ordering::Relaxed);
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        drop(self.ending.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(app: App, ready: &mpsc::Sender<Result<u16>>, is_ending: oneshot::Receiver<()>) -> Result<()> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let (in_use, is_unused) = mpsc::channel();
    runtime.block_on(async move {
        let on_start = move || IN_SERVER.set(Some(in_use.clone()));
        let (port, server) = server::bind(&app, Place::Address("127.0.0.1", 0), 1, on_start)?;
        app.jobs().start_in_server();
        app.cable().start_in_server();
        let _ = ready.send(Ok(port));
        let handle = server.handle();
        let server = tokio::spawn(server);
        let _ = is_ending.await;
        handle.stop(false).await;
        let _ = server.await;
        Ok::<(), Error>(())
    })?;
    drop(runtime);
    // Its threads have only been told to end. The next test may want to have the database as soon as
    // they have let go of it.
    let _ = is_unused.recv_timeout(Duration::from_secs(10));
    Ok(())
}

/// What a request has failed with, if that's a mistake of the app.
fn failure(event: &Event) -> Option<String> {
    let error = event.error.as_ref().filter(|_| event.payload["status"].as_u64().is_some_and(|status| status >= 500))?;
    let request = |name: &str| event.payload[name].as_str().unwrap_or_default();
    Some(format!("{} {}: {error}", request("method"), request("path")))
}
