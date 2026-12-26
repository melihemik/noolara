//! The server with real connections: what the network adds to a request and a response.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::StreamExt;
use md5::{Digest, Md5};
use noolara::controller::Event;
use noolara::prelude::*;
use noolara::storage::FileInfo;
use noolara::testing::TestClient;
use serde_json::json;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// A server on a free port, and the directory of its app.
struct Server {
    port: u16,
    app: App,
    task: tokio::task::JoinHandle<noolara::Result<()>>,
    dir: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(known, _)| known.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    fn text(&self) -> String {
        String::from_utf8(self.body.clone()).unwrap()
    }
}

impl Server {
    async fn start(files: &[(&str, &[u8])], configure: impl FnOnce(&mut Config), routes: impl FnOnce(&mut Router)) -> Server {
        let dir = tempfile::tempdir().unwrap();
        for (file, content) in files {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let mut config = Config::defaults(Environment::Test);
        config.root = dir.path().to_path_buf();
        config.database.url = String::new();
        config.server.workers = 1;
        configure(&mut config);
        let app = Application::with_config(config).channel::<EchoChannel>().routes(routes).build().await.unwrap();
        let (port, served) = (free_port(), app.clone());
        let task = tokio::spawn(async move { noolara::server::serve_on(served, "127.0.0.1", port).await });
        wait_for(port).await;
        Server { port, app, task, dir }
    }

    /// Send these bytes and read everything until the server closes the connection.
    async fn exchange(&self, request: &[u8]) -> Vec<u8> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        stream.write_all(request).await.unwrap();
        let mut answer = Vec::new();
        let read = stream.read_to_end(&mut answer);
        // The connection may be reset if the server doesn't want to read the rest.
        let _ = tokio::time::timeout(Duration::from_secs(10), read).await.expect("the server doesn't close the connection");
        answer
    }

    async fn send(&self, line: &str, headers: &[&str], body: &[u8]) -> Answer {
        let mut request = format!("{line} HTTP/1.1\r\nconnection: close\r\n").into_bytes();
        if !headers.iter().any(|header| header.starts_with("host:")) {
            request.extend(b"host: localhost\r\n");
        }
        for header in headers {
            request.extend(header.as_bytes());
            request.extend(b"\r\n");
        }
        if !body.is_empty() && !headers.iter().any(|header| header.starts_with("content-length:")) {
            request.extend(format!("content-length: {}\r\n", body.len()).as_bytes());
        }
        request.extend(b"\r\n");
        request.extend(body);
        parse(&self.exchange(&request).await)
    }

    async fn get(&self, path: &str) -> Answer {
        self.send(&format!("GET {path}"), &[], b"").await
    }
}

/// Another program may take the port in between, though hardly ever.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

async fn wait_for(port: u16) {
    for _ in 0..500 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("nobody listens at {port}");
}

/// The end of a WebSocket that a browser has.
struct Socket {
    stream: TcpStream,
    unread: Vec<u8>,
}

impl Socket {
    /// Fails with the status if it isn't the one for WebSockets.
    async fn open(port: u16, host: &str, origin: &str) -> Result<Socket, u16> {
        let request = format!(
            "GET /cable HTTP/1.1\r\nhost: {host}\r\nconnection: upgrade\r\nupgrade: websocket\r\norigin: {origin}\r\n\
             sec-websocket-version: 13\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             sec-websocket-protocol: actioncable-v1-json, actioncable-unsupported\r\n\r\n"
        );
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }
        let answer = parse(&head);
        if answer.status != 101 {
            return Err(answer.status);
        }
        assert_eq!(answer.header("sec-websocket-protocol"), Some("actioncable-v1-json"));
        assert_eq!(answer.header("sec-websocket-accept"), Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
        Ok(Socket { stream, unread: Vec::new() })
    }

