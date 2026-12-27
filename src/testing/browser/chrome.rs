//! The browser that all tests of a process share: finding it, starting it, and telling it what to do
//! (the DevTools protocol of Chrome).

use super::socket::{self, Reader, Writer};
use crate::support::{lock, secure_random_hex};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::timeout;

/// The first start on a computer can take a while.
const PATIENCE_AT_START: Duration = Duration::from_secs(60);
/// It answers right away, unless a script of the page never comes to an end.
const PATIENCE: Duration = Duration::from_secs(30);

const NAMES: [&str; 8] = [
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "chrome",
    "microsoft-edge",
    "microsoft-edge-stable",
    "brave-browser",
];

/// Where they are if they aren't on the `PATH`: below one of these directories.
const PLACES: [(&str, &str); 9] = [
    ("/", "Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
    ("/", "Applications/Chromium.app/Contents/MacOS/Chromium"),
    ("/", "Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
    ("/", "Applications/Brave Browser.app/Contents/MacOS/Brave Browser"),
    ("HOME", "Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
    ("ProgramFiles", r"Google\Chrome\Application\chrome.exe"),
    ("ProgramFiles(x86)", r"Google\Chrome\Application\chrome.exe"),
    ("LocalAppData", r"Google\Chrome\Application\chrome.exe"),
    ("ProgramFiles(x86)", r"Microsoft\Edge\Application\msedge.exe"),
];

/// It should only do what the tests say, and nothing in the background.
const FLAGS: [&str; 24] = [
    "--remote-debugging-port=0",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-background-networking",
    "--disable-background-timer-throttling",
    "--disable-backgrounding-occluded-windows",
    "--disable-breakpad",
    "--disable-client-side-phishing-detection",
    "--disable-component-extensions-with-background-pages",
    "--disable-component-update",
    "--disable-default-apps",
    "--disable-dev-shm-usage",
    "--disable-extensions",
    "--disable-features=Translate,OptimizationHints,MediaRouter,DialMediaRouteProvider",
    "--disable-hang-monitor",
    "--disable-popup-blocking",
    "--disable-prompt-on-repost",
    "--disable-renderer-backgrounding",
    "--disable-sync",
    "--force-color-profile=srgb",
    "--lang=en-US",
    "--metrics-recording-only",
    "--password-store=basic",
    "--use-mock-keychain",
];

const HEADLESS: [&str; 3] = ["--headless=new", "--hide-scrollbars", "--mute-audio"];

/// What there are no flags for. It would download a dictionary for the first text that is typed, even
/// if it isn't to check it, and warn about passwords that are as simple as those of tests.
const PREFERENCES: &str = r#"{
    "browser": { "enable_spellchecking": false },
    "spellcheck": { "dictionaries": [], "blocked_dictionaries": ["en-US"] },
    "credentials_enable_service": false,
    "profile": { "password_manager_enabled": false, "password_manager_leak_detection": false }
}"#;

/// What it says, or why it doesn't do it.
pub(super) type Answer = Result<Value, String>;
type OnAnswer = Box<dyn FnOnce(Answer) + Send>;
type OnEvent = Arc<dyn Fn(&str, &Value) + Send + Sync>;

pub(super) struct Chrome {
    process: Process,
    writer: Mutex<Writer<TcpStream>>,
    last_question: AtomicU64,
    listeners: Arc<Listeners>,
}

impl Chrome {
    /// It's started for the first test that wants to have one.
    pub fn shared() -> Result<Arc<Chrome>, String> {
        static SHARED: Mutex<Weak<Chrome>> = Mutex::new(Weak::new());
        let mut shared = lock(&SHARED);
        if let Some(chrome) = shared.upgrade().filter(|chrome| chrome.listeners.are_connected()) {
            return Ok(chrome);
        }
        let chrome = Arc::new(Chrome::start()?);
        *shared = Arc::downgrade(&chrome);
        if cfg!(unix) {
            // The next test can have it, too: it ends together with this process.
            std::mem::forget(chrome.clone());
        }
        Ok(chrome)
    }

    fn start() -> Result<Chrome, String> {
        let browser = find().ok_or(
            "there is no browser to test with. Install Chrome or Chromium, or say where one is with the environment variable CHROME_PATH",
        )?;
        let (process, url) = Process::start(&browser, &[]).or_else(|problem| {
            // Some containers, and all systems for their administrator, don't let it have a sandbox.
            // It will only see the pages of the app.
            if problem.contains("sandbox") { Process::start(&browser, &["--no-sandbox"]) } else { Err(problem) }
        })?;
        let (writer, reader) = socket::connect(&url).map_err(|e| format!("the browser doesn't want to be told anything: {e}"))?;
        let listeners = Arc::new(Listeners::default());
        let listening = listeners.clone();
        thread::spawn(move || listening.listen(reader));
        Ok(Chrome { process, writer: Mutex::new(writer), last_question: AtomicU64::new(0), listeners })
    }

    /// Tell it something, and have this called with the answer. The session stands for a tab; without
    /// one, it's for the browser itself.
    pub fn send(&self, session: &str, method: &str, params: Value, on_answer: Option<OnAnswer>) {
        let id = self.last_question.fetch_add(1, Ordering::Relaxed) + 1;
        let mut question = json!({ "id": id, "method": method, "params": params });
        if !session.is_empty() {
            question["sessionId"] = session.into();
        }
        if let Some(on_answer) = on_answer {
            self.listeners.expect(id, on_answer);
        }
        if lock(&self.writer).write(&question.to_string()).is_err() {
            self.listeners.answer(id, Err(self.process.last_words()));
        }
    }

    pub async fn call(&self, session: &str, method: &str, params: Value) -> Answer {
        let (sender, answer) = oneshot::channel();
        self.send(session, method, params, Some(Box::new(move |answer| drop(sender.send(answer)))));
        match timeout(PATIENCE, answer).await {
            Ok(answer) => answer.unwrap_or_else(|_| Err(self.process.last_words())),
            Err(_) => Err(format!("the browser doesn't answer ({method})")),
        }
    }

    /// The same where nothing can be awaited.
    pub fn call_blocking(&self, session: &str, method: &str, params: Value, patience: Duration) -> Answer {
        let (sender, answer) = mpsc::channel();
        self.send(session, method, params, Some(Box::new(move |answer| drop(sender.send(answer)))));
        answer.recv_timeout(patience).unwrap_or_else(|_| Err(format!("the browser doesn't answer ({method})")))
    }

    /// Have this called with what happens in a tab: before the answers that come later.
    pub fn listen(&self, session: &str, on_event: impl Fn(&str, &Value) + Send + Sync + 'static) {
        lock(&self.listeners.to_events).insert(session.to_string(), Arc::new(on_event));
    }

    pub fn forget(&self, session: &str) {
        lock(&self.listeners.to_events).remove(session);
    }
}

/// Those who wait for an answer, or for what happens in a tab.
struct Listeners {
    /// None as soon as there won't be any more.
    to_answers: Mutex<Option<HashMap<u64, OnAnswer>>>,
    to_events: Mutex<HashMap<String, OnEvent>>,
}

impl Default for Listeners {
    fn default() -> Self {
        Listeners { to_answers: Mutex::new(Some(HashMap::new())), to_events: Mutex::default() }
    }
}

impl Listeners {
    fn are_connected(&self) -> bool {
        lock(&self.to_answers).is_some()
    }

    fn expect(&self, id: u64, on_answer: OnAnswer) {
        if let Some(waiting) = &mut *lock(&self.to_answers) {
            waiting.insert(id, on_answer);
        }
    }

    fn answer(&self, id: u64, answer: Answer) {
        let on_answer = lock(&self.to_answers).as_mut().and_then(|waiting| waiting.remove(&id));
        if let Some(on_answer) = on_answer {
            on_answer(answer);
        }
    }

    fn listen(&self, mut reader: Reader<impl Read>) {
        while let Ok(Some(message)) = reader.read() {
            let mut message: Value = serde_json::from_slice(&message).unwrap_or_default();
            if let Some(id) = message["id"].as_u64() {
                let problem = message["error"]["message"].as_str().map(String::from);
                self.answer(id, problem.map_or_else(|| Ok(message["result"].take()), Err));
            } else if let (Some(session), Some(method)) = (message["sessionId"].as_str(), message["method"].as_str()) {
                let on_event = lock(&self.to_events).get(session).cloned();
                if let Some(on_event) = on_event {
                    on_event(method, &message["params"]);
                }
            }
        }
        // Whoever is still waiting hears about it, because what would have been called is gone.
        lock(&self.to_answers).take();
    }
}

/// The process of the browser, which must not outlive this one.
struct Process {
    child: Child,
    profile: PathBuf,
    words: Arc<Mutex<VecDeque<String>>>,
}

impl Process {
    /// Start it, and tell how to connect to it.
    fn start(browser: &Path, flags: &[&str]) -> Result<(Process, String), String> {
        let profile = env::temp_dir().join(format!("noolara-browser-{}", secure_random_hex(8)));
        let prepare = |place: PathBuf| fs::create_dir_all(&place).and_then(|()| fs::write(place.join("Preferences"), PREFERENCES));
        prepare(profile.join("Default")).map_err(|e| format!("{} can't be written: {e}", profile.display()))?;
        let is_visible = env::var("SHOW_BROWSER").is_ok_and(|value| !matches!(value.as_str(), "" | "0" | "false"));
        let mut command = command(browser, &profile);
        command.args(FLAGS).args(HEADLESS.iter().filter(|_| !is_visible)).args(flags);
        command.arg(format!("--user-data-dir={}", profile.display())).arg("about:blank");
        // Tests should see the same everywhere. Linux doesn't care about the flag for the language.
        command.env("LANGUAGE", "en_US");
        command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|e| format!("can't start {}: {e}", browser.display()))?;
        let (words, (sender, address)) = (Arc::<Mutex<VecDeque<String>>>::default(), mpsc::channel());
        if let Some(stderr) = child.stderr.take() {
            let words = words.clone();
            thread::spawn(move || overhear(stderr, &words, &sender));
        }
        let process = Process { child, profile, words };
        match address.recv_timeout(PATIENCE_AT_START) {
            Ok(url) => Ok((process, url)),
            Err(_) => Err(format!("{} doesn't start: {}", browser.display(), process.last_words())),
        }
    }

    fn last_words(&self) -> String {
        let words = lock(&self.words);
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        if words.is_empty() { "the browser has ended".into() } else { format!("the browser has ended\n{}", words.join("\n")) }
    }
}

/// What it says for people: the address where it listens, and why it ends.
fn overhear(stderr: ChildStderr, words: &Mutex<VecDeque<String>>, address: &mpsc::Sender<String>) {
    for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
        let line = String::from_utf8_lossy(&line).trim_end().to_string();
        if let Some(url) = line.strip_prefix("DevTools listening on ") {
            let _ = address.send(url.to_string());
        }
        let mut words = lock(words);
        words.push_back(line);
        if words.len() > 20 {
            words.pop_front();
        }
    }
}

