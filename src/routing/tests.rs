use super::*;
use crate::controller::{Controller, Resource};
use crate::error::Error;

struct Posts;
impl Controller for Posts {}
impl Resource for Posts {}
struct Comments;
impl Controller for Comments {}
impl Resource for Comments {}
struct Profile;
impl Controller for Profile {}
impl Resource for Profile {}

async fn page(_c: Context) -> Result<Response> {
    Ok(Response::text("x"))
}

fn draw(f: impl FnOnce(&mut Router)) -> RouteTable {
    let mut r = Router::new();
    f(&mut r);
    r.build().unwrap()
}

fn table() -> RouteTable {
    draw(|r| {
        r.root(page);
        r.get("/about", page);
        r.get("/files/*path", page).name("file");
        r.get("/users/:id", page).name("user").constraint("id", r"^\d+$");
        r.resources::<Posts>("posts").nested(|r| {
            r.resources::<Comments>("comments").only(&["index", "create", "destroy"]);
            r.member(|m| {
                m.post("publish", page);
                m.get("preview", page).name("look_at");
            });
            r.collection(|c| {
                c.get("search", page);
            });
        });
        r.resource::<Profile>("profile");
        r.namespace("admin", |r| {
            r.root(page);
            r.resources::<Posts>("posts").only(&["index"]);
        });
        r.scope("/api/v1", |r| {
            r.get("/status", page).name("api_status");
        });
    })
}

fn path(table: &RouteTable, name: &str, args: &[&str]) -> String {
    table.path(name, &args.iter().map(|a| a.to_string()).collect::<Vec<_>>()).unwrap_or_else(|e| e.to_string())
}

fn named(table: &RouteTable, name: &str, args: &[&str], named: &[(&str, &str)], defaults: &[(&str, &str)]) -> String {
    let pairs = |pairs: &[(&str, &str)]| pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    let args = PathArgs { positional: args.iter().map(|a| a.to_string()).collect(), named: pairs(named), defaults: pairs(defaults) };
    table.build_path(name, &args).unwrap_or_else(|e| e.to_string())
}

/// `controller#action` and the parameters.
fn recognize(table: &RouteTable, method: &str, url: &str) -> String {
    let host = |request: Request| match url.split_once("://") {
        Some((_, rest)) => {
            let host = rest.split('/').next().unwrap().to_string();
            Request { path: rest[host.len()..].to_string(), ..request.with_header("host", host) }
        }
        None => request,
    };
    match table.recognize(&host(Request::new(method, url))) {
        Some(found) => {
            let params: Vec<String> = found.params.iter().map(|(k, v)| format!(" {k}={v}")).collect();
            format!("{}#{}{}", found.route.controller, found.route.action, params.concat())
        }
        None => "nothing".into(),
    }
}

#[test]
fn names_and_paths() {
    let t = table();
    let names = [
        "about",
        "admin_posts",
        "admin_root",
        "api_status",
        "edit_post",
        "edit_profile",
        "file",
        "look_at_post",
        "new_post",
        "new_profile",
        "post",
        "post_comment",
        "post_comments",
        "posts",
        "profile",
        "publish_post",
        "root",
        "search_posts",
        "user",
    ];
    assert_eq!(t.names(), names);
    assert_eq!(path(&t, "root", &[]), "/");
    assert_eq!(path(&t, "post", &["5"]), "/posts/5");
    assert_eq!(path(&t, "post_comments", &["5"]), "/posts/5/comments");
    assert_eq!(path(&t, "post_comment", &["5", "9"]), "/posts/5/comments/9");
    assert_eq!(path(&t, "publish_post", &["5"]), "/posts/5/publish");
    assert_eq!(path(&t, "search_posts", &[]), "/posts/search");
    assert_eq!(path(&t, "admin_posts", &[]), "/admin/posts");
    assert_eq!(path(&t, "post", &["1", "json"]), "/posts/1.json");
    assert_eq!(path(&t, "file", &["a b/ç"]), "/files/a%20b/%C3%A7");
    assert_eq!(path(&t, "post", &[]), "post_path: `id` is missing");
    assert_eq!(path(&t, "post", &[""]), "post_path: `id` is missing");
    assert_eq!(path(&t, "post", &["1", "json", "x"]), "post_path takes 1 arguments, not 3");
    assert_eq!(path(&t, "nothing", &[]), "undefined route helper `nothing_path`");
    assert_eq!(named(&t, "post", &["1"], &[("page", "2"), ("format", "pdf"), ("anchor", "end")], &[]), "/posts/1.pdf?page=2#end");
    assert_eq!(named(&t, "post_comment", &["9"], &[("post_id", "5"), ("q", "a b")], &[]), "/posts/5/comments/9?q=a+b");
}