    async fn frame(&mut self, kind: u8, content: &[u8]) {
        let mut frame = vec![0x80 | kind];
        match content.len() {
            size @ ..126 => frame.push(0x80 | size as u8),
            size => {
                frame.push(0x80 | 126);
                frame.extend((size as u16).to_be_bytes());
            }
        }
        // Clients have to encrypt their messages, and this key doesn't change them.
        frame.extend([0; 4]);
        frame.extend(content);
        self.stream.write_all(&frame).await.unwrap();
    }

    async fn send(&mut self, message: serde_json::Value) {
        self.frame(1, message.to_string().as_bytes()).await;
    }

    async fn subscribe(&mut self, identifier: &str) {
        self.send(json!({ "command": "subscribe", "identifier": identifier })).await;
        assert_eq!(self.next().await, Some(json!({ "type": "confirm_subscription", "identifier": identifier })));
    }

    /// The next frame, if it's there already.
    fn take(&mut self) -> Option<(u8, Vec<u8>)> {
        let (first, second) = (*self.unread.first()?, *self.unread.get(1)?);
        let (start, size) = match second {
            126 => (4, u16::from_be_bytes(self.unread.get(2..4)?.try_into().unwrap()) as usize),
            127 => (10, u64::from_be_bytes(self.unread.get(2..10)?.try_into().unwrap()) as usize),
            size => (2, size as usize),
        };
        let content = self.unread.get(start..start + size)?.to_vec();
        self.unread.drain(..start + size);
        Some((first & 0xf, content))
    }

    /// The next message, or nothing when the server has closed the connection.
    async fn next(&mut self) -> Option<serde_json::Value> {
        loop {
            match self.take() {
                Some((1, text)) => return Some(serde_json::from_slice(&text).unwrap()),
                Some((8, _)) => return None,
                Some((9, content)) => self.frame(10, &content).await,
                Some(_) => {}
                None => {
                    let read = tokio::time::timeout(Duration::from_secs(10), self.stream.read_buf(&mut self.unread)).await;
                    if read.expect("nothing comes from the server").unwrap_or(0) == 0 {
                        return None;
                    }
                }
            }
        }
    }
}

/// Says what it hears, and writes down who has left.
#[derive(Default)]
struct EchoChannel;

impl Channel for EchoChannel {
    async fn subscribed(&mut self, _sub: &Subscription) -> noolara::Result<()> {
        Ok(())
    }

    async fn perform(&mut self, sub: &Subscription, action: &str, data: Params) -> noolara::Result<()> {
        sub.transmit(&json!({ action: data.to_value() }))
    }

    async fn unsubscribed(&mut self, sub: &Subscription) {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let name = sub.param("name").unwrap_or_default();
        std::fs::write(sub.app().config().root.join("left"), name).unwrap();
    }
}

