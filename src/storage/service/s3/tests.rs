//! With a server that pretends to be S3, and with a real one if there is a `TEST_S3_URL`:
//! `http://key:secret@localhost:9000/bucket`.

use super::*;
use crate::app::{App, Application};
use crate::config::{Config, Environment};
use crate::controller::Context;
use crate::http::Response;
use crate::routing::Router;
use crate::storage::service::tests::try_out;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

type Shared<T> = Arc<Mutex<T>>;

fn lock<T>(shared: &Shared<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A server on a free port that ends with the test.
struct Server {
    url: String,
    task: tokio::task::JoinHandle<Result<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn start(routes: impl FnOnce(&mut Router)) -> Server {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut config = Config::defaults(Environment::Test);
        config.database.url = String::new();
        config.server.workers = 1;
        let app: App = Application::with_config(config).routes(routes).build().await.unwrap();
        let task = tokio::spawn(async move { crate::server::serve_on(app, "127.0.0.1", port).await });
        for _ in 0..500 {
            if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                return Server { url: format!("http://127.0.0.1:{port}"), task };
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("nobody listens at {port}");
    }
}

fn environment(variables: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let variables: HashMap<String, String> = variables.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect();
    move |name| variables.get(name).cloned()
}

fn config(bucket: &str) -> S3Config {
    S3Config { bucket: bucket.into(), access_key_id: Some("me".into()), secret_access_key: Some("secret".into()), ..Default::default() }
}

fn file(key: &str, filename: &str, content_type: &str, content: &[u8]) -> FileInfo {
    let (byte_size, checksum) = (content.len() as u64, md5_of(content));
    FileInfo { key: key.into(), filename: filename.into(), content_type: content_type.into(), byte_size, checksum }
}

enum Mishap {
    Refuse(u16, &'static str),
    /// Half of the answer doesn't arrive.
    HangUp,
}

/// What a bucket called `files` contains.
#[derive(Default)]
struct Contents {
    objects: HashMap<String, (Headers, Bytes)>,
    uploads: BTreeMap<String, BTreeMap<u32, Bytes>>,
    /// What happens to the next requests.
    mishaps: VecDeque<Mishap>,
    log: Vec<String>,
}

fn refusal(status: u16, code: &str) -> Response {
    let text = format!("<?xml version=\"1.0\"?>\n<Error><Code>{code}</Code><Message>It&apos;s &quot;{code}&quot;</Message></Error>");
    Response::new(status).with_body(text).with_header("content-type", "application/xml")
}

/// Whether a request is signed for exactly what it is.
fn is_signed(request: &crate::http::Request) -> bool {
    let keys = Keys { id: "me".into(), secret: "secret".into(), token: None, expires_at: None };
    let decode = |text: &str| percent_encoding::percent_decode_str(text).decode_utf8().unwrap().into_owned();
    let query: Vec<(String, String)> = request
        .query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| pair.split_once('=').unwrap())
        .map(|(name, value)| (decode(name), decode(value)))
        .collect();
    let find = |name: &str| query.iter().find(|(known, _)| known == name).map(|(_, value)| value.clone());
    let time = find("X-Amz-Date").or(request.header("x-amz-date").map(String::from)).unwrap();
    let at = chrono::NaiveDateTime::parse_from_str(&time, "%Y%m%dT%H%M%SZ").unwrap().and_utc();
    assert!((Utc::now() - at).abs() < Duration::minutes(1));
    let signer = Signer { keys: &keys, region: "us-east-1", at };
    let named = |names: &str| -> Headers {
        let names = names.split(';').filter(|name| *name != "host");
        names.map(|name| (name.to_string(), request.header(name).unwrap_or_default().to_string())).collect()
    };
    let call = |headers, query| Call { method: &request.method, host: &request.host, path: &request.path, query, headers };
    match request.header("authorization") {
        Some(signature) => {
            let query: Vec<(&str, &str)> = query.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
            let names = signature.split_once("SignedHeaders=").unwrap().1.split(',').next().unwrap();
            signer.headers(call(named(names), &query), UNSIGNED)["authorization"] == signature
        }
        None => {
            let own = query.iter().filter(|(name, _)| !name.starts_with("X-Amz-"));
            let own: Vec<(&str, &str)> = own.map(|(name, value)| (name.as_str(), value.as_str())).collect();
            let seconds = find("X-Amz-Expires").unwrap().parse().unwrap();
            let url = signer.url(call(named(&find("X-Amz-SignedHeaders").unwrap()), &own), seconds);
            url == format!("{}?{}", request.path, request.query)
        }
    }
}

async fn answer(c: Context, contents: Shared<Contents>) -> Result<Response> {
    let (request, mut contents) = (c.request(), lock(&contents));
    let key = c.path().strip_prefix("/files/").map(|key| percent_encoding::percent_decode_str(key).decode_utf8().unwrap().into_owned());
    let Some(key) = key else { return Ok(refusal(404, "NoSuchBucket")) };
    let operation = c.param("uploads").map(|_| "uploads").or(c.param("partNumber").map(|_| "part"));
    let operation = operation.or(c.param("uploadId").map(|_| "upload")).unwrap_or("object");
    contents.log.push(format!("{} {operation}", request.method));
    if !is_signed(request) {
        return Ok(refusal(403, "SignatureDoesNotMatch"));
    }
    match contents.mishaps.pop_front() {
        Some(Mishap::Refuse(status, code)) => return Ok(refusal(status, code)),
        Some(Mishap::HangUp) => {
            let half = stream::iter([Ok(Bytes::from_static(b"half"))]).chain(stream::once(async {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                Err(Error::msg("gone"))
            }));
            return Ok(Response::new(200).with_body(Body::sized_stream(8, half)));
        }
        None => {}
    }
    if let Some(checksum) = request.header("content-md5")
        && checksum != md5_of(&request.body)
    {
        return Ok(refusal(400, "BadDigest"));
    }
    let upload = c.param("uploadId").unwrap_or_default();
    Ok(match (request.method.as_str(), operation) {
        ("PUT", "object") => {
            let headers = request.headers.iter().cloned().collect();
            contents.objects.insert(key, (headers, request.body.clone()));
            Response::new(200)
        }
        ("POST", "uploads") => {
            let id = format!("{key}+/={}", contents.uploads.len());
            contents.uploads.insert(id.clone(), BTreeMap::new());
            contents.objects.insert(format!("{id}.headers"), (request.headers.iter().cloned().collect(), Bytes::new()));
            Response::new(200)
                .with_body(format!("<InitiateMultipartUploadResult><UploadId>{id}</UploadId></InitiateMultipartUploadResult>"))
        }
        ("PUT", "part") => {
            let number = c.param("partNumber").unwrap().parse().unwrap();
            let parts = contents.uploads.get_mut(&upload).expect("a known upload");
            parts.insert(number, request.body.clone());
            Response::new(200).with_header("etag", format!("\"part {number}\""))
        }
        ("POST", "upload") => {
            let parts = contents.uploads.remove(&upload).expect("a known upload");
            let expected: String =
                parts.keys().map(|n| format!("<Part><PartNumber>{n}</PartNumber><ETag>&quot;part {n}&quot;</ETag></Part>")).collect();
            assert_eq!(request.body, format!("<CompleteMultipartUpload>{expected}</CompleteMultipartUpload>"));
            let (headers, _) = contents.objects.remove(&format!("{upload}.headers")).unwrap();
            let all = parts.values().flat_map(|part| part.to_vec()).collect::<Vec<u8>>();
            contents.objects.insert(key, (headers, all.into()));
            Response::new(200).with_body("<CompleteMultipartUploadResult></CompleteMultipartUploadResult>")
        }
        ("DELETE", "upload") => {
            contents.uploads.remove(&upload).expect("a known upload");
            contents.objects.remove(&format!("{upload}.headers"));
            Response::new(204)
        }
        ("DELETE", "object") => {
            contents.objects.remove(&key);
            Response::new(204)
        }
        ("GET" | "HEAD", "object") => {
            let Some((_, content)) = contents.objects.get(&key) else { return Ok(refusal(404, "NoSuchKey")) };
            let range = request.header("range").and_then(|range| range.strip_prefix("bytes=")?.split_once('-'));
            let Some((start, end)) = range else { return Ok(Response::new(200).with_body(content.clone())) };
            let (start, end): (usize, usize) = (start.parse().unwrap(), end.parse().unwrap());
            if start >= content.len() {
                return Ok(refusal(416, "InvalidRange"));
            }
            Response::new(206).with_body(content.slice(start..content.len().min(end + 1)))
        }
        (method, operation) => panic!("{method} {operation}"),
    })
}

/// The pretended S3, its contents, and a service for it that sends parts of 100 KB.
async fn pretend() -> (Server, Shared<Contents>, S3) {
    let contents = Shared::<Contents>::default();
    let shared = contents.clone();
    let server = Server::start(move |r| {
        r.any("/*path", move |c: Context| answer(c, shared.clone())).skip_csrf();
    })
    .await;
    let config = S3Config { endpoint: Some(server.url.clone()), ..config("files") };
    let mut service = S3::with_env(config, &environment(&[])).unwrap();
    Arc::get_mut(&mut service.0).unwrap().part = 100_000;
    (server, contents, service)
}

#[tokio::test]
async fn as_any_service() {
    let (_server, contents, service) = pretend().await;
    try_out(&service).await;
    let contents = lock(&contents);
    assert!(contents.objects.is_empty() && contents.uploads.is_empty());
    assert!(contents.log.iter().any(|request| request == "PUT part"), "{:?}", contents.log);
}

#[tokio::test]
async fn as_a_real_service() {
    let Some(url) = std::env::var("TEST_S3_URL").ok().and_then(|url| Url::parse(&url).ok()) else { return };
    let bucket = url.path().trim_matches('/').to_string();
    let config = S3Config {
        access_key_id: Some(url.username().into()),
        secret_access_key: url.password().map(String::from),
        endpoint: Some(format!("{}://{}:{}", url.scheme(), url.host_str().unwrap(), url.port_or_known_default().unwrap())),
        ..config(&bucket)
    };
    let service = S3::with_env(config, &environment(&[])).unwrap();
    try_out(&service).await;

    // More than one part.
    let content = Bytes::from((0..PART as u32 / 3).flat_map(|i| i.to_le_bytes()).collect::<Vec<u8>>());
    let large = file("folder/ağaç +(1)&.bin", "ağaç.bin", "text/plain", &content);
    let chunks: Vec<Result<Bytes>> =
        (0..content.len()).step_by(1 << 20).map(|at| Ok(content.slice(at..content.len().min(at + (1 << 20))))).collect();
    for body in [Body::from(content.clone()), Body::stream(stream::iter(chunks))] {
        service.upload(&large, body).await.unwrap();
        assert!(service.download(&large.key, None).await.unwrap().into_bytes().await.unwrap() == content);
        service.delete(&large.key).await.unwrap();
    }
    let wrong = FileInfo { checksum: md5_of(b"x"), ..large.clone() };
    assert_eq!(service.upload(&wrong, content.into()).await.unwrap_err().to_string(), "ağaç.bin isn't what its checksum says");
    assert!(!service.exists(&large.key).await.unwrap());

    // What browsers do with the URLs.
    let small = file("ş/b c.txt", "ş b.txt", "text/plain", b"hello");
    let destination = Service::destination(&service, &small, Duration::minutes(1)).unwrap().unwrap();
    let client = client::client().unwrap();
    let put = |content: &'static str| {
        let request = client.put(&destination.url).body(content);
        destination.headers.iter().fold(request, |request, (name, value)| request.header(name, value)).send()
    };
    assert_eq!(put("hello, but longer").await.unwrap().status(), 403);
    assert_eq!(put("hellO").await.unwrap().status(), 400);
    assert_eq!(put("hello").await.unwrap().status(), 200);
    let access =
        Access { content_type: "text/plain", content_disposition: &small.content_disposition(true), expires_in: Duration::minutes(1) };
    let url = Service::url(&service, &small, &access).unwrap().unwrap();
    let answer = client.get(&url).send().await.unwrap();
    assert_eq!(answer.headers()["content-type"], "text/plain");
    assert_eq!(answer.headers()["content-disposition"], small.content_disposition(true).as_str());
    assert_eq!(answer.text().await.unwrap(), "hello");
    assert_eq!(client.get(url.replace("%20c", "%20d")).send().await.unwrap().status(), 403);
    service.delete(&small.key).await.unwrap();
}

#[tokio::test]
async fn large_files() {
    let (_server, contents, service) = pretend().await;
    let content = Bytes::from((0..70_000u32).flat_map(|i| i.to_le_bytes()).collect::<Vec<u8>>());
    let large = file("a b/çay+.bin", "çay.bin", "image/svg+xml", &content);
    service.upload(&large, content.clone().into()).await.unwrap();
    {
        let mut contents = lock(&contents);
        let (headers, stored) = &contents.objects["a b/çay+.bin"];
        assert!(*stored == content);
        assert_eq!(headers["content-type"], "application/octet-stream");
        assert_eq!(headers["content-disposition"], large.content_disposition(false));
        assert_eq!(std::mem::take(&mut contents.log), ["POST uploads", "PUT part", "PUT part", "PUT part", "POST upload"]);
    }

    // A part is tried again, and if nothing helps, the others go as well.
    lock(&contents).mishaps.extend([Mishap::Refuse(503, "SlowDown"), Mishap::Refuse(500, "InternalError")]);
    service.upload(&large, content.clone().into()).await.unwrap();
    assert_eq!(lock(&contents).log.drain(..).filter(|request| request == "POST uploads").count(), 3);
    lock(&contents).mishaps.extend([Mishap::Refuse(503, "SlowDown"), Mishap::Refuse(503, "SlowDown"), Mishap::Refuse(403, "AccessDenied")]);
    let problem = service.upload(&large, content.clone().into()).await.unwrap_err();
    assert_eq!(problem.to_string(), "the bucket files: It's \"AccessDenied\" (AccessDenied)");

    // Nobody waits for the end.
    let endless = Body::stream(stream::iter([Ok(content.slice(..150_000))]).chain(stream::pending()));
    let waiting = tokio::time::timeout(std::time::Duration::from_millis(500), service.upload(&large, endless)).await;
    assert!(waiting.is_err());
    for _ in 0..100 {
        if lock(&contents).uploads.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(lock(&contents).uploads.is_empty());
}

#[tokio::test]
async fn problems() {
    let (server, contents, service) = pretend().await;
    let hello = file("a", "a.txt", "text/plain", b"hello");
    lock(&contents).mishaps.extend([Mishap::Refuse(503, "SlowDown"), Mishap::Refuse(400, "RequestTimeout")]);
    service.upload(&hello, "hello".into()).await.unwrap();

    let message = async |mishaps: Vec<Mishap>| {
        lock(&contents).mishaps.extend(mishaps);
        service.download("a", None).await.err().map(|e| e.to_string())
    };
    let slow = || Mishap::Refuse(503, "SlowDown");
    assert_eq!(message(vec![slow(), slow(), slow()]).await.unwrap(), "the bucket files: It's \"SlowDown\" (SlowDown)");
    assert_eq!(message(vec![Mishap::Refuse(403, "AccessDenied")]).await.unwrap(), "the bucket files: It's \"AccessDenied\" (AccessDenied)");
    lock(&contents).mishaps.push_back(Mishap::HangUp);
    let half = service.download("a", None).await.unwrap().into_bytes().await.unwrap_err().to_string();
    assert!(half.contains("end of file before message length reached"), "{half}");
    lock(&contents).mishaps.push_back(Mishap::Refuse(403, "AccessDenied"));
    let problem = service.exists("a").await.unwrap_err().to_string();
    assert!(problem.starts_with("the bucket files: Forbidden (403). Without the permission s3:ListBucket"), "{problem}");

    // A bucket that doesn't exist isn't a file that doesn't exist.
    let elsewhere = S3Config { endpoint: Some(server.url.clone()), ..config("others") };
    let elsewhere = S3::with_env(elsewhere, &environment(&[])).unwrap();
    let problem = elsewhere.download("a", None).await.unwrap_err();
    assert_eq!((problem.status(), problem.to_string().as_str()), (500, "the bucket others: It's \"NoSuchBucket\" (NoSuchBucket)"));
    assert!(elsewhere.delete("a").await.is_err());

    let nobody = S3Config { endpoint: Some("http://127.0.0.1:1".into()), ..config("files") };
    let problem = S3::with_env(nobody, &environment(&[])).unwrap().exists("a").await.unwrap_err().to_string();
    assert!(problem.contains("onnection refused"), "{problem}");
}

#[test]
fn addresses() {
    let amazon = |region: &str| S3Config { region: Some(region.into()), ..config("my-files") };
    let at = |endpoint: &str| S3Config { endpoint: Some(endpoint.into()), ..config("my-files") };
    let public = |config: S3Config| S3Config { public: true, ..config };
    let photo = file("a b/ç.png", "ç.png", "image/png", b"");
    let url_with = |config: S3Config, variables: &[(&str, &str)], is_download: bool| {
        let disposition = photo.content_disposition(is_download);
        let access = Access { content_type: "image/png", content_disposition: &disposition, expires_in: Duration::seconds(90) };
        Service::url(&S3::with_env(config, &environment(variables)).unwrap(), &photo, &access).unwrap().unwrap()
    };
    let url = |config: S3Config| url_with(config, &[], false);
    for (config, expected) in [
        (amazon("eu-central-1"), "https://my-files.s3.eu-central-1.amazonaws.com/a%20b/%C3%A7.png"),
        (amazon("cn-north-1"), "https://my-files.s3.cn-north-1.amazonaws.com.cn/a%20b/%C3%A7.png"),
        (
            S3Config { bucket: "my.files".into(), ..amazon("eu-central-1") },
            "https://s3.eu-central-1.amazonaws.com/my.files/a%20b/%C3%A7.png",
        ),
        (at("http://localhost:9000/"), "http://localhost:9000/my-files/a%20b/%C3%A7.png"),
        (at("https://example.com:443/storage/s3"), "https://example.com/storage/s3/my-files/a%20b/%C3%A7.png"),
        (S3Config { force_path_style: Some(false), ..at("https://example.com") }, "https://my-files.example.com/a%20b/%C3%A7.png"),
    ] {
        assert_eq!(url(public(config.clone())), expected);
        let signed = url(config);
        assert!(signed.starts_with(&format!("{expected}?X-Amz-Algorithm=")) && signed.contains("&X-Amz-Expires=90&"), "{signed}");
    }
    let domain = S3Config { public_url: Some("https://cdn.example.com/".into()), ..amazon("eu-central-1") };
    assert_eq!(url(domain.clone()), "https://cdn.example.com/a%20b/%C3%A7.png");
    // Only a signature can turn a picture into a download.
    let download = url_with(domain, &[], true);
    assert!(download.contains("amazonaws.com/a%20b/") && download.contains("response-content-disposition=attachment%3B"), "{download}");
    let region = url_with(config("my-files"), &[("AWS_REGION", "us-west-2")], false);
    assert!(region.starts_with("https://my-files.s3.us-west-2.amazonaws.com/") && region.contains("%2Fus-west-2%2Fs3%2F"), "{region}");
    let place = url_with(config("my-files"), &[("AWS_ENDPOINT_URL", "http://minio:9000")], false);
    assert!(place.starts_with("http://minio:9000/my-files/") && place.contains("%2Fus-east-1%2Fs3%2F"), "{place}");

    let service = S3::with_env(amazon("eu-central-1"), &environment(&[])).unwrap();
    let access = Access { content_type: "", content_disposition: "", expires_in: Duration::days(8) };
    assert_eq!(
        Service::url(&service, &photo, &access).unwrap_err().to_string(),
        "URLs of files in S3 can't be valid for longer than 7 days"
    );
    for (config, problem) in [
        (config(""), "the setting `bucket` is missing"),
        (config("a"), "the setting `region` is missing"),
        (at("minio:9000"), "the `endpoint` \"minio:9000\" is no URL"),
        (S3Config { secret_access_key: None, ..amazon("eu-central-1") }, "only one half of the keys is there"),
        (
            S3Config { access_key_id: None, secret_access_key: None, ..at("http://localhost:9000") },
            "there are no keys: set `access_key_id`",
        ),
    ] {
        let found = S3::with_env(config, &environment(&[])).err().unwrap().to_string();
        assert!(found.contains(problem), "{found}");
    }
}

#[test]
fn direct_uploads() {
    let headers = BTreeMap::from([("X-Amz-Acl".to_string(), "public-read".to_string())]);
    let config = S3Config { region: Some("eu-central-1".into()), headers, ..config("my-files") };
    let service = S3::with_env(config, &environment(&[])).unwrap();
    let page = file("a", "a  page.html", "text/html", b"<p>");
    let destination = Service::destination(&service, &page, Duration::minutes(5)).unwrap().unwrap();
    let names = "content-disposition%3Bcontent-length%3Bcontent-md5%3Bcontent-type%3Bhost%3Bx-amz-acl";
    assert!(destination.url.contains(&format!("&X-Amz-SignedHeaders={names}&")), "{}", destination.url);
    let expected = [
        ("content-disposition", "attachment; filename=\"a page.html\""),
        ("content-md5", page.checksum.as_str()),
        ("content-type", "application/octet-stream"),
        ("x-amz-acl", "public-read"),
    ];
    assert_eq!(destination.headers.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect::<Vec<_>>(), expected);
}

/// Machines and containers get keys that don't last.
#[tokio::test]
async fn keys_of_roles() {
    let asked = Shared::<Vec<String>>::default();
    let minutes_left = Arc::new(Mutex::new(60));
    let (log, minutes) = (asked.clone(), minutes_left.clone());
    let keys = move |c: &Context| {
        let mut log = lock(&log);
        log.push(format!("{} {}", c.request().method, c.path()));
        let expires_at = Utc::now() + Duration::minutes(*lock(&minutes));
        (format!("id {}", log.len()), expires_at.format("%Y-%m-%dT%H:%M:%SZ").to_string())
    };
    let server = Server::start(move |r| {
        let (own, role, sts) = (keys.clone(), keys.clone(), keys.clone());
        r.get("/keys", move |c: Context| {
            let ((id, expires_at), header) = (own(&c), c.header("authorization").map(String::from));
            async move {
                assert_eq!(header.as_deref(), Some("the token"));
                c.json(&serde_json::json!({ "AccessKeyId": id, "SecretAccessKey": "s", "Token": "t", "Expiration": expires_at, "RoleArn": "r" }))
            }
        });
        r.put("/latest/api/token", |c: Context| async move {
            assert_eq!(c.header("x-aws-ec2-metadata-token-ttl-seconds"), Some("300"));
            Ok(Response::new(200).with_body("a session"))
        })
        .skip_csrf();
        r.get("/latest/meta-data/iam/security-credentials", |_: Context| async move { Ok(Response::new(200).with_body("web\n")) });
        r.get("/latest/meta-data/iam/security-credentials/web", move |c: Context| {
            let ((id, expires_at), header) = (role(&c), c.header("x-aws-ec2-metadata-token").map(String::from));
            async move {
                assert_eq!(header.as_deref(), Some("a session"));
                c.json(&serde_json::json!({ "Code": "Success", "AccessKeyId": id, "SecretAccessKey": "s", "Token": "t", "Expiration": expires_at }))
            }
        });
        r.post("/", move |c: Context| {
            let (id, expires_at) = sts(&c);
            async move {
                if c.param("WebIdentityToken").as_deref() != Some("who I am") {
                    return Ok(refusal(400, "InvalidIdentityToken"));
                }
                assert_eq!((c.param("RoleArn").as_deref(), c.param("Action").as_deref()), (Some("arn:web"), Some("AssumeRoleWithWebIdentity")));
                Ok(Response::new(200).with_body(format!(
                    "<Credentials><SessionToken>t</SessionToken><SecretAccessKey>s</SecretAccessKey>\
                     <Expiration>{expires_at}</Expiration><AccessKeyId>{id}</AccessKeyId></Credentials>"
                )))
            }
        })
        .skip_csrf();
    })
    .await;

    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "who I am\n").unwrap();
    let shared = dir.path().join("credentials");
    std::fs::write(&shared, "[default]\naws_access_key_id = a\n\n[work]\n# mine\naws_access_key_id=b\naws_secret_access_key = c=\n[x]\n")
        .unwrap();
    let nothing = S3Config { access_key_id: None, secret_access_key: None, ..config("files") };
    let find = |variables: &[(&str, &str)]| KeyRing::find(&nothing, "eu-central-1", &environment(variables));
    let url = |path: &str| format!("{}{path}", server.url);

    // Those that are fixed.
    let fixed = find(&[("AWS_ACCESS_KEY_ID", "a"), ("AWS_SECRET_ACCESS_KEY", "b"), ("AWS_SESSION_TOKEN", "c")]).unwrap().ready().unwrap();
    assert_eq!((fixed.id.as_str(), fixed.secret.as_str(), fixed.token.as_deref()), ("a", "b", Some("c")));
    let fixed = find(&[("AWS_SHARED_CREDENTIALS_FILE", shared.to_str().unwrap()), ("AWS_PROFILE", "work")]).unwrap().ready().unwrap();
    assert_eq!((fixed.id.as_str(), fixed.secret.as_str(), fixed.token), ("b", "c=", None));

    // Those that aren't. Nobody knows them before somebody asks.
    let machine = [("AWS_EC2_METADATA_SERVICE_ENDPOINT", server.url.as_str())];
    let container = [("AWS_CONTAINER_CREDENTIALS_FULL_URI", &*url("/keys")), ("AWS_CONTAINER_AUTHORIZATION_TOKEN", "the token")];
    let web =
        [("AWS_WEB_IDENTITY_TOKEN_FILE", token.to_str().unwrap()), ("AWS_ROLE_ARN", "arn:web"), ("AWS_ENDPOINT_URL_STS", &server.url)];
    for (variables, path) in
        [(&machine[..], "GET /latest/meta-data/iam/security-credentials/web"), (&container, "GET /keys"), (&web, "POST /")]
    {
        let ring = find(variables).unwrap();
        assert!(ring.ready().is_none());
        // Many want them at the same time.
        let keys = (0..5).map(|_| (ring.clone(), unblock)).map(|(ring, unblock)| unblock(move || ring.get().unwrap()));
        let keys = futures_util::future::join_all(keys).await;
        assert_eq!(std::mem::take(&mut *lock(&asked)), [path]);
        assert!(keys.iter().all(|keys| keys.as_ref().unwrap() == &ring.ready().unwrap()));
        assert_eq!((ring.ready().unwrap().secret.as_str(), ring.ready().unwrap().token.as_deref()), ("s", Some("t")));
    }

    // They are renewed before they end, while the old ones are still used.
    *lock(&minutes_left) = 2;
    let ring = find(&container).unwrap();
    let get = async || {
        let ring = ring.clone();
        unblock(move || ring.get().unwrap()).await.unwrap().id
    };
    assert_eq!(get().await, "id 1");
    *lock(&minutes_left) = 60;
    assert_eq!(get().await, "id 1");
    for _ in 0..100 {
        if get().await == "id 2" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!((get().await, get().await), ("id 2".into(), "id 2".into()));
    assert_eq!(lock(&asked).len(), 2);

    std::fs::write(&token, "somebody else").unwrap();
    let ring = find(&web).unwrap();
    let problem = unblock(move || ring.get().unwrap_err().to_string()).await.unwrap();
    assert!(
        problem.starts_with("there are no keys for S3 (It's \"InvalidIdentityToken\" (InvalidIdentityToken)): set `access_key_id`"),
        "{problem}"
    );
}
