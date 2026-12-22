use blog::models::{Comment, Post};
use noolara::prelude::*;
use noolara::testing::TestClient;

async fn client() -> TestClient {
    let config = Config::test(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    TestClient::build(blog::application_with(config)).await.unwrap()
}

#[tokio::test]
async fn comments_crud() {
    let client = client().await;
    client.get("/comments").await.assert_ok();
    client.get("/comments/new").await.assert_ok();
    let db = client.app().db().unwrap();
    let post = Post::create(db, Post { title: "Hello".into(), ..Default::default() }).await.unwrap();
    let error = Comment::create(db, Comment::default()).await.unwrap_err();
    assert_eq!(error.validation_errors().unwrap().full_messages(), ["Post must exist"]);

    let form = [("comment[post_id]", post.id.to_string()), ("comment[author]", "Ada".into()), ("comment[body]", "Nice".into())];
    let form: Vec<(&str, &str)> = form.iter().map(|(name, value)| (*name, value.as_str())).collect();
    let created = client.post_form("/comments", &form).await.assert_redirect();
    client.follow_redirect(&created).await.assert_ok().assert_contains("Nice");
    let comment = post.comments().first(db).await.unwrap().unwrap();
    client.delete(&format!("/comments/{}", comment.id)).await.assert_redirected_to("/comments");
    assert_eq!(post.comments().count(db).await.unwrap(), 0);
}