fn parse(answer: &[u8]) -> Answer {
    let end =
        answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or_else(|| panic!("no answer: {:?}", String::from_utf8_lossy(answer)));
    let head = String::from_utf8_lossy(&answer[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    let headers: Vec<(String, String)> = lines.filter_map(|l| l.split_once(": ")).map(|(k, v)| (k.to_lowercase(), v.to_string())).collect();
    let is_chunked = headers.iter().any(|(k, v)| k == "transfer-encoding" && v == "chunked");
    let mut rest = &answer[end + 4..];
    if !is_chunked {
        return Answer { status, headers, body: rest.to_vec() };
    }
    let mut body = Vec::new();
    loop {
        let line = rest.windows(2).position(|w| w == b"\r\n").expect("an unfinished chunk");
        let size = usize::from_str_radix(std::str::from_utf8(&rest[..line]).unwrap(), 16).unwrap();
        if size == 0 {
            return Answer { status, headers, body };
        }
        body.extend(&rest[line + 2..line + 2 + size]);
        rest = &rest[line + 4 + size..];
    }
}

async fn describe(c: Context) -> noolara::Result<Response> {
    let request = c.request();
    c.json(&json!({
        "url": request.url(),
        "ip": request.remote_ip,
        "path": c.path(),
        "user_agent": request.header("user-agent"),
        "body": String::from_utf8_lossy(&request.body),
    }))
}

#[tokio::test]
async fn text_that_is_not_ascii() {
    let server = Server::start(
        &[("public/şubat.txt", "ılık".as_bytes())],
        |_| {},
        |r| {
            r.get("/şehir/:name", describe);
            r.post("/yaz", describe);
            r.get("/dosya", |_c: Context| async {
                let response = Response::text("x").with_cookie(noolara::http::cookies::SetCookie::new("şehir", "Iğdır"));
                Ok(response.download_as("Şubat.txt").with_header("x-şehir", "yok").with_header("x-city", "Iğdır"))
            });
        },
    )
    .await;
    // Clients encode paths, but may send anything else in headers.
    let answer = server.send("GET /%C5%9Fehir/I%C4%9Fd%C4%B1r?a=%C3%A7", &["user-agent: Tarayıcı/1.0"], b"").await;
    let seen: serde_json::Value = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!((answer.status, seen["user_agent"].as_str()), (200, Some("Tarayıcı/1.0")));
    assert_eq!(seen["url"], "http://localhost/%C5%9Fehir/I%C4%9Fd%C4%B1r?a=%C3%A7");
    let latin1 = server.exchange(b"GET /%C5%9Fehir/a HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\nuser-agent: \xfe\r\n\r\n").await;
    assert_eq!(parse(&latin1).status, 200);
    assert_eq!(server.get("/%C5%9Fubat.txt").await.text(), "ılık");
    let answer = server.send("POST /yaz", &["content-type: text/plain"], "Iğdır".as_bytes()).await;
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&answer.body).unwrap()["body"], "Iğdır");

    let answer = server.get("/dosya").await;
    assert_eq!((answer.status, answer.header("x-city"), answer.header("x-şehir")), (200, Some("Iğdır"), None));
    assert_eq!(answer.header("content-disposition"), Some("attachment; filename=\"Subat.txt\"; filename*=UTF-8''%C5%9Eubat.txt"));
}

#[tokio::test]
async fn bodies() {
    let configure = |config: &mut Config| config.security.max_payload_bytes = 1000;
    let server = Server::start(&[], configure, |r| {
        r.post("/upload", |c: Context| async move { Ok(Response::text(c.request().body.len().to_string())) });
    })
    .await;
    assert_eq!(server.send("POST /upload", &[], &[b'x'; 1000]).await.text(), "1000");
    assert_eq!(server.send("POST /upload", &[], &[b'x'; 1001]).await.status, 413);
    // Refused before it is sent.
    let answer = server.send("POST /upload", &["content-length: 5000000", "accept: application/json"], b"start").await;
    assert_eq!(answer.status, 413);
    assert!(answer.text().contains("The request is larger than 1000 Bytes"), "{}", answer.text());
    let chunked = |size: usize| {
        [b"3e8\r\n".as_slice(), &[b'x'; 1000], b"\r\n", format!("{size:x}\r\n").as_bytes(), &vec![b'x'; size], b"\r\n0\r\n\r\n"].concat()
    };
    let head = b"POST /upload HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\ntransfer-encoding: chunked\r\n\r\n";
    assert_eq!(parse(&server.exchange(&[head.as_slice(), &chunked(500)].concat()).await).status, 413);
}

