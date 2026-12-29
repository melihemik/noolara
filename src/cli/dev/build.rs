//! Building the program with cargo.

use super::colors;
use crate::error::{Error, Result};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

pub(super) struct Built {
    /// The programs, or the mistakes that the compiler has found, as it shows them in a terminal. If
    /// there are none of these either, it was cargo that has complained.
    pub programs: Result<Vec<PathBuf>, Vec<String>>,
    /// The directories of the crates that aren't downloaded, as far as cargo has come: that of the
    /// application, and those that it finds by their path, such as its engines.
    pub crates: BTreeSet<PathBuf>,
}

/// A line of what cargo prints for other programs.
#[derive(Deserialize)]
struct Message {
    reason: String,
    package_id: Option<String>,
    manifest_path: Option<PathBuf>,
    message: Option<Diagnostic>,
    target: Option<Target>,
    executable: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Diagnostic {
    level: String,
    message: String,
    rendered: Option<String>,
}

#[derive(Deserialize)]
struct Target {
    kind: Vec<String>,
}

/// Build the application in this directory. What the compiler has to say goes to the terminal, as
/// always.
pub(super) async fn build(root: &Path) -> Result<Built> {
    let mut cargo = Command::new("cargo");
    cargo.args(["build", "--message-format=json-diagnostic-rendered-ansi"]);
    let cargo = cargo.current_dir(root).stdin(Stdio::null()).stdout(Stdio::piped()).kill_on_drop(true).spawn();
    let mut cargo = cargo.map_err(|e| Error::msg(format!("cargo can't be started: {e}")))?;
    let (mut programs, mut mistakes, mut crates) = (Vec::new(), Vec::new(), BTreeSet::new());
    if let Some(output) = cargo.stdout.take() {
        let mut lines = BufReader::new(output).lines();
        while let Some(line) = lines.next_line().await? {
            // Build scripts and macros may print something else.
            let Ok(Message { reason, package_id, manifest_path, message, target, executable }) = serde_json::from_str(&line) else {
                println!("{line}");
                continue;
            };
            if package_id.is_some_and(|id| id.starts_with("path+")) {
                crates.extend(manifest_path.as_deref().and_then(Path::parent).map(Path::to_path_buf));
            }
            match (reason.as_str(), message, executable) {
                ("compiler-message", Some(message), _) => {
                    let text = message.rendered.unwrap_or(message.message.clone());
                    eprint!("{}", if colors::are_welcome() { text.clone() } else { colors::remove(&text) });
                    // The last one only counts them.
                    if message.level.starts_with("error") && !message.message.starts_with("aborting due to") {
                        mistakes.push(text);
                    }
                }
                ("compiler-artifact", _, Some(program)) if target.is_some_and(|target| target.kind.iter().any(|kind| kind == "bin")) => {
                    programs.push(program);
                }
                _ => {}
            }
        }
    }
    let programs = if cargo.wait().await?.success() { Ok(programs) } else { Err(mistakes) };
    Ok(Built { programs, crates })
}
