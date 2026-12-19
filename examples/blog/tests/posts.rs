use blog::models::Post;
use noolara::prelude::*;
use noolara::testing::TestClient;

async fn client() -> TestClient {
    let config = Config::test(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    TestClient::build(blog::application_with(config)).await.unwrap()
}

#[tokio::test]
async fn reading_posts_is_public() {
    let client = client().await;
    client.get("/posts").await.assert_ok().assert_contains("No posts yet.");
    let db = client.app().db().unwrap();
    let post = Post::create(db, Post { title: "Hello".into(), ..Default::default() }).await.unwrap();
    let id = post.id.unwrap();
    client.get(&format!("/posts/{id}")).await.assert_ok().assert_contains("Hello");
    let json: serde_json::Value = client.get(&format!("/posts/{id}.json")).await.assert_ok().json();
    assert_eq!(json["title"], "Hello");
    // Destroying needs a signed-in user.
    client.delete(&format!("/posts/{id}")).await.assert_redirected_to("/session/new");
}

#[tokio::test]
async fn signing_in_is_required_to_write() {
    let client = client().await;
    client.get("/posts/new").await.assert_redirected_to("/session/new");

    // Sign up, then create a post through the form.
    let token = client.csrf_token("/registration/new").await.unwrap();
    client
        .post_form(
            "/registration",
            &[
                ("authenticity_token", &token),
                ("user[email_address]", "ada@example.com"),
                ("user[password]", "lovelace1"),
                ("user[password_confirmation]", "lovelace1"),
            ],
        )
        .await
        .assert_redirected_to("/");
    let token = client.csrf_token("/posts/new").await.unwrap();
    client.post_form("/posts", &[("authenticity_token", &token), ("post[title]", "")]).await.assert_status(422);
    let res = client
        .post_form("/posts", &[("authenticity_token", &token), ("post[title]", "First"), ("post[body]", "Hi")])
        .await
        .assert_redirect();
    client.follow_redirect(&res).await.assert_ok().assert_contains("Post was successfully created.").assert_contains("No comments yet.");
}