#[tokio::test]
async fn mails_may_be_larger() {
    let configure = |config: &mut Config| {
        config.database.url = "sqlite::memory:".into();
        config.security.max_payload_bytes = 1000;
        config.mailbox.ingress = Some(noolara::mailbox::Ingress::Relay);
        config.mailbox.secret = "top secret".into();
        config.mailbox.max_megabytes = 1;
    };
    let server = Server::start(&[], configure, |_| ()).await;
    server.app.migrate().await.unwrap();
    let send = async |password: &str, size: usize| {
        let authorization = format!("authorization: Basic {}", BASE64.encode(format!("mail:{password}")));
        let body = format!("Subject: Large\r\n\r\n{}", "x".repeat(size));
        server.send("POST /noolara/mailbox/relay", &["content-type: message/rfc822", &authorization], body.as_bytes()).await
    };
    let answer = send("top secret", 900_000).await;
    assert_eq!((answer.status, answer.text().as_str()), (200, ""));
    assert_eq!(send("top secret", 1_100_000).await.status, 413);
    // Whoever doesn't know the password can't make the server read all of it.
    assert_eq!((send("wrong", 900_000).await.status, send("wrong", 100).await.status), (413, 401));
    let mails = noolara::mailbox::InboundEmail::query().all(server.app.db().unwrap()).await.unwrap();
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0].source(server.app.db().unwrap()).await.unwrap().len(), 900_018);
}

#[tokio::test]
async fn proxies() {
    let configure = |config: &mut Config| config.server.trusted_proxies = vec!["127.0.0.0/8".into(), "10.0.0.0/8".into()];
    let server = Server::start(&[], configure, |r| {
        r.get("/", describe);
    })
    .await;
    let seen = async |headers: &[&str]| -> (String, String) {
        let answer: serde_json::Value = serde_json::from_slice(&server.send("GET /", headers, b"").await.body).unwrap();
        (answer["url"].as_str().unwrap().into(), answer["ip"].as_str().unwrap().into())
    };
    assert_eq!(seen(&[]).await, ("http://localhost/".into(), "127.0.0.1".into()));
    let all = ["x-forwarded-for: 6.6.6.6, 1.2.3.4, 10.0.0.7", "x-forwarded-proto: https, http", "x-forwarded-host: evil.com, example.com"];
    assert_eq!(seen(&all).await, ("https://example.com/".into(), "1.2.3.4".into()));

    // Everybody else could send that.
    let direct = Server::start(
        &[],
        |config| config.server.trusted_proxies = vec![],
        |r| {
            r.get("/", describe);
        },
    )
    .await;
    let answer: serde_json::Value = serde_json::from_slice(&direct.send("GET /", &all, b"").await.body).unwrap();
    assert_eq!((answer["url"].as_str(), answer["ip"].as_str()), (Some("http://localhost/"), Some("127.0.0.1")));
}

#[tokio::test]
async fn compression_and_head() {
    let page = "Merhaba dünya! ".repeat(500);
    let big = vec![7u8; 300_000];
    let files = [("public/big.bin", big.as_slice()), ("public/page.html", page.as_bytes())];
    let server = Server::start(
        &files,
        |config| config.server.compress = true,
        |r| {
            let page = page.clone();
            r.get("/", move |_c: Context| {
                let page = page.clone();
                async move { Ok(Response::text(page)) }
            });
            r.delete("/", |_c: Context| async { Ok(Response::no_content()) });
        },
    )
    .await;
    let zipped = server.send("GET /", &["accept-encoding: gzip"], b"").await;
    assert_eq!((zipped.status, zipped.header("content-encoding")), (200, Some("gzip")));
    assert!(zipped.body.len() < 1000 && zipped.header("etag").unwrap().starts_with("W/"));
    let etag = format!("if-none-match: {}", zipped.header("etag").unwrap());
    let again = server.send("GET /", &["accept-encoding: gzip", &etag], b"").await;
    assert_eq!((again.status, again.body.len()), (304, 0));
    assert_eq!(server.get("/").await.text(), page);

    for (path, size) in [("/", page.len()), ("/big.bin", big.len()), ("/page", page.len())] {
        let head = server.send(&format!("HEAD {path}"), &[], b"").await;
        assert_eq!((head.status, head.body.len(), head.header("content-length")), (200, 0, Some(size.to_string().as_str())), "{path}");
    }
    let file = server.get("/big.bin").await;
    assert_eq!((file.body == big, file.header("content-length")), (true, Some("300000")));
    let part = server.send("GET /big.bin", &["range: bytes=299990-"], b"").await;
    assert_eq!((part.status, part.body.len(), part.header("content-range")), (206, 10, Some("bytes 299990-299999/300000")));
    let nothing = server.send("DELETE /", &[], b"").await;
    assert_eq!((nothing.status, nothing.body.len(), nothing.header("content-type")), (204, 0, None));
}