#[test]
fn recognition() {
    let t = table();
    assert_eq!(recognize(&t, "GET", "/posts/new"), "posts#new");
    assert_eq!(recognize(&t, "GET", "/posts/42"), "posts#show id=42");
    assert_eq!(recognize(&t, "HEAD", "/posts/42.json"), "posts#show id=42 format=json");
    assert_eq!(recognize(&t, "DELETE", "/posts/1/comments/2"), "comments#destroy post_id=1 id=2");
    assert_eq!(recognize(&t, "GET", "/posts/1/comments/2"), "nothing", "show was excluded");
    assert_eq!(recognize(&t, "GET", "/files/a/b/c.txt"), "tests#page path=a/b/c.txt");
    assert_eq!(recognize(&t, "GET", "/users/abc"), "nothing");
    assert_eq!(recognize(&t, "GET", "/users/12"), "tests#page id=12");
    assert_eq!(recognize(&t, "POST", "/posts/3/publish"), "posts#page id=3");
    assert_eq!(t.allowed_methods(&Request::new("GET", "/posts/1")), ["GET", "HEAD", "PUT", "PATCH", "DELETE"]);
    let listing = t.describe();
    assert!(listing.starts_with("       Prefix Verb   URI Pattern                  Controller#Action\n"), "{listing}");
    assert!(listing.contains("         user GET    /users/:id                   tests#page {id: /\\d+/}\n"), "{listing}");
}

#[test]
fn optional_segments() {
    let t = draw(|r| {
        r.scope_with(ScopeOptions::default().path("(/:locale)").constraint("locale", "en|tr"), |r| {
            r.root(page);
            r.resources::<Posts>("posts").only(&["index", "show"]);
        });
        r.get("/archive(/:year(/:month))", page).name("archive");
        r.match_via(&["get", "post"], "/search", page).default_param("q", "all");
    });
    assert_eq!(recognize(&t, "GET", "/"), "tests#page");
    assert_eq!(recognize(&t, "GET", "/tr"), "tests#page locale=tr");
    assert_eq!(recognize(&t, "GET", "/tr/posts/5"), "posts#show locale=tr id=5");
    assert_eq!(recognize(&t, "GET", "/posts/5"), "posts#show id=5");
    assert_eq!(recognize(&t, "GET", "/de/posts"), "nothing");
    assert_eq!(recognize(&t, "POST", "/search"), "tests#page q=all");
    assert_eq!(path(&t, "post", &["5"]), "/posts/5");
    assert_eq!(path(&t, "post", &["tr", "5"]), "/tr/posts/5");
    assert_eq!(named(&t, "post", &["5"], &[], &[("locale", "tr")]), "/tr/posts/5");
    assert_eq!(named(&t, "post", &["5"], &[("locale", "en")], &[("locale", "tr")]), "/en/posts/5");
    assert_eq!(named(&t, "root", &[], &[], &[("locale", "tr")]), "/tr");
    assert_eq!(path(&t, "archive", &[]), "/archive");
    assert_eq!(path(&t, "archive", &["2026"]), "/archive/2026");
    assert_eq!(path(&t, "archive", &["2026", "12"]), "/archive/2026/12");
}

#[test]
fn hosts_and_conditions() {
    let t = draw(|r| {
        r.scope_with(ScopeOptions::default().subdomain("api").path("/v1").name("api").default_param("format", "json"), |r| {
            r.get("/status", page).to("api#status");
        });
        r.get("/", page).host("admin.example.com").to("admin#home");
        r.get("/", page).when(|request| request.header("x-beta").is_some()).to("beta#home");
        r.root(page).to("pages#home");
    });
    assert_eq!(recognize(&t, "GET", "http://api.example.com/v1/status"), "api#status format=json");
    assert_eq!(recognize(&t, "GET", "http://www.example.com/v1/status"), "nothing");
    assert_eq!(recognize(&t, "GET", "http://ADMIN.example.com:3000/"), "admin#home");
    assert_eq!(recognize(&t, "GET", "http://example.com/"), "pages#home");
    let beta = Request::new("GET", "/").with_header("x-beta", "1");
    assert_eq!(t.recognize(&beta).unwrap().route.controller, "beta");
    assert_eq!(path(&t, "api_status", &[]), "/v1/status");
    assert!(t.describe().contains("api#status {subdomain: api}"));
}

