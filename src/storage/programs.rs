//! Other programs on this computer that know what is in a file.

use crate::config::Config;
use crate::error::{Error, Result};
use crate::support::{StringExt, find_program};
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::time::timeout;

/// Files come from visitors, and some are made to keep a program busy for ever.
const PATIENCE: Duration = Duration::from_secs(30);
/// Nobody needs an image that is larger than this.
const LARGEST: usize = 64 << 20;

/// What is wrong with a file, for everybody to read. Another attempt can't change that.
pub(super) fn unusable(reason: impl std::fmt::Display) -> Error {
    Error::Status(422, format!("the file can't be used: {reason}"))
}

/// One that is installed, or not.
#[derive(Debug)]
pub(super) struct Program {
    /// What the settings say: its name, or where it is. Nobody wants it if there is nothing.
    name: String,
    place: PathBuf,
    path: OnceLock<Option<PathBuf>>,
}

impl Program {
    pub fn new(config: &Config, name: &str) -> Self {
        Program { name: name.into(), place: config.path(name), path: OnceLock::new() }
    }

    /// Where it is. Whoever installs it has to start the app again.
    fn path(&self) -> Option<&PathBuf> {
        let find = || {
            let is_place = self.name.contains(['/', '\\']);
            let path = if is_place { Some(self.place.clone()).filter(|path| path.is_file()) } else { find_program(&self.name) };
            if path.is_none() && !self.name.is_empty() {
                log::info!("the program {} isn't installed", self.name);
            }
            path
        };
        self.path.get_or_init(find).as_ref()
    }

    pub fn is_installed(&self) -> bool {
        self.path().is_some()
    }

    /// Let it work on a file, and take what it writes.
    pub async fn run<S: AsRef<OsStr>>(&self, arguments: impl IntoIterator<Item = S>) -> Result<Vec<u8>> {
        // It may speak of places on this computer, which is nothing for visitors.
        self.output(arguments, PATIENCE).await?.map_err(|problem| {
            log::info!("{} can't do anything with a file: {problem}", self.name);
            unusable("nobody can read it")
        })
    }

    /// What it writes, or why it doesn't.
    async fn output<S: AsRef<OsStr>>(&self, arguments: impl IntoIterator<Item = S>, patience: Duration) -> Result<Result<Vec<u8>, String>> {
        let path = self.path().ok_or_else(|| Error::Config(format!("the program {:?} isn't installed", self.name)))?;
        let mut command = Command::new(path);
        command.args(arguments).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = command.spawn().map_err(|e| Error::Config(format!("can't start the program {}: {e}", path.display())))?;
        let (output, words) = (child.stdout.take(), child.stderr.take());
        let work = async {
            let (output, words) = tokio::try_join!(all_of(output), last_of(words))?;
            Ok::<_, io::Error>((output, words, child.wait().await?))
        };
        Ok(match timeout(patience, work).await {
            Ok(Ok((output, _, status))) if status.success() && !output.is_empty() => Ok(output),
            Ok(Ok((_, words, status))) => Err(format!("{status}, {}", words.squish())),
            Ok(Err(e)) if e.kind() == ErrorKind::FileTooLarge => Err("it writes too much".into()),
            Ok(Err(e)) => return Err(e.into()),
            Err(_) => Err("it takes too long".into()),
        })
    }
}

/// One of those that belong to FFmpeg.
pub(super) struct FfProgram {
    program: Program,
    max_pixels: String,
}

impl FfProgram {
    pub fn new(config: &Config, name: &str) -> Self {
        let max_pixels = u64::from(config.storage.max_megapixels) * 1_000_000;
        FfProgram { program: Program::new(config, name), max_pixels: max_pixels.min(i32::MAX as u64).to_string() }
    }

    pub fn is_installed(&self) -> bool {
        self.program.is_installed()
    }

    /// Let it read a file, but nothing else: a stranger could have written a list of other files and
    /// addresses, or a picture that needs all of the memory.
    pub async fn run(&self, file: &Path, what_to_do: &[&str]) -> Result<Vec<u8>> {
        let mut url = OsString::from("file:");
        url.push(file);
        let limits = ["-threads", "1", "-max_pixels", &self.max_pixels, "-protocol_whitelist", "file", "-format_whitelist", FORMATS];
        let words = ["-v", "error"].into_iter().chain(limits).chain(["-i"]).map(OsString::from);
        self.program.run(words.chain([url]).chain(what_to_do.iter().map(OsString::from))).await
    }
}

/// What FFmpeg may take a file for.
const FORMATS: &str = "mov,matroska,webm,avi,ogg,mpeg,mpegts,mpegvideo,flv,asf,mp3,wav,flac,aac,aiff,amr";

async fn all_of(stream: Option<impl AsyncRead + Unpin>) -> io::Result<Vec<u8>> {
    let mut all = Vec::new();
    if let Some(stream) = stream {
        stream.take(LARGEST as u64 + 1).read_to_end(&mut all).await?;
    }
    if all.len() > LARGEST { Err(ErrorKind::FileTooLarge.into()) } else { Ok(all) }
}

/// The end of what somebody says, no matter how much it is.
async fn last_of(stream: Option<impl AsyncRead + Unpin>) -> io::Result<String> {
    let (mut last, mut buffer) = (Vec::new(), [0; 1024]);
    if let Some(mut stream) = stream {
        loop {
            match stream.read(&mut buffer).await? {
                0 => break,
                length => last.extend_from_slice(&buffer[..length]),
            }
            last.drain(..last.len().saturating_sub(buffer.len()));
        }
    }
    Ok(String::from_utf8_lossy(&last).into_owned())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::config::Environment;

    fn program(name: &str) -> Program {
        Program::new(&Config::defaults(Environment::Test), name)
    }

    #[tokio::test]
    async fn what_programs_say() {
        let shell = program("sh");
        assert!(shell.is_installed() && program("/bin/sh").is_installed());
        for name in ["", "no-such-program", "/no/such/program"] {
            assert!(!program(name).is_installed(), "{name}");
        }
        assert_eq!(shell.run(["-c", "echo one; echo two >&2"]).await.unwrap(), b"one\n");
        let problem = shell.run(["-c", "echo secret >&2; exit 1"]).await.unwrap_err();
        assert_eq!((problem.status(), problem.to_string().as_str()), (422, "the file can't be used: nobody can read it"));
        let problem = program("no").run(["-c"]).await.unwrap_err().to_string();
        assert_eq!(problem, "Configuration error: the program \"no\" isn't installed");

        let problem =
            async |script: &str, patience: u64| shell.output(["-c", script], Duration::from_millis(patience)).await.unwrap().unwrap_err();
        assert_eq!(problem("echo one; echo it is   broken >&2; exit 3", 20_000).await, "exit status: 3, it is broken");
        assert_eq!(problem("true", 20_000).await, "exit status: 0, ");
        // It's stopped right away, not when it's done.
        assert_eq!(problem("exec sleep 600", 50).await, "it takes too long");
        assert_eq!(problem("exec cat /dev/zero", 600_000).await, "it writes too much");
        // Whatever it complains about, somebody listens, but only the end matters.
        let long = problem("i=0; while [ $i -lt 20000 ]; do echo line $i; i=$((i + 1)); done >&2; exit 1", 20_000).await;
        assert!(long.len() < 1100 && long.ends_with(" line 19998 line 19999"), "{long}");
    }
}