#[tokio::test]
async fn streams_arrive_piece_by_piece() {
    let server = Server::start(
        &[],
        |config| config.server.compress = true,
        |r| {
            r.get("/slow", |_c: Context| async {
                let numbers = futures_util::stream::iter(1..=2).then(|n| async move {
                    if n > 1 {
                        tokio::time::sleep(Duration::from_millis(400)).await;
                    }
                    Ok(format!("{n}\n").into())
                });
                Ok(Response::stream("text/plain", numbers))
            });
            r.get("/broken", |_c: Context| async {
                let parts = futures_util::stream::iter(["start", "end"]).then(|part| async move {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    if part == "end" { Err(Error::msg("the source is gone")) } else { Ok(part.into()) }
                });
                Ok(Response::stream("text/plain", parts))
            });
        },
    )
    .await;
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).await.unwrap();
    stream.write_all(b"GET /slow HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n").await.unwrap();
    let started = std::time::Instant::now();
    let mut seen = String::new();
    while !seen.contains("1\n") {
        let mut buffer = [0; 1000];
        let size = stream.read(&mut buffer).await.unwrap();
        assert!(size > 0, "{seen}");
        seen.push_str(std::str::from_utf8(&buffer[..size]).unwrap());
    }
    assert!(started.elapsed() < Duration::from_millis(300) && !seen.contains("2\n"), "{seen}");
    stream.read_to_string(&mut seen).await.unwrap();
    assert!(seen.contains("2\n"));

    let request = server.exchange(b"GET /broken HTTP/1.1\r\nhost: localhost\r\nx-request-id: 1234\r\n\r\n");
    let (broken, errors) = TestClient::new(server.app.clone()).capture_errors(request).await;
    let broken = String::from_utf8(broken).unwrap();
    assert!(broken.contains("start") && !broken.ends_with("0\r\n\r\n"), "clients can see that something is missing: {broken}");
    assert_eq!((errors.len(), &errors[0]["message"], &errors[0]["source"]), (1, &json!("the source is gone"), &json!("controller")));
    assert_eq!(errors[0]["context"], json!({ "request_id": "1234" }));
}

/// Files that browsers send to a service go there while they arrive.
#[tokio::test]
async fn large_files() {
    let database = |config: &mut Config| {
        config.database.url = "sqlite::memory:".into();
        config.security.max_payload_bytes = 1000;
    };
    let server = Server::start(&[], database, |_| {}).await;
    let (app, storage) = (&server.app, server.app.storage());
    app.migrate().await.unwrap();
    let content: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    let checksum = BASE64.encode(Md5::digest(&content));
    let file = FileInfo { filename: "video.mp4".into(), byte_size: 3_000_000, checksum, ..Default::default() };
    let announce = async || storage.create_direct_upload(app.db().unwrap(), &file, None).await.unwrap();
    // What is there of files, whole ones and parts.
    let sizes = || {
        let files = walk(server.dir.path().join("tmp/storage"));
        files.iter().map(|path| path.metadata().map_or(0, |file| file.len())).collect::<Vec<_>>()
    };

    let upload = announce().await;
    let path = &upload.destination.url;
    assert_eq!(server.send(&format!("PUT {path}"), &["content-length: 5"], b"hello").await.status, 422);
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).await.unwrap();
    let head = format!("PUT {path} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\ncontent-length: 3000000\r\n\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&content[..2_000_000]).await.unwrap();
    until(|| sizes().iter().any(|size| *size > 1_000_000)).await;
    stream.write_all(&content[2_000_000..]).await.unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.unwrap();
    assert_eq!(parse(&answer).status, 204);
    assert_eq!(sizes(), [3_000_000]);
    let blob = storage.find_signed(app.db().unwrap(), &upload.signed_id).await.unwrap().unwrap();
    let sent = server.get(&storage.url(&blob).unwrap()).await;
    assert!(sent.status == 200 && sent.header("content-length") == Some("3000000") && sent.body == content);
    let part = server.send(&format!("GET {}", storage.url(&blob).unwrap()), &["range: bytes=1000000-1999999"], b"").await;
    assert!(part.status == 206 && part.body == content[1_000_000..2_000_000]);

    // The browser goes away.
    let path = announce().await.destination.url;
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).await.unwrap();
    let head = format!("PUT {path} HTTP/1.1\r\nhost: localhost\r\ncontent-length: 3000000\r\n\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&content[..2_000_000]).await.unwrap();
    until(|| sizes().len() == 2).await;
    drop(stream);
    until(|| sizes().len() == 1).await;
}

