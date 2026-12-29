//! What happens to a request around its action: hosts, HTTPS, other sites, files, sessions,
//! forged requests, formats and errors.

use noolara::controller::Event;
use noolara::http::Browsers;
use noolara::prelude::*;
use noolara::testing::{TestClient, TestResponse};
use serde_json::Value as Json;
use std::path::Path;
use tempfile::TempDir;

struct Site {
    client: TestClient,
    dir: TempDir,
}

impl std::ops::Deref for Site {
    type Target = TestClient;
    fn deref(&self) -> &TestClient {
        &self.client
    }
}

impl Site {
    fn write(&self, file: &str, content: &str) {
        write(self.dir.path(), file, content);
    }

    /// Send a request with these headers.
    async fn send(&self, method: &str, uri: &str, headers: &[(&str, &str)]) -> TestResponse {
        let request = headers.iter().fold(Request::new(method, uri), |request, (name, value)| request.with_header(name, *value));
        self.request(request).await
    }
}

fn write(root: &Path, file: &str, content: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

async fn site_with(files: &[(&str, &str)], configure: impl FnOnce(&mut Config), change: impl FnOnce(Application) -> Application) -> Site {
    let dir = tempfile::tempdir().unwrap();
    for (file, content) in files {
        write(dir.path(), file, content);
    }
    let mut config = Config::defaults(Environment::Test);
    config.root = dir.path().to_path_buf();
    config.database.url = String::new();
    config.security.expose_detailed_errors = false;
    configure(&mut config);
    let app = change(Application::with_config(config)).build().await.unwrap();
    Site { client: TestClient::new(app), dir }
}

async fn site(files: &[(&str, &str)], configure: impl FnOnce(&mut Config), routes: impl FnOnce(&mut Router)) -> Site {
    site_with(files, configure, |app| app.routes(routes)).await
}

async fn hello(_c: Context) -> noolara::Result<Response> {
    Ok(Response::text("hello"))
}

#[tokio::test]
async fn hosts_and_https() {
    let configure = |config: &mut Config| {
        config.security.allowed_hosts = vec!["example.com".into()];
        config.security.force_ssl = true;
        config.security.enable_hsts = true;
    };
    let site = site(&[("public/robots.txt", "x")], configure, |r| {
        r.root(|c: Context| async move {
            c.set_cookie_value("a", "1");
            Ok(Response::text(c.request().url()))
        });
        r.get("/up", hello);
    })
    .await;

    for (uri, status) in [("http://evil.com/", 403), ("https://evil.com/robots.txt", 403), ("https://exa\"mple.com/", 400)] {
        site.get(uri).await.assert_status(status);
    }
    assert_eq!(site.get("http://evil.com/").await.body, "Forbidden", "no hints for strangers");
    site.get("http://10.0.0.1/up").await.assert_ok().assert_contains("hello");

    let redirect = site.get("http://example.com:80/?a=1").await.assert_status(301);
    assert_eq!(redirect.header("location"), Some("https://example.com/?a=1"));
    assert_eq!(redirect.header("strict-transport-security"), None, "browsers ignore it over HTTP");
    site.send("POST", "http://example.com/", &[]).await.assert_status(308);

    let page = site.get("https://example.com/").await.assert_ok().assert_contains("https://example.com/");
    assert!(page.header("strict-transport-security").unwrap().starts_with("max-age="));
    assert!(page.response.cookies[0].to_header().contains("; Secure"));
}

/// Where the names of controllers come from.
mod controllers {
    pub mod admin {
        use noolara::prelude::*;

        #[derive(Model, Debug, Clone, Default, Serialize)]
        pub struct Note {
            pub id: Id,
        }
        impl Model for Note {}

        pub struct NotesController;
        impl Controller for NotesController {}

        impl NotesController {
            /// Render the template that the parameter names.
            pub async fn show(c: Context) -> Result<Response> {
                c.render(&c.param("template").unwrap_or_default(), context! {})
            }

            pub async fn path(c: Context) -> Result<Response> {
                Ok(Response::text(c.path_to(&Note { id: 7.into() })?))
            }
        }
    }
}

#[tokio::test]
async fn templates_of_the_controller() {
    use controllers::admin::NotesController;
    let files = [
        ("app/views/admin/notes/index.html", "own index"),
        ("app/views/admin/notes/feed.xml", "own feed"),
        ("app/views/application/index.html", "index of all"),
        ("app/views/application/empty.html", "nothing here"),
        ("app/views/index.html", "at the top"),
        ("app/views/top.html", "at the top"),
        ("app/views/shared/note.html", "shared"),
    ];
    let site = site(
        &files,
        |_| {},
        |r| {
            r.controller::<NotesController>(|r| {
                r.get("/notes/path", NotesController::path);
                r.get("/notes/:id", NotesController::show).name("note");
            });
            r.get("/closure", |c: Context| async move { c.render("top", context! {}) });
        },
    )
    .await;
    for (template, content) in [
        ("index", "own index"),
        ("empty", "nothing here"),
        ("top", "at the top"),
        ("shared/note", "shared"),
        ("admin/notes/index", "own index"),
        ("feed.xml", "own feed"),
    ] {
        assert_eq!(site.get(&format!("/notes/1?template={template}")).await.assert_ok().body, content, "{template}");
    }
    // There is one, but not in the format that a browser asks for.
    assert_eq!(site.get("/notes/1?template=feed").await.assert_ok().body, "own feed");
    let request = Request::new("GET", "/notes/1?template=feed").with_header("accept", "text/html");
    site.request(request).await.assert_status(500).assert_not_contains("own feed");
    site.get("/closure").await.assert_ok().assert_contains("at the top");
    assert_eq!(site.get("/notes/path").await.body, "/notes/7");
    let missing = site.app().views().render_standalone("missing", "html", &(), None, "en").unwrap_err();
    assert!(missing.to_string().contains("missing.html"), "{missing}");
}

#[tokio::test]
async fn parts_of_applications() {
    let greet = |app: Application| {
        app.manage(Greeting("Hello")).routes(|r| {
            r.get("/greeting", |c: Context| async move { Ok(Response::text(c.app().state::<Greeting>().unwrap().0)) });
        })
    };
    let site = site_with(&[], |_| {}, |app| app.include(greet).include(|app| app)).await;
    assert_eq!(site.get("/greeting").await.assert_ok().body, "Hello");
}

struct Greeting(&'static str);

#[tokio::test]
async fn blocked_hosts_in_development() {
    let configure = |config: &mut Config| {
        config.security.allowed_hosts = vec![".localhost".into()];
        config.security.expose_detailed_errors = true;
    };
    let site = site(&[], configure, |r| {
        r.root(hello);
    })
    .await;
    site.get("http://app.localhost:3000/").await.assert_ok();
    let page = site.get("http://my-app.example/").await.assert_status(403);
    page.assert_contains("allowed_hosts = [\".localhost\", \"my-app.example\"]").assert_contains("config/environments/test.toml");
}

#[tokio::test]
async fn requests_of_other_sites() {
    let configure = |config: &mut Config| {
        config.cors.allow_origin = "https://app.example.com".into();
        config.cors.paths = vec!["/api/".into()];
        config.cors.allow_credentials = true;
    };
    let site = site(&[], configure, |r| {
        r.scope("/api", |r| {
            r.get("/posts", hello);
            r.post("/posts", hello);
        });
    })
    .await;
    let origin = ("origin", "https://app.example.com");
    let asks = ("access-control-request-method", "DELETE");
    let preflight = site.send("OPTIONS", "/api/posts", &[origin, asks]).await.assert_status(204);
    let preflight = preflight.assert_header("access-control-allow-origin", "https://app.example.com");
    assert!(preflight.header("access-control-allow-methods").unwrap().contains("DELETE"));
    assert_eq!(preflight.header("vary"), Some("Access-Control-Request-Method, Access-Control-Request-Headers, Origin"));

    let page = site.send("GET", "/api/posts", &[origin]).await.assert_ok();
    page.assert_header("access-control-allow-origin", "https://app.example.com").assert_header("access-control-allow-credentials", "true");
    let missing = site.send("GET", "/api/nothing", &[origin]).await.assert_status(404);
    missing.assert_header("access-control-allow-origin", "https://app.example.com");
    let stranger = site.send("GET", "/api/posts", &[("origin", "https://evil.com")]).await.assert_ok();
    assert_eq!((stranger.header("access-control-allow-origin"), stranger.header("vary")), (None, Some("Origin")));
    // Not a question about CORS, but about the methods.
    site.send("OPTIONS", "/api/posts", &[]).await.assert_status(204).assert_header("allow", "GET, HEAD, POST");
}

#[tokio::test]
async fn files() {
    let files = [
        ("public/robots.txt", "robots"),
        ("public/about.html", "<h1>About</h1>"),
        ("public/docs/index.html", "<h1>Docs</h1>"),
        ("public/şubat raporu.txt", "0123456789"),
        ("public/app.js", "let plain"),
        ("public/app.js.gz", "zipped"),
        ("secret.txt", "secret"),
        ("app/assets/stylesheets/application.css", "body{}"),
        ("app/views/home.html", "{{ stylesheet_link_tag('application') }}"),
    ];
    let site = site(
        &files,
        |config| config.server.static_max_age = 60,
        |r| {
            r.root(|c: Context| async move { c.render("home", ()) });
            r.post("/about", hello);
        },
    )
    .await;

    let robots = site.get("/robots.txt").await.assert_ok().assert_contains("robots").assert_header("cache-control", "public, max-age=60");
    assert_eq!(robots.header("content-type"), Some("text/plain; charset=utf-8"));
    let etag = robots.header("etag").unwrap();
    let again = site.send("GET", "/robots.txt", &[("if-none-match", etag)]).await.assert_status(304);
    assert_eq!((again.body.as_str(), again.header("content-type")), ("", None));
    let head = site.head("/robots.txt").await.assert_ok().assert_header("content-length", "6");
    assert_eq!(head.body, "");

    site.get("/about").await.assert_ok().assert_contains("About");
    site.get("/docs").await.assert_ok().assert_contains("Docs");
    site.get("/docs/").await.assert_ok().assert_contains("Docs");
    site.send("POST", "/about", &[]).await.assert_ok().assert_contains("hello");
    for outside in ["/../secret.txt", "/%2e%2e/secret.txt", "/docs/%2e%2e/%2e%2e/secret.txt", "/assets/../../secret.txt", "/nothing"] {
        site.get(outside).await.assert_status(404);
    }

    let turkish = "/%C5%9Fubat%20raporu.txt";
    site.get(turkish).await.assert_ok().assert_contains("0123456789");
    let part = site.send("GET", turkish, &[("range", "bytes=2-4")]).await.assert_status(206).assert_header("content-range", "bytes 2-4/10");
    assert_eq!(part.body, "234");
    site.send("GET", turkish, &[("range", "bytes=20-")]).await.assert_status(416).assert_header("content-range", "bytes */10");

    let zipped = site.send("GET", "/app.js", &[("accept-encoding", "br, gzip")]).await.assert_ok().assert_contains("zipped");
    let zipped = zipped.assert_header("content-encoding", "gzip").assert_header("vary", "Accept-Encoding");
    assert_eq!(zipped.header("content-type"), Some("text/javascript; charset=utf-8"));
    site.send("GET", "/app.js", &[("accept-encoding", "gzip;q=0")])
        .await
        .assert_contains("let plain")
        .assert_header("vary", "Accept-Encoding");

    let home = site.get("/").await.assert_ok().body;
    let url = home.split('"').find(|part| part.starts_with("/assets/")).unwrap();
    site.get(url).await.assert_contains("body{}").assert_header("cache-control", "public, max-age=31536000, immutable");
    site.get("/assets/application.css?v=old").await.assert_contains("body{}").assert_header("cache-control", "public, max-age=60");
}

#[tokio::test]
async fn unchanged_pages_are_not_sent_again() {
    let site = site(
        &[],
        |_| {},
        |r| {
            r.get("/page", hello);
            r.get("/public", |c: Context| async move {
                c.expires_publicly_in(5.minutes());
                c.session_set("visits", 1);
                Ok(Response::text("for all"))
            });
            r.get("/secret", |c: Context| async move {
                c.no_store();
                Ok(Response::text("for you"))
            });
        },
    )
    .await;
    let page = site.get("/page").await.assert_ok().assert_header("cache-control", "max-age=0, private, must-revalidate");
    let etag = page.header("etag").unwrap();
    let again = site.send("GET", "/page", &[("if-none-match", etag)]).await.assert_status(304);
    assert_eq!((again.body.as_str(), again.header("etag")), ("", Some(etag)));
    let head = site.head("/page").await.assert_ok().assert_header("content-length", "5");
    assert_eq!((head.body.as_str(), head.header("etag")), ("", Some(etag)));

    let public = site.get("/public").await.assert_header("cache-control", "max-age=300, public");
    assert!(public.response.cookies.is_empty(), "a proxy would give the session to everyone");
    let secret = site.get("/secret").await.assert_header("cache-control", "no-store");
    assert_eq!(secret.header("etag"), None);
}

#[tokio::test]
async fn fresh_when_and_what_a_page_depends_on() {
    let files = [("app/views/post.html", "post")];
    let site = site(
        &files,
        |config| config.views.reload = true,
        |r| {
            r.get("/post", |c: Context| async move {
                c.fresh_when(&("post", 1i64, DateTime::from_timestamp(1_700_000_000, 0).unwrap()))?;
                c.render("post", ())
            });
            r.post("/login", |c: Context| async move {
                c.session_set("user_id", 7);
                Ok(c.head(204))
            });
        },
    )
    .await;
    let page = site.get("/post").await.assert_ok();
    let etag = page.header("etag").unwrap().to_string();
    let known = [("if-none-match", etag.as_str())];
    let revisit = || site.send("GET", "/post", &known);
    revisit().await.assert_status(304).assert_header("etag", &etag);
    site.send("GET", "/post", &[("if-none-match", &etag), ("accept", "application/json")]).await.assert_status(406);
    site.write("app/views/post.html", "a new design");
    revisit().await.assert_ok().assert_contains("a new design");
    site.write("app/views/post.html", "post");
    site.post_form("/login", &[]).await.assert_status(204);
    revisit().await.assert_ok();
}

#[tokio::test]
async fn error_pages() {
    let files = [
        (
            "app/views/layouts/application.html",
            "<main>{{ content }}</main>{% if current_path == '/fail/broken' %}{{ no_such_helper() }}{% endif %}",
        ),
        ("app/views/errors/404.html", "<p>nothing at {{ current_path }}</p>"),
        ("app/views/errors/500.html", "<p>sorry</p>"),
        ("public/403.html", "<p>no entry</p>"),
        ("public/403.tr.html", "<p>girilmez</p>"),
    ];
    let site = site(
        &files,
        |_| {},
        |r| {
            r.get("/fail/:status", |c: Context| async move {
                if let Some(locale) = c.param("locale") {
                    c.set_locale(&locale);
                }
                match c.param("status").as_deref() {
                    Some("403") => Err(Error::Forbidden),
                    Some("409") => Err(Error::RecordNotUnique("index users_on_email".into())),
                    Some("422") => {
                        let mut errors = Errors::new();
                        errors.add("title", "is odd");
                        Err(Error::RecordInvalid(errors))
                    }
                    Some("panic") => panic!("out of coffee"),
                    Some("missing-record") => Err(Error::RecordNotFound("User with 'id'=7".into())),
                    _ => Err(Error::msg("the password is 1234")),
                }
            });
            r.post("/broken/form", hello);
        },
    )
    .await;

    let missing = site.get("/missing/page").await.assert_status(404);
    assert_eq!(missing.body, "<main><p>nothing at /missing/page</p></main>");
    assert_eq!(site.get("/fail/broken").await.assert_status(500).body, "<p>sorry</p>", "without the layout, which fails too");
    assert_eq!(site.get("/fail/403").await.assert_status(403).body, "<p>no entry</p>");
    assert_eq!(site.get("/fail/403?locale=tr").await.assert_status(403).body, "<p>girilmez</p>");
    let conflict = site.get("/fail/409?locale=tr").await.assert_status(409).assert_contains("Sizinkiyle çakışan başka bir değişiklik");
    conflict.assert_not_contains("users_on_email");

    let json = |path: &'static str| site.get_json(path);
    let invalid: serde_json::Value = json("/fail/422").await.assert_status(422).json();
    assert_eq!(invalid["errors"]["title"][0], "is odd");
    for (path, status) in [("/fail/x", 500), ("/fail/panic", 500), ("/fail/409", 409), ("/fail/missing-record", 404)] {
        let body: serde_json::Value = json(path).await.assert_status(status).json();
        assert_eq!((body["status"].as_u64(), body.get("message")), (Some(status.into()), None), "{path}");
    }
    let csv = site.send("GET", "/fail/x", &[("accept", "text/csv")]).await.assert_status(500);
    assert_eq!((csv.body.as_str(), csv.response.content_type()), ("Internal Server Error", Some("text/plain; charset=utf-8")));
    let turbo = "text/vnd.turbo-stream.html, text/html, application/xhtml+xml";
    site.send("GET", "/missing/page", &[("accept", turbo)]).await.assert_status(404).assert_contains("<main>");

    // Known paths with other methods.
    let wrong = site.send("PUT", "/broken/form", &[("accept", "application/json")]).await.assert_status(405).assert_header("allow", "POST");
    assert_eq!(wrong.json::<serde_json::Value>()["message"], "PUT is not allowed here, only POST");
    // Requests that can't be read.
    let broken = Request::new("POST", "/broken/form").with_header("content-type", "application/json").with_body("{");
    site.request(broken).await.assert_status(400);
}

const OLD_FIREFOX: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:115.0) Gecko/20100101 Firefox/115.0";
const NEW_FIREFOX: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Firefox/128.0";

/// Lets nobody in with an old browser.
struct ModernController;

impl Controller for ModernController {
    async fn before_action(c: &mut Context) -> noolara::Result<()> {
        if let Some(locale) = c.param("locale") {
            c.set_locale(&locale);
        }
        c.allow_browser(Browsers::modern())
    }
}

impl ModernController {
    async fn show(c: Context) -> noolara::Result<Response> {
        let (browser, version) = c.request().browser().unzip();
        Ok(Response::text(format!("{browser:?} {}", version.map(|version| version.to_string()).unwrap_or_default())))
    }
}

#[tokio::test]
async fn old_browsers() {
    let routes = |r: &mut Router| r.controller::<ModernController>(|r| _ = r.get("/show", ModernController::show));
    let site = site(&[], |_| {}, routes).await;
    let visit = |path: &'static str, browser: &'static str| {
        let site = &site;
        async move { site.send("GET", path, &[("user-agent", browser)]).await }
    };
    assert_eq!(visit("/show", NEW_FIREFOX).await.assert_ok().body, "Some(Firefox) 128.0");
    assert_eq!(visit("/show", "curl/8.5.0").await.assert_ok().body, "None ");
    site.get("/show").await.assert_ok();

    // Without a page of the app's own.
    let (page, events) = site.capture_events("unsupported_browser.controller", visit("/show", OLD_FIREFOX)).await;
    page.assert_status(406).assert_contains("Your browser is not supported.");
    assert_eq!(events[0].payload, json!({ "browser": "Firefox", "version": "115.0", "user_agent": OLD_FIREFOX }));
    visit("/show?locale=tr", OLD_FIREFOX).await.assert_status(406).assert_contains("Tarayıcınız desteklenmiyor.");
    let as_json = [("user-agent", OLD_FIREFOX), ("accept", "application/json")];
    let answer: serde_json::Value = site.send("GET", "/show", &as_json).await.assert_status(406).json();
    let message = "This browser is not supported: Firefox 115.0";
    assert_eq!(answer, json!({ "status": 406, "error": "Not Acceptable", "message": message }));

    site.write("public/406.html", "nothing suitable");
    assert_eq!(visit("/show", OLD_FIREFOX).await.assert_status(406).body, "nothing suitable");
    site.write("public/406-unsupported-browser.html", "please upgrade");
    site.write("public/406-unsupported-browser.tr.html", "lütfen güncelleyin");
    assert_eq!(visit("/show", OLD_FIREFOX).await.assert_status(406).body, "please upgrade");
    assert_eq!(visit("/show?locale=tr", OLD_FIREFOX).await.assert_status(406).body, "lütfen güncelleyin");
    site.write("app/views/errors/406-unsupported-browser.html", "too old for {{ current_path }}");
    assert_eq!(visit("/show", OLD_FIREFOX).await.assert_status(406).body, "too old for /show");

    // Developers see what others see too, because there is nothing to repair.
    let site = self::site(&[], |config| config.security.expose_detailed_errors = true, routes).await;
    let page = site.send("GET", "/show", &[("user-agent", OLD_FIREFOX)]).await.assert_status(406);
    page.assert_contains("Your browser is not supported.").assert_not_contains("Request ID");
}

/// With the files that new applications get.
#[tokio::test]
async fn a_site_to_install() {
    let files = [
        ("app/views/pwa/manifest.json", include_str!("../src/generators/templates/app/app/views/pwa/manifest.json.tt")),
        ("app/views/pwa/service-worker.js", include_str!("../src/generators/templates/app/app/views/pwa/service-worker.js.tt")),
        ("app/views/layouts/application.html", "<main>{{ content }}</main>"),
        ("app/views/page.html", "{{ pwa_manifest_path() }} {{ pwa_service_worker_path() }} {{ shop_pwa_manifest_path() }}"),
    ];
    let configure = |config: &mut Config| config.app_name = "Tim's \"Shop\"".into();
    let site = site(&files, configure, |r| {
        r.pwa();
        r.namespace("shop", |r| r.pwa());
        r.get("/page", |c: Context| async move { c.render("page", ()) });
    })
    .await;
    assert_eq!(site.get("/page").await.body, "<main>/manifest.json /service-worker.js /shop/manifest.json</main>");
    for path in ["/manifest.json", "/shop/manifest.json"] {
        let manifest = site.get(path).await.assert_ok().assert_header("content-type", "application/manifest+json");
        let manifest: serde_json::Value = manifest.json();
        assert_eq!((&manifest["name"], &manifest["lang"]), (&json!("Tim's \"Shop\""), &json!("en")));
    }
    let script = site.get("/service-worker.js").await.assert_ok().assert_header("content-type", "text/javascript; charset=utf-8");
    script.assert_contains("addEventListener(\"push\"").assert_not_contains("<main>");
}

#[tokio::test]
async fn error_pages_for_developers() {
    let files = [("app/views/broken.html", "<p>\n{{ missing_helper(1) }}\n</p>")];
    let site = site(
        &files,
        |config| config.security.expose_detailed_errors = true,
        |r| {
            r.get("/broken", |c: Context| async move { c.render("broken", ()) });
            r.get("/none", |c: Context| async move { c.render("posts/none", ()) });
            r.get("/panic", |c: Context| async move {
                c.session_set("lost", true);
                let list: Vec<i32> = c.param("list").iter().map(|n| n.parse().unwrap()).collect();
                Ok(Response::text(list[7].to_string()))
            });
        },
    )
    .await;
    let page = site.get("/broken?password=1234&page=2").await.assert_status(500).assert_contains("broken.html");
    let page = page.assert_contains("<span class=\"cause\"><span class=\"number\">   2 </span>{{ missing_helper(1) }}</span>");
    page.assert_contains("&quot;page&quot;: &quot;2&quot;").assert_not_contains("1234");
    site.get("/none").await.assert_status(500).assert_contains("posts/none.html").assert_contains("Create this file");
    let page = site.get("/panic").await.assert_status(500).assert_contains("index out of bounds").assert_contains("list[7].to_string()");
    assert!(page.response.cookies.is_empty(), "the session isn't changed by an action that fails");
    site.get("/nowhere").await.assert_status(404).assert_contains("GET  /panic");
    let json: serde_json::Value = site.get_json("/none").await.assert_status(500).json();
    assert!(json["message"].as_str().unwrap().contains("Missing template"));
}

#[tokio::test]
async fn pending_migrations() {
    struct CreateThings;
    impl Migration for CreateThings {
        fn version(&self) -> &'static str {
            "20260101000000"
        }
        fn name(&self) -> &'static str {
            "CreateThings"
        }
        fn change(&self, s: &mut Schema) {
            s.create_table("things", |t| {
                t.string("name");
            });
        }
    }
    let configure = |config: &mut Config| {
        config.env = Environment::Development;
        config.security.expose_detailed_errors = true;
        config.security.csrf_protection = true;
        config.database.url = "sqlite::memory:".into();
    };
    let site = site_with(&[("src/db/schema.rs", "")], configure, |app| {
        app.migrations(vec![Box::new(CreateThings)]).schema(|_| {}).routes(|r| {
            r.get("/things", |c: Context| async move {
                Ok(Response::text(c.db()?.scalar::<i64>("SELECT COUNT(*) FROM things", &[]).await?.to_string()))
            });
        })
    })
    .await;
    let page = site.get("/things").await.assert_status(500).assert_contains("20260101000000 CreateThings").assert_contains("Run pending");
    let token = page.csrf_token().unwrap();
    site.post_form("/noolara/migrate", &[]).await.assert_status(422);
    let form = Request::new("POST", "/noolara/migrate")
        .with_header("content-type", "application/x-www-form-urlencoded")
        .with_header("referer", "http://localhost/things")
        .with_body(form_urlencoded::Serializer::new(String::new()).append_pair("authenticity_token", &token).finish());
    let done = site.request(form).await.assert_redirected_to("/things");
    assert_eq!(site.follow_redirect(&done).await.assert_ok().body, "0");
    let schema = std::fs::read_to_string(site.app().config().root.join("src/db/schema.rs")).unwrap();
    assert!(schema.contains("s.version(\"20260101000000\", Dialect::Sqlite);\n\n    s.create_table(\"things\", |t| {"), "{schema}");
}

