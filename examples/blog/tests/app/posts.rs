use crate::support::{sign_in, signed_in, visitor};
use blog::models::{Post, Tag};
use noolara::http::UploadedFile;
use noolara::prelude::*;

#[tokio::test]
async fn reading() {
    let client = visitor().await;
    let home = client.get("/").await.assert_select("#posts h2", ["The first compiler", "Notes on the Engine"]);
    home.assert_select(".tags a", ["#hardware", "#history", "#software"]);
    let found = client.get("/posts?tag=software").await.assert_select("#posts h2", ["The first compiler"]);
    found.assert_select("h1", "#software 1 post");
    client.get("/posts?q=ALGEBRA").await.assert_select("#posts h2", ["Notes on the Engine"]);
    client.get("/posts?q=%25").await.assert_select("#posts article", 0).assert_select("main p", "There is nothing here yet.");

    let post: Post = client.fixture("engine").await;
    let path = format!("/posts/{}-notes-on-the-engine", post.id);
    assert_eq!(post.to_param(), path.trim_start_matches("/posts/"));
    client.get(&path).await.assert_contains("It weaves <em>algebraic</em> patterns.").assert_contains("Remarkable!");
    let draft: Post = client.fixture("draft").await;
    client.get(&format!("/posts/{}", draft.to_param())).await.assert_status(404);

    let json: serde_json::Value = client.get(&format!("{path}.json")).await.assert_ok().json();
    assert_eq!((&json["author"], &json["tags"], &json["comments_count"]), (&json!("Ada"), &json!(["hardware", "history"]), &json!(1)));
    assert_eq!(json["body"], "<div>It weaves <em>algebraic</em> patterns.</div>");
    client.get("/posts.json").await.assert_ok().assert_not_contains("example.com");
    // Turbo asks like this for the page that comes after a form.
    client.default_header("accept", "text/vnd.turbo-stream.html, text/html");
    client.get("/posts").await.assert_ok().assert_contains("The first compiler");

    let feed = client.get("/posts.atom").await.assert_ok().assert_contains("<title>The first compiler</title>");
    feed.assert_contains("&lt;em&gt;algebraic&lt;/em&gt;");
}

#[tokio::test]
async fn writing() {
    let client = visitor().await;
    client.get("/posts/new").await.assert_redirected_to("/session/new");
    sign_in(&client, "ada").await;
    client.get("/posts/new").await.assert_ok();

    let form = [("post[title]", ""), ("post[body]", "Text"), ("post[tag_names]", "")];
    client.post_form("/posts", &form).await.assert_status(422).assert_contains("Title can&#39;t be blank");

    let text = "<h1>Hello</h1><div onclick=\"evil()\">I'm <strong>Ada</strong></div>";
    let form = [("post[title]", "  Hello,  world "), ("post[body]", text), ("post[tag_names]", "Rust, history, rust,")];
    let created = client.post_form("/posts", &form).await;
    let post = Post::query().includes("tags").last(client.db()).await.unwrap().unwrap();
    created.assert_redirected_to(&format!("/posts/{}-hello-world", post.id));
    assert_eq!(post.tags.get().unwrap().iter().map(|tag| &tag.name).collect::<Vec<_>>(), ["history", "rust"]);
    assert_eq!(Tag::count(client.db()).await.unwrap(), 4);
    let page = client.get(&format!("/posts/{}", post.id)).await;
    page.assert_contains("<h1>Hello</h1><div>I&#39;m <strong>Ada</strong></div>").assert_not_contains("evil");
    client.get("/posts?q=i%27m+ada").await.assert_contains("1 post");

    // It's a draft, so others don't see it.
    client.get("/").await.assert_select("#posts article:has(.byline strong) h2", ["Hello, world", "Not finished yet"]);
    client.new_session().get("/").await.assert_select("#posts h2", 2).assert_not_contains("Hello, world");
}

#[tokio::test]
async fn changing() {
    let client = signed_in("ada").await;
    let post: Post = client.fixture("engine").await;
    let path = format!("/posts/{}", post.to_param());
    client.get(&format!("{path}/edit")).await.assert_ok().assert_contains("hardware, history");

    let picture = UploadedFile::new("cover.webp", "image/webp", include_bytes!("../../app/assets/images/cover-1.webp").to_vec());
    let form = [("post[tag_names]", "history")];
    client.multipart("PATCH", &path, &form, &[("post[cover]", picture)]).await.assert_redirected_to(&path);
    let post = Post::query().includes("tags, cover").find(client.db(), post.id.unwrap()).await.unwrap();
    assert_eq!((post.tags.get().unwrap().len(), &*post.cover.required().unwrap().filename), (1, "cover.webp"));
    let text = UploadedFile::new("cover.txt", "text/plain", "text");
    client.multipart("PATCH", &path, &form, &[("post[cover]", text)]).await.assert_status(422);

    client.delete(&path).await.assert_redirected_to("/posts");
    client.get(&path).await.assert_status(404);

    // The posts of others aren't there for her.
    let other: Post = client.fixture("compiler").await;
    client.get(&format!("/posts/{}/edit", other.to_param())).await.assert_status(404);
    client.delete(&format!("/posts/{}", other.to_param())).await.assert_status(404);
}

#[tokio::test]
async fn times_are_those_of_the_reader() {
    let client = signed_in("ada").await;
    client.set_cookie("time_zone", "America/New_York");
    client.travel_to("2026-12-24T10:00:00Z".parse().unwrap());
    client.get("/posts/new").await.assert_contains("Time zone: America/New_York");
    let form = [("post[title]", "Soon"), ("post[body]", "Text"), ("post[published_at]", "2026-12-24T05:30")];
    client.post_form("/posts", &form).await.assert_redirect();

    let post = Post::last(client.db()).await.unwrap().unwrap();
    let path = format!("/posts/{}", post.to_param());
    client.get(&format!("{path}/edit")).await.assert_select("input[type=datetime-local][value='2026-12-24T05:30']", 1);
    let reader = client.new_session();
    reader.get(&path).await.assert_status(404);
    client.travel(30.minutes());
    reader.get(&path).await.assert_contains("December 24, 2026 13:30");
}
