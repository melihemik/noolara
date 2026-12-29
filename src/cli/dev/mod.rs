//! `noolara dev`: the server for those who work on the application. Rails reads code again when it
//! has changed. Here the program has to be built again, which this does by itself, and it starts
//! the new one.
//!
//! All these programs listen at the same socket. It belongs to this process, which lends it to one
//! after the other. So nobody is turned away between two of them: the requests wait until the next
//! one can answer. If there is none, because the code has mistakes, this process answers with a
//! page that shows them.

mod build;
mod colors;
mod page;
mod sources;

use super::args::Args;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::server::{asked_to_end, cannot_listen};
use build::build;
use page::Page;
use sources::Sources;
use std::net::TcpListener;
use std::process::Stdio;
use std::time::{Duration, SystemTime};
use tokio::process::{Child, Command};

/// Tells a server that its standard input is the socket to listen at.
const LENT: &str = "NOOLARA_SOCKET";
/// How long a program may take to finish what it has begun.
const PATIENCE: Duration = Duration::from_secs(5);

struct Workshop<'a> {
    config: &'a Config,
    host: String,
    port: u16,
    socket: Option<TcpListener>,
    sources: Sources,
    server: Option<Child>,
}

/// Build the application and start its server, again whenever the code changes.
pub(super) async fn run(config: &Config, args: &Args) -> Result<()> {
    let host = args.option("--binding").unwrap_or(&config.server.host).to_string();
    let port = args.number("--port")?.unwrap_or(config.server.port);
    let mut workshop = Workshop { config, host, port, socket: None, sources: Sources::new(&config.root), server: None };
    // To know now if another program is using the port, and not when everything is built.
    workshop.socket()?;
    let outcome = tokio::select! {
        outcome = workshop.work() => outcome,
        _ = asked_to_end() => Ok(()),
    };
    end(&mut workshop.server).await;
    outcome
}

impl Workshop<'_> {
    async fn work(&mut self) -> Result<()> {
        loop {
            let since = SystemTime::now();
            let (built, ()) = tokio::join!(build(&self.config.root), end(&mut self.server));
            let built = built?;
            self.sources.learn(&built, since);
            if self.sources.have_changed() {
                self.tell_news();
                continue;
            }
            let page = match built.programs {
                Err(mistakes) => Page::about(mistakes),
                Ok(_) => {
                    let server = self.start()?;
                    let server = self.server.insert(server);
                    let status = tokio::select! {
                        _ = self.sources.change() => None,
                        status = server.wait() => Some(status?),
                    };
                    let Some(status) = status else {
                        self.tell_news();
                        continue;
                    };
                    self.server = None;
                    say(&format!("The application has ended by itself ({status})"));
                    Page::after(status)
                }
            };
            say("Waiting until a file changes");
            let socket = self.socket()?;
            page.show(socket, self.sources.change()).await?;
            self.tell_news();
        }
    }

    /// The socket that browsers connect to: the same one from the beginning to the end.
    fn socket(&mut self) -> Result<TcpListener> {
        let socket = match self.socket.take() {
            Some(socket) => socket,
            None => TcpListener::bind((&*self.host, self.port)).map_err(|e| cannot_listen(&self.host, self.port, &e))?,
        };
        Ok(self.socket.insert(socket).try_clone()?)
    }

    fn start(&mut self) -> Result<Child> {
        let mut program = Command::new("cargo");
        program.args(["run", "--quiet", "--", "server"]).current_dir(&self.config.root).kill_on_drop(true);
        program.env("NOOLARA_ENV", self.config.env.as_str());
        #[cfg(unix)]
        program.env(LENT, "stdin").stdin(Stdio::from(std::os::fd::OwnedFd::from(self.socket()?)));
        // Sockets can't be lent like that there, so browsers are turned away for a moment.
        #[cfg(not(unix))]
        {
            self.socket = None;
            program.args(["--port", &self.port.to_string(), "--binding", &self.host]);
        }
        program.spawn().map_err(|e| Error::msg(format!("the application can't be started: {e}")))
    }

    fn tell_news(&mut self) {
        if let Some(news) = self.sources.take_news() {
            say(&news);
        }
    }
}

fn say(text: &str) {
    if colors::are_welcome() { eprintln!("\x1b[1m=> {text}\x1b[0m") } else { eprintln!("=> {text}") }
}

/// Ask a program to end, and wait until it has finished what it does, but not for long.
async fn end(program: &mut Option<Child>) {
    if let Some(child) = program {
        if let Some(id) = child.id() {
            let mut command = if cfg!(windows) { Command::new("taskkill") } else { Command::new("sh") };
            match cfg!(windows) {
                true => command.args(["/T", "/F", "/PID", &id.to_string()]),
                false => command.args(["-c", &format!("kill -TERM {id}")]),
            };
            let _ = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().await;
        }
        if tokio::time::timeout(PATIENCE, child.wait()).await.is_err() {
            let _ = child.kill().await;
        }
    }
    *program = None;
}

/// The socket that this program should listen at, if it's one of those that `noolara dev` starts.
pub(super) fn lent_socket() -> Result<Option<TcpListener>> {
    #[cfg(unix)]
    if std::env::var_os(LENT).is_some() {
        use std::os::fd::AsFd;
        let socket = TcpListener::from(std::io::stdin().as_fd().try_clone_to_owned()?);
        let problem = |e| Error::msg(format!("{LENT} is set, but the standard input is no socket to listen at: {e}"));
        socket.local_addr().map_err(problem)?;
        return Ok(Some(socket));
    }
    Ok(None)
}