#[tokio::test]
async fn forged_requests() {
    struct FormsController;
    impl Controller for FormsController {
        async fn rescue_from(_c: &Context, error: Error) -> noolara::Result<Response> {
            match error {
                Error::InvalidAuthenticityToken => Ok(Response::text("reload the page").with_status(422)),
                other => Err(other),
            }
        }
    }
    let configure = |config: &mut Config| {
        config.security.csrf_protection = true;
        config.security.trusted_origins = vec!["https://*.partner.com".into()];
    };
    let site = site(&[("app/views/form.html", "{{ csrf_meta_tags() }}")], configure, |r| {
        r.get("/form", |c: Context| async move { c.render("form", ()) });
        r.get("/plain", hello);
        r.post("/form", hello);
        r.delete("/form", |_c: Context| async { Ok(Response::text("deleted")) });
        r.post("/webhook", hello).skip_csrf();
        r.controller::<FormsController>(|r| {
            r.post("/rescued", hello);
        });
    })
    .await;
    assert!(site.get("/plain").await.response.cookies.is_empty(), "pages without a form need no session");
    site.post_form("/form", &[]).await.assert_status(422);
    let token = site.csrf_token("/form").await.unwrap();
    site.post_form("/form", &[("authenticity_token", &token)]).await.assert_ok();
    site.post_form("/form", &[("authenticity_token", "wrong")]).await.assert_status(422);
    site.post_form("/webhook", &[]).await.assert_ok();
    site.post_form("/rescued", &[]).await.assert_status(422).assert_contains("reload the page");

    let deletion = site.post_form("/form", &[("authenticity_token", &token), ("_method", "delete")]).await.assert_ok();
    assert_eq!(deletion.body, "deleted");
    assert_eq!(site.post_form("/form?_method=delete", &[("authenticity_token", &token)]).await.body, "hello", "not from the query string");
    let from = |origin: &str| {
        site.request(Request::new("POST", "/form").with_header("x-csrf-token", token.as_str()).with_header("origin", origin))
    };
    from("http://localhost").await.assert_ok();
    from("https://www.partner.com").await.assert_ok();
    from("https://evil.com").await.assert_status(422);
    from("null").await.assert_status(422);

    // Browsers never send a token on their own; cookies they do.
    let bearer = Request::new("POST", "/form").with_header("authorization", "Bearer abc");
    site.request(bearer.clone()).await.assert_status(422);
    site.clear_cookies();
    site.request(bearer).await.assert_ok();
}

