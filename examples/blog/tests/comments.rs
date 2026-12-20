use blog::models::Comment;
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
    let comment = Comment::create(db, Comment::default()).await;
    // Adjust the default record so it passes validations, then extend this test.
    if let Ok(comment) = comment {
        let id = comment.id.unwrap();
        client.get(&format!("/comments/{id}")).await.assert_ok();
        client.delete(&format!("/comments/{id}")).await.assert_redirected_to("/comments");
    }
}
