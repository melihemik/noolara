use noolara::prelude::*;
use noolara::testing::TestClient;

#[tokio::test]
async fn home_page_and_health_check() {
    let config = Config::test(std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let client = TestClient::build(blog::application_with(config)).await.unwrap();
    client.get("/").await.assert_ok().assert_contains("noolara");
    client.get("/up").await.assert_ok();
}