#[tokio::test]
async fn sessions_and_flash() {
    let files = [("app/views/show.html", "[{{ notice }}]"), ("app/views/quiet.html", "nothing")];
    let site = site(
        &files,
        |config| config.session.max_age = Some(100),
        |r| {
            r.post("/save", |c: Context| async move { Ok(c.redirect_to("/show").notice("Kaydedildi ✓")) });
            r.get("/quiet", |c: Context| async move { c.render("quiet", ()) });
            r.get("/show", |c: Context| async move { c.render("show", ()) });
            r.get("/big", |c: Context| async move {
                c.session_set("list", "x".repeat(5000));
                Ok(Response::text("saved"))
            });
            r.get("/fail", |c: Context| async move {
                c.session_set("half", "done");
                c.set_cookie_value("half", "done");
                c.flash("notice", "It worked!");
                Err(Error::msg("no"))
            });
            r.get("/user", |c: Context| async move {
                match c.param("id") {
                    Some(id) => c.session_set("user", id),
                    None if c.param("reset").is_some() => c.reset_session(),
                    None => {}
                }
                Ok(Response::text(c.session_get::<String>("user").unwrap_or_default()))
            });
        },
    )
    .await;

    site.post_form("/save", &[]).await.assert_redirected_to("/show");
    site.get("/quiet").await.assert_contains("nothing");
    assert_eq!(site.get("/show").await.body, "[Kaydedildi ✓]", "messages wait for a page that shows them");
    assert_eq!(site.get("/show").await.body, "[]");
    let key = &site.app().config().session.key;
    assert_eq!(site.cookie(key), None, "nothing is left to remember");

    site.get("/user?id=ada").await.assert_contains("ada");
    let cookie = site.cookie(key).unwrap();
    assert!(site.get("/user").await.response.cookies.is_empty(), "the cookie is still fresh");
    site.get("/fail").await.assert_status(500);
    assert_eq!((site.cookie(key).as_ref(), site.cookie("half")), (Some(&cookie), None));
    assert_eq!(site.get("/show").await.body, "[]");
    site.get("/big").await.assert_status(500);
    assert_eq!(site.get("/user").await.body, "ada", "a session that doesn't fit leaves the old one");

    let last = if cookie.ends_with('x') { 'y' } else { 'x' };
    let tampered = site.send("GET", "/user", &[("cookie", &format!("{key}={}{last}", &cookie[..cookie.len() - 1]))]).await;
    assert_eq!((tampered.body.as_str(), tampered.response.cookies.len()), ("", 1), "it is removed");
    site.get("/user?reset=1").await.assert_ok();
    assert_eq!(site.cookie(key), None);
}