fn walk(dir: std::path::PathBuf) -> Vec<std::path::PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path());
    entries.flat_map(|path| if path.is_dir() { walk(path) } else { vec![path] }).collect()
}

async fn until(is_so: impl Fn() -> bool) {
    for _ in 0..1000 {
        if is_so() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("it didn't happen");
}

#[tokio::test]
async fn websocket_connections() {
    let configure = |config: &mut Config| {
        config.security.allowed_hosts = vec!["example.com".into()];
        config.security.trusted_origins = vec!["https://app.example.com".into()];
    };
    let page = |_c: Context| async { Ok(Response::text("A page")) };
    let server = Server::start(&[], configure, |r| {
        r.get("/cable", page);
    })
    .await;
    for (host, origin, expected) in [
        ("example.com", "https://example.com", None),
        ("example.com", "https://app.example.com", None),
        ("example.com", "https://evil.com", Some(403)),
        ("evil.com", "https://evil.com", Some(403)),
    ] {
        assert_eq!(Socket::open(server.port, host, origin).await.err(), expected, "{host} for {origin}");
    }
    let page = server.send("GET /cable", &["host: example.com"], b"").await;
    assert_eq!((page.status, page.text().as_str()), (200, "A page"));

    let mut socket = Socket::open(server.port, "example.com", "https://example.com").await.unwrap();
    assert_eq!(socket.next().await, Some(json!({ "type": "welcome" })));
    let identifier = json!({ "channel": "EchoChannel", "name": "Çiğdem" }).to_string();
    socket.subscribe(&identifier).await;
    let long = "ş".repeat(30_000);
    for text in ["Merhaba", &long] {
        let data = json!({ "action": "say", "text": text }).to_string();
        socket.send(json!({ "command": "message", "identifier": identifier, "data": data })).await;
        assert_eq!(socket.next().await, Some(json!({ "identifier": identifier, "message": { "say": { "text": text } } })));
    }
    // Nonsense doesn't end the conversation.
    for frame in [&b"nonsense"[..], b"{}", b"[]"] {
        socket.frame(1, frame).await;
    }
    socket.frame(9, b"are you there?").await;
    // The page can tell that the connection works.
    let ping = socket.next().await.unwrap();
    assert_eq!(ping["type"], "ping");
    assert!((Utc::now().timestamp() - ping["message"].as_i64().unwrap()).abs() < 5);
    socket.frame(8, &1000u16.to_be_bytes()).await;
    assert_eq!(socket.next().await, None);
}

/// Set for the process that runs [`a_server_that_is_asked_to_stop`]: the port and the directory.
const PROCESS: &str = "NOOLARA_TEST_PROCESS";

/// Part of [`stopping`], which starts it in a process of its own. Otherwise it does nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_is_asked_to_stop() {
    let Ok(settings) = std::env::var(PROCESS) else { return };
    let (port, dir) = settings.split_once(' ').unwrap();
    let mut config = Config::defaults(Environment::Test);
    (config.root, config.database.url) = (dir.into(), String::new());
    let app = Application::with_config(config).channel::<EchoChannel>().routes(|r| {
        r.get("/slow", |_c: Context| async {
            tokio::time::sleep(Duration::from_millis(700)).await;
            Ok(Response::text("done"))
        });
        r.get("/never", |_c: Context| async { std::future::pending().await });
        r.get("/events", |_c: Context| async {
            let ticks = futures_util::stream::unfold(1, |n| async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                Some((Event::new(n.to_string()), n + 1))
            });
            Ok(Response::events(ticks))
        });
    });
    noolara::server::serve_on(app.build().await.unwrap(), "127.0.0.1", port.parse().unwrap()).await.unwrap();
}

