//! The server with real connections: what the network adds to a request and a response.

use futures_util::StreamExt;
use noolara::prelude::*;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// A server on a free port, and the directory of its app.
struct Server {
    port: u16,
    task: tokio::task::JoinHandle<noolara::Result<()>>,
    _dir: tempfile::TempDir,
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
        let app = Application::with_config(config).routes(routes).build().await.unwrap();
        // Another program may take the port in between, though hardly ever.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let task = tokio::spawn(async move { noolara::server::serve_on(app, "127.0.0.1", port).await });
        for _ in 0..200 {
            if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Server { port, task, _dir: dir }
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
    c.json(&serde_json::json!({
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

    let broken = String::from_utf8(server.exchange(b"GET /broken HTTP/1.1\r\nhost: localhost\r\n\r\n").await).unwrap();
    assert!(broken.contains("start") && !broken.ends_with("0\r\n\r\n"), "clients can see that something is missing: {broken}");
}

#[tokio::test]
async fn websocket_connections() {
    let configure = |config: &mut Config| {
        config.security.allowed_hosts = vec!["example.com".into()];
        config.security.trusted_origins = vec!["https://app.example.com".into()];
    };
    let server = Server::start(&[], configure, |_| {}).await;
    let connect = async |host: &str, origin: &str| -> u16 {
        let request = format!(
            "GET /cable HTTP/1.1\r\nhost: {host}\r\nconnection: upgrade\r\nupgrade: websocket\r\norigin: {origin}\r\n\
             sec-websocket-version: 13\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\nsec-websocket-protocol: actioncable-v1-json\r\n\r\n"
        );
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut buffer = [0; 1000];
        let size = stream.read(&mut buffer).await.unwrap();
        String::from_utf8_lossy(&buffer[..size]).split(' ').nth(1).unwrap().parse().unwrap()
    };
    assert_eq!(connect("example.com", "https://example.com").await, 101);
    assert_eq!(connect("example.com", "https://app.example.com").await, 101);
    assert_eq!(connect("example.com", "https://evil.com").await, 403);
    assert_eq!(connect("evil.com", "https://evil.com").await, 403);
}