#[tokio::test]
async fn cookies_are_not_interchangeable() {
    let site = site(
        &[],
        |_| {},
        |r| {
            r.get("/set", |c: Context| async move {
                c.set_encrypted_cookie("plan", &"free", CookieOptions::new())?;
                c.set_signed_cookie("role", &"admin", CookieOptions::new().expires_in(1.hours()))?;
                c.set_signed_cookie("trial", &"over", CookieOptions::new().expires_in(-1.seconds()))?;
                c.set_cookie_value("city", "İstanbul; Şişli");
                Ok(Response::text(""))
            });
            r.get("/get", |c: Context| async move {
                c.json(&serde_json::json!({
                    "plan": c.encrypted_cookie::<String>("plan"),
                    "role": c.signed_cookie::<String>("role"),
                    "trial": c.signed_cookie::<String>("trial"),
                    "city": c.cookie("city"),
                }))
            });
        },
    )
    .await;
    let set = site.get("/set").await;
    let value = |name: &str| set.response.cookies.iter().find(|c| c.name == name).unwrap().value.clone();
    assert_eq!(
        site.get("/get").await.json::<serde_json::Value>(),
        serde_json::json!({"plan": "free", "role": "admin", "trial": null, "city": "İstanbul; Şişli"})
    );
    // The client puts values where they don't belong, or keeps them for too long.
    let swapped = format!("plan={}; role={}; trial={}", value("role"), value("plan"), value("trial"));
    let body: serde_json::Value = site.send("GET", "/get", &[("cookie", &swapped)]).await.json();
    assert_eq!(
        (&body["plan"], &body["role"], &body["trial"]),
        (&serde_json::Value::Null, &serde_json::Value::Null, &serde_json::Value::Null)
    );
}