#[test]
fn resources_in_other_languages_and_places() {
    let t = draw(|r| {
        r.resources::<Posts>("yazılar").name("yazilar").singular("yazi").param("slug").nested(|r| {
            r.resources::<Comments>("yorumlar").only(&["index"]).singular("yorum");
        });
        r.resources::<Posts>("news").only(&["index", "show"]);
        r.resources::<Posts>("photos").shallow().constraint("id", r"\d+").nested(|r| {
            r.resources::<Comments>("comments").nested(|r| {
                r.resources::<Profile>("likes").only(&["index", "destroy"]);
            });
        });
        r.resources::<Posts>("albums").only(&["index"]).nested(|r| {
            r.resources::<Comments>("tracks").only(&["index", "show"]).shallow();
        });
    });
    assert_eq!(path(&t, "yazi", &["ilk-yazı"]), "/yaz%C4%B1lar/ilk-yaz%C4%B1");
    assert_eq!(path(&t, "yazi_yorumlar", &["x"]), "/yaz%C4%B1lar/x/yorumlar");
    assert_eq!(recognize(&t, "GET", "/yaz%C4%B1lar/x/yorumlar"), "comments#index yazi_slug=x");
    assert_eq!((path(&t, "news_index", &[]), path(&t, "news", &["1"])), ("/news".into(), "/news/1".into()));

    assert_eq!(path(&t, "photo_comments", &["1"]), "/photos/1/comments");
    assert_eq!(path(&t, "new_photo_comment", &["1"]), "/photos/1/comments/new");
    assert_eq!(path(&t, "comment", &["2"]), "/comments/2");
    assert_eq!(path(&t, "edit_comment", &["2"]), "/comments/2/edit");
    assert_eq!(path(&t, "comment_likes", &["2"]), "/comments/2/likes");
    assert_eq!(path(&t, "like", &["3"]), "/likes/3");
    assert_eq!(recognize(&t, "GET", "/photos/x/comments"), "nothing", "the constraint is for `photo_id` too");
    assert_eq!((path(&t, "album_tracks", &["1"]), path(&t, "track", &["2"])), ("/albums/1/tracks".into(), "/tracks/2".into()));
}

#[test]
fn mistakes_are_collected() {
    let mut r = Router::new();
    r.get("/a", page).name("a");
    r.get("/b", page).name("a");
    r.get("/c(/d", page);
    r.get("/e/:id", page).constraint("id", "(");
    r.get("/f", page).constraint("id", "x");
    r.member(|_| {});
    let error = r.build().err().unwrap().to_string();
    for part in ["two routes are named `a`", "GET /c(/d: `(` without `)`", "GET /e/:id: ", "GET /f: there is no `:id`", "`member` is only"]
    {
        assert!(error.contains(part), "{part} in {error}");
    }
    assert!(matches!(table().path("post", &[]), Err(Error::Message(_))));
}

/// The actions of applications are in modules like these.
mod controllers {
    use super::*;

    pub mod pages_controller {
        use super::*;

        pub struct PagesController;
        impl Controller for PagesController {}
        impl Resource for PagesController {
            async fn index(_c: Context) -> Result<Response> {
                Ok(Response::text("index"))
            }
        }
        impl PagesController {
            pub async fn home(_c: Context) -> Result<Response> {
                Ok(Response::text("home"))
            }
        }
    }

    pub mod admin {
        pub mod stats {
            use super::super::*;
            pub async fn index(_c: Context) -> Result<Response> {
                Ok(Response::text("stats"))
            }
        }
    }
}

#[test]
fn actions_belong_to_their_controllers() {
    use controllers::pages_controller::PagesController;
    let table = draw(|r| {
        r.controller::<Posts>(|r| {
            r.controller::<PagesController>(|r| {
                r.root(PagesController::home);
                r.get("/index", PagesController::index);
                r.get("/other", page);
                r.get("/closure", |_c: Context| async { Ok(Response::text("")) });
            });
            r.get("/stats", controllers::admin::stats::index);
        });
        r.get("/alone", |_c: Context| async { Ok(Response::text("")) });
    });
    let actions = [
        ("/", "pages#home"),
        ("/index", "pages#index"),
        ("/other", "pages#page"),
        ("/closure", "pages#closure"),
        ("/stats", "admin/stats#index"),
    ];
    for (url, action) in actions {
        assert_eq!(recognize(&table, "GET", url).split(' ').next(), Some(action), "{url}");
    }
    assert!(recognize(&table, "GET", "/alone").starts_with("-#alone"));

    let mut r = Router::new();
    r.controller::<Posts>(|r| {
        r.scope("/x", |r| {
            r.get("/home", PagesController::home);
            r.root(PagesController::index);
        });
    });
    let error = r.build().map(|_| ()).unwrap_err().to_string();
    for action in ["/x/home: PagesController::home", "/x: PagesController::index"] {
        assert!(error.contains(&format!("{action} has to be inside of `r.controller::<PagesController>(")), "{error}");
    }
}
