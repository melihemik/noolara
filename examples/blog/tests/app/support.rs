//! What tests have in common.

use noolara::prelude::*;
use noolara::testing::TestClient;

/// Someone who isn't signed in, and the records of `tests/fixtures`.
pub async fn visitor() -> TestClient {
    let config = Config::test(env!("CARGO_MANIFEST_DIR")).unwrap();
    TestClient::build(blog::application(config)).await.unwrap()
}

/// Sign in as one of the users.
pub async fn sign_in(client: &TestClient, name: &str) {
    let form = [("email_address", &*format!("{name}@example.com")), ("password", "password")];
    client.post_form("/session", &form).await.assert_redirect();
}

/// Someone who is signed in.
pub async fn signed_in(name: &str) -> TestClient {
    let client = visitor().await;
    sign_in(&client, name).await;
    client
}