#[tokio::test]
async fn redirects_stay_on_the_site() {
    let site = site(
        &[],
        |_| {},
        |r| {
            r.get("/to", |c: Context| async move { Ok(c.redirect_to(c.param("url").unwrap_or_default())) });
            r.get("/checked", |c: Context| async move {
                let url = c.param("url").unwrap_or_default();
                Ok(c.redirect_to(c.url_from(&url).unwrap_or("/home")))
            });
            r.get("/back", |c: Context| async move { Ok(c.redirect_back("/home")) });
            r.get("/away", |_c: Context| async { Ok(Response::redirect("https://noirlang.tr")) });
            r.redirect("/old/*path", "/:path");
        },
    )
    .await;
    for (url, location) in [("/posts?page=2", "/posts?page=2"), ("http://localhost/a", "http://localhost/a"), ("/a\r\nb", "/a%0D%0Ab")] {
        assert_eq!(site.get(&format!("/to?url={}", encode(url))).await.assert_status(302).header("location"), Some(location));
    }
    assert_eq!(site.get(&format!("/to?url={}", encode("/\\evil.com"))).await.header("location"), Some("/%5Cevil.com"), "a path");
    for url in ["https://evil.com", "//evil.com", "https:evil.com", "javascript:alert(1)"] {
        site.get(&format!("/to?url={}", encode(url))).await.assert_status(400);
        site.get(&format!("/checked?url={}", encode(url))).await.assert_redirected_to("/home");
        site.send("GET", "/back", &[("referer", url)]).await.assert_redirected_to("/home");
    }
    site.send("GET", "/back", &[("referer", "http://localhost/posts/1")]).await.assert_redirected_to("/posts/1");
    site.get("/away").await.assert_redirected_to("https://noirlang.tr");
    assert_eq!(site.get("/old//evil.com").await.assert_status(301).header("location"), Some("/evil.com"));
}