/// A shell takes care of the browser: it ends it, and throws its files away, as soon as this process
/// has let go of the shell's input, no matter how it came to its own end. Parts of the browser may
/// still write something then.
#[cfg(unix)]
fn command(browser: &Path, profile: &Path) -> Command {
    use std::os::unix::process::CommandExt;
    const SCRIPT: &str = r#"
        "$@" & browser=$!
        exec 2>/dev/null
        read -r _
        kill "$browser"
        wait "$browser"
        for _ in 1 2 3 4 5 6 7 8 9; do rm -rf "$0" && break; sleep 0.2; done
    "#;
    let mut command = Command::new("sh");
    // In a group of its own, so that Ctrl-C doesn't end the shell too early.
    command.args(["-c", SCRIPT]).arg(profile).arg(browser).process_group(0);
    command
}

#[cfg(not(unix))]
fn command(browser: &Path, _profile: &Path) -> Command {
    Command::new(browser)
}

impl Drop for Process {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        if !cfg!(unix) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.profile);
    }
}

fn find() -> Option<PathBuf> {
    let from_env = |name| env::var_os(name).filter(|path| !path.is_empty()).map(PathBuf::from);
    from_env("CHROME_PATH").or_else(|| from_env("CHROME_BIN")).or_else(|| {
        let path = env::var_os("PATH").unwrap_or_default();
        let on_path = NAMES.iter().flat_map(|name| env::split_paths(&path).map(move |directory| directory.join(name)));
        let elsewhere = PLACES.iter().filter_map(|(base, program)| {
            let base = if *base == "/" { Some(PathBuf::from("/")) } else { from_env(base) };
            Some(base?.join(program))
        });
        on_path.chain(elsewhere).find(|program| program.is_file())
    })
}
