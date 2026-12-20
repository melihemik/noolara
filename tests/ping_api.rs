//! The original ping endpoints keep working (see `examples/ping_api.rs`).

#[path = "../examples/ping_api.rs"]
#[allow(dead_code)]
mod ping_api;

use noolara::prelude::*;
use noolara::testing::TestClient;

#[tokio::test]
async fn ping_endpoints() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/ping_api");
    let client = TestClient::build(ping_api::application(&root, Environment::Test).unwrap()).await.unwrap();
    let body: serde_json::Value = client.get("/api/ping").await.assert_ok().json();
    assert_eq!(body["status"], "ok");
    client.get("/ra").await.assert_ok().assert_contains("ra is watching");
    client.request(Request::new("GET", "/api/ping").with_header("host", "evil.example")).await.assert_status(403);
}