fn encode(text: &str) -> String {
    form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

/// Notes in a header what ran, in order.
fn note(c: &Context, what: &str) {
    let all = c.local::<Vec<String>>().unwrap_or_default();
    c.set_local([all, vec![what.to_string()]].concat());
}

struct Outer;
impl Controller for Outer {
    fn layout() -> Layout {
        Layout::Named("outer")
    }
    async fn before_action(c: &mut Context) -> noolara::Result<()> {
        note(c, "outer before");
        if c.param("stop").is_some() { Err(Error::halt(Response::text("stopped"))) } else { Ok(()) }
    }
    async fn around_action(c: Context, action: Next) -> noolara::Result<Response> {
        note(&c, "outer around");
        action(c).await
    }
    async fn after_action(c: &Context, response: Response) -> noolara::Result<Response> {
        note(c, "outer after");
        Ok(response.with_header("x-ran", c.local::<Vec<String>>().unwrap_or_default().join(", ")))
    }
    async fn rescue_from(_c: &Context, error: Error) -> noolara::Result<Response> {
        Ok(Response::text(format!("outer rescued: {error}")).with_status(error.status()))
    }
}

struct Inner;
impl Controller for Inner {
    async fn before_action(c: &mut Context) -> noolara::Result<()> {
        note(c, "inner before");
        c.params_mut().insert("added", "by a filter");
        Ok(())
    }
    async fn after_action(c: &Context, response: Response) -> noolara::Result<Response> {
        note(c, "inner after");
        Ok(response)
    }
    async fn rescue_from(_c: &Context, error: Error) -> noolara::Result<Response> {
        match error {
            Error::RecordNotFound(what) => Ok(Response::text(format!("inner rescued: {what}")).with_status(404)),
            other => Err(other),
        }
    }
}
impl Resource for Inner {
    async fn index(c: Context) -> noolara::Result<Response> {
        c.render("inner/index", context! { added => c.param("added") })
    }
    async fn show(c: Context) -> noolara::Result<Response> {
        match c.param("id").as_deref() {
            Some("halt") => Err(Error::halt(Response::text("halted"))),
            Some("missing") => Err(Error::RecordNotFound("it".into())),
            _ => Err(Error::Forbidden),
        }
    }
}

#[tokio::test]
async fn controllers_around_controllers() {
    let files = [("app/views/layouts/outer.html", "<outer>{{ content }}</outer>"), ("app/views/inner/index.html", "{{ added }}")];
    let site = site_with(
        &files,
        |_| {},
        |app| {
            let app = app.middleware(|c: Context, next: Next| async move {
                let mut response = next(c).await?;
                response.set_header("x-middleware", "yes");
                Ok(response)
            });
            app.routes(|r| {
                r.controller::<Outer>(|r| {
                    r.resources::<Inner>("inner");
                });
            })
        },
    )
    .await;
    let index = site.get("/inner").await.assert_ok();
    assert_eq!(index.body, "<outer>by a filter</outer>");
    index.assert_header("x-ran", "outer before, outer around, inner before, inner after, outer after").assert_header("x-middleware", "yes");

    let stopped = site.get("/inner?stop=1").await.assert_ok().assert_contains("stopped");
    assert_eq!(stopped.header("x-ran"), None, "a filter that halts ends everything");
    let halted = site.get("/inner/halt").await.assert_ok().assert_contains("halted");
    halted.assert_header("x-ran", "outer before, outer around, inner before, inner after, outer after");
    site.get("/inner/missing").await.assert_status(404).assert_contains("inner rescued: it");
    site.get("/inner/1").await.assert_status(403).assert_contains("outer rescued: Forbidden");
}

struct NewsController;
impl Controller for NewsController {
    fn controller_name() -> String {
        "admin/posts".into()
    }
}
impl NewsController {
    async fn show(c: Context) -> noolara::Result<Response> {
        Ok(Response::json(&c.params().to_value()))
    }
}

#[tokio::test]
async fn json_that_leaves_out_what_it_is_about() {
    let routes = |r: &mut Router| {
        r.controller::<NewsController>(|r| {
            r.put("/posts/:id", NewsController::show);
        });
        r.put("/other/:id", |c: Context| async move { Ok(Response::json(&c.params().to_value())) });
    };
    let site = site(&[], |_| {}, routes).await;
    let put = async |path: &str, kind: &str, body: &str| {
        let request = Request::new("PUT", path).with_header("content-type", kind).with_body(body.to_string());
        site.request(request).await.assert_ok().json::<Json>()
    };
    let json = "application/json; charset=utf-8";
    let title = json!({ "title": "Hi", "id": 9 });
    assert_eq!(put("/posts/1?a=b", json, &title.to_string()).await, json!({ "a": "b", "title": "Hi", "id": "1", "post": title }));
    let api = put("/posts/1", "application/vnd.api+json", &title.to_string()).await;
    assert_eq!(api["post"], title);

    // Only if it's missing, and in JSON that has something to say.
    for (path, kind, body, params) in [
        ("/posts/1", json, r#"{"post": {"title": "Hi"}}"#, json!({ "post": { "title": "Hi" }, "id": "1" })),
        ("/posts/1", json, r#"{"post": null, "a": 1}"#, json!({ "post": null, "a": 1, "id": "1" })),
        ("/posts/1?post=x", json, r#"{"a": 1}"#, json!({ "post": "x", "a": 1, "id": "1" })),
        ("/posts/1", json, "{}", json!({ "id": "1" })),
        ("/posts/1", json, "[1]", json!({ "_json": [1], "id": "1" })),
        ("/posts/1", json, r#"{"_method": "put"}"#, json!({ "_method": "put", "id": "1" })),
        ("/posts/1", "application/x-www-form-urlencoded", "a=1", json!({ "a": "1", "id": "1" })),
        ("/other/1", json, r#"{"a": 1}"#, json!({ "a": 1, "id": "1" })),
    ] {
        assert_eq!(put(path, kind, body).await, params, "{path} {body}");
    }
}

#[tokio::test]
async fn middleware_sees_everything() {
    let site = site_with(
        &[],
        |_| {},
        |app| {
            app.middleware(|c: Context, next: Next| async move {
                if c.path() == "/maintenance" {
                    return Ok(Response::text("back soon").with_status(503));
                }
                c.add_header("x-seen", c.path().to_string());
                next(c).await
            })
            .routes(|r| {
                r.root(hello);
            })
        },
    )
    .await;
    site.get("/").await.assert_ok().assert_header("x-seen", "/");
    site.get("/maintenance").await.assert_status(503);
    site.get("/nothing").await.assert_status(404);
}

#[tokio::test]
async fn formats() {
    let files = [
        ("app/views/posts/index.html", "html"),
        ("app/views/posts/index.csv", "a,b"),
        ("app/views/posts/create.turbo_stream", "<turbo-stream></turbo-stream>"),
        ("app/views/layouts/application.html", "<l>{{ content }}</l>"),
    ];
    let site = site(
        &files,
        |_| {},
        |r| {
            r.get("/posts", |c: Context| async move { c.render("posts/index", ()) });
            r.post("/posts", |c: Context| async move {
                c.respond_to().turbo_stream(|| c.render_turbo_stream("posts/create", ())).html(|| Ok(c.redirect_to("/posts"))).finish()
            });
        },
    )
    .await;
    assert_eq!(site.get("/posts").await.assert_ok().body, "<l>html</l>");
    let csv = site.get("/posts.csv").await.assert_ok();
    assert_eq!((csv.body.as_str(), csv.response.content_type()), ("a,b", Some("text/csv; charset=utf-8")));
    let unknown = site.get("/posts.json").await.assert_status(406);
    assert_eq!(unknown.json::<serde_json::Value>()["message"], "posts/index is not available as json, only as html, csv");
    site.send("GET", "/posts", &[("accept", "image/png, */*;q=0.1")]).await.assert_ok().assert_contains("html");

    // What Turbo sends with forms, and what browsers do without it.
    let turbo = "text/vnd.turbo-stream.html, text/html, application/xhtml+xml";
    let stream = site.send("POST", "/posts", &[("accept", turbo)]).await.assert_ok().assert_header("vary", "Accept");
    assert_eq!(stream.response.content_type(), Some("text/vnd.turbo-stream.html; charset=utf-8"));
    site.send("POST", "/posts", &[("accept", "text/html,*/*;q=0.8")]).await.assert_status(303);
    site.send("POST", "/posts", &[("accept", "application/json")]).await.assert_status(406);
}

#[tokio::test]
async fn streams_and_downloads() {
    let site = site(
        &[("storage/rapor.pdf", "%PDF-1.7")],
        |_| {},
        |r| {
            r.get("/events", |_c: Context| async {
                Ok(Response::events(futures_util::stream::iter([Event::new("one"), Event::new("two").name("last")])))
            });
            r.get("/report", |c: Context| async move { Ok(c.send_file("storage/rapor.pdf").await?.download_as("Şubat raporu.pdf")) });
            r.get("/lost", |c: Context| async move { c.send_file("storage/lost.pdf").await });
        },
    )
    .await;
    let events = site.get("/events").await.assert_ok();
    assert_eq!(events.body, "data: one\n\nevent: last\ndata: two\n\n");
    events.assert_header("cache-control", "no-store").assert_header("content-type", "text/event-stream");
    let report = site.get("/report").await.assert_ok().assert_contains("%PDF").assert_header("content-type", "application/pdf");
    assert!(report.header("content-disposition").unwrap().ends_with("filename*=UTF-8''%C5%9Eubat%20raporu.pdf"));
    site.get("/lost").await.assert_status(404).assert_not_contains("lost.pdf");
}

#[tokio::test]
async fn limits() {
    let site = site(
        &[],
        |_| {},
        |r| {
            r.get("/search", |c: Context| async move {
                c.rate_limit(2, 1.minutes()).await?;
                Ok(Response::text("found"))
            });
        },
    )
    .await;
    site.get("/search").await.assert_ok();
    site.get("/search").await.assert_ok();
    let limited = site.get("/search").await.assert_status(429);
    let wait: u64 = limited.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=60).contains(&wait), "{wait}");
    let many = (0..5000).map(|n| format!("a{n}=1")).collect::<Vec<_>>().join("&");
    site.get(&format!("/search?{many}")).await.assert_status(400);
}

#[tokio::test]
async fn headers() {
    let configure = |config: &mut Config| {
        config.security.content_security_policy = Some("script-src 'self' 'nonce-{nonce}'".into());
        config.security.headers = [("X-Frame-Options", ""), ("Permissions-Policy", "camera=()")].map(|(k, v)| (k.into(), v.into())).into();
    };
    let site = site(&[("app/views/page.html", "<script nonce=\"{{ csp_nonce() }}\"></script>")], configure, |r| {
        r.get("/page", |c: Context| async move { c.render("page", ()) });
        r.get("/embed", |c: Context| async move {
            c.add_header("content-security-policy", "frame-ancestors *");
            c.add_header("referrer-policy", "");
            Ok(Response::text("x"))
        });
    })
    .await;
    let page = site.get("/page").await.assert_ok();
    let nonce = page.body.split('"').nth(1).unwrap();
    assert_eq!(nonce.len(), 32);
    assert_eq!(page.header("content-security-policy"), Some(format!("script-src 'self' 'nonce-{nonce}'").as_str()));
    assert_eq!((page.header("x-frame-options"), page.header("permissions-policy")), (None, Some("camera=()")));
    assert_eq!(page.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(page.header("x-request-id").unwrap().len(), 32);
    let embed = site.send("GET", "/embed", &[("x-request-id", "from-the-proxy-1")]).await;
    assert_eq!((embed.header("content-security-policy"), embed.header("referrer-policy")), (Some("frame-ancestors *"), None));
    assert_eq!(embed.header("x-request-id"), Some("from-the-proxy-1"));
}

/// A model that sends mail knows the app without being handed it.
#[derive(Model, Debug, Clone, Default, Serialize)]
struct Signup {
    id: Id,
    email: String,
}

impl Model for Signup {
    async fn after_create_commit(&self, _db: &Db) -> noolara::Result<()> {
        let app = App::current()?;
        let subject = app.i18n().t(&noolara::i18n::locale(), "welcome", &[]);
        Mail::new().to(&self.email).subject(subject).text("Hi").deliver_now().await
    }
}

#[tokio::test]
async fn the_current_app() {
    let locales = [("config/locales/en.yml", "en:\n  welcome: Welcome"), ("config/locales/tr.yml", "tr:\n  welcome: Hoş geldiniz")];
    let database = |config: &mut Config| config.database.url = "sqlite::memory:".into();
    let site = site_with(&locales, database, |app| {
        app.routes(|r| {
            r.post("/signups", |c: Context| async move {
                let signup = Signup { email: c.param("email").unwrap_or_default(), ..Default::default() };
                noolara::i18n::with_locale("tr", async { Signup::create(c.db()?, signup).await.map(|_| ()) }).await?;
                let inside = noolara::i18n::with_locale("tr", async { c.t("welcome") }).await;
                Ok(Response::text(format!("{inside}, {}", c.t("welcome"))))
            });
        })
    })
    .await;
    let db = site.app().db().unwrap();
    db.execute_batch("CREATE TABLE signups (id INTEGER PRIMARY KEY, email TEXT)").await.unwrap();
    let response = site.post_form("/signups", &[("email", "ada@example.com")]).await.assert_ok();
    assert_eq!(response.body, "Hoş geldiniz, Welcome");
    let mail = &site.app().mailer().deliveries()[0];
    assert_eq!((mail.subject.as_str(), mail.to.as_slice()), ("Hoş geldiniz", &["ada@example.com".to_string()][..]));

    // In tests it's the one of the client, but other threads and tasks are on their own.
    Signup::create(db, Signup { email: "bob@example.com".into(), ..Default::default() }).await.unwrap();
    assert_eq!(site.app().mailer().deliveries()[1].to, ["bob@example.com"]);
    assert!(std::thread::spawn(|| App::current().is_err()).join().unwrap());
    let app = site.app().clone();
    let task = tokio::spawn(app.scope(async { App::current().map(|app| app.config().env) }));
    assert_eq!(task.await.unwrap().unwrap(), Environment::Test);
}