#[cfg(unix)]
struct Process {
    child: std::process::Child,
    port: u16,
    dir: tempfile::TempDir,
}

#[cfg(unix)]
impl Process {
    async fn start() -> Process {
        let (port, dir) = (free_port(), tempfile::tempdir().unwrap());
        let mut program = std::process::Command::new(std::env::current_exe().unwrap());
        program.args(["--exact", "a_server_that_is_asked_to_stop", "--nocapture"]).env(PROCESS, format!("{port} {}", dir.path().display()));
        let child = program.stdout(std::process::Stdio::null()).spawn().unwrap();
        wait_for(port).await;
        Process { child, port, dir }
    }

    /// Send a signal: `TERM` or `INT`.
    fn ask(&self, signal: &str) {
        let done = std::process::Command::new("kill").args([format!("-{signal}"), self.child.id().to_string()]).status();
        assert!(done.unwrap().success());
    }

    async fn request(&self, path: &str) -> TcpStream {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        stream.write_all(format!("GET {path} HTTP/1.1\r\nhost: localhost\r\n\r\n").as_bytes()).await.unwrap();
        stream
    }

    async fn end(&mut self) -> std::process::ExitStatus {
        for _ in 0..500 {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the process is still there");
    }
}

#[cfg(unix)]
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn stopping() {
    let (mut patient, mut hasty, mut stuck) = tokio::join!(Process::start(), Process::start(), Process::start());

    let mut socket = Socket::open(patient.port, "localhost", "http://localhost").await.unwrap();
    assert_eq!(socket.next().await, Some(json!({ "type": "welcome" })));
    socket.subscribe(r#"{"channel":"EchoChannel","name":"Ada"}"#).await;
    let (mut slow, mut events) = (patient.request("/slow").await, patient.request("/events").await);
    let mut seen = Vec::new();
    while !seen.windows(7).any(|text| text == b"data: 1") {
        assert!(events.read_buf(&mut seen).await.unwrap() > 0);
    }
    patient.ask("TERM");
    assert_eq!(socket.next().await, Some(json!({ "type": "disconnect", "reason": "server_restart", "reconnect": true })));
    assert_eq!(socket.next().await, None);
    events.read_to_end(&mut seen).await.unwrap();
    let events = parse(&seen).text();
    assert!(events.starts_with("data: 1\n\n"), "it ends properly: {events}");
    let mut answer = Vec::new();
    slow.read_to_end(&mut answer).await.unwrap();
    assert_eq!(parse(&answer).text(), "done", "there is time to finish");
    assert!(patient.end().await.success());
    assert_eq!(std::fs::read_to_string(patient.dir.path().join("left")).unwrap(), "Ada", "channels know that the page is gone");

    let mut never = hasty.request("/never").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    hasty.ask("INT");
    let started = std::time::Instant::now();
    assert!(hasty.end().await.success());
    assert!(started.elapsed() < Duration::from_secs(3), "nobody waits after Ctrl-C");
    assert_eq!(never.read(&mut [0; 10]).await.unwrap_or(0), 0);

    let _never = stuck.request("/never").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    stuck.ask("TERM");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(stuck.child.try_wait().unwrap().is_none(), "it waits for the answer");
    stuck.ask("INT");
    let started = std::time::Instant::now();
    assert!(stuck.end().await.success());
    assert!(started.elapsed() < Duration::from_secs(3), "until it's asked again");
}
