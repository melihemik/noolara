use crate::support::visitor;
use noolara::prelude::*;

#[tokio::test]
async fn old_browsers_are_told_to_upgrade() {
    let visitor = visitor().await;
    visitor.default_header("user-agent", "Mozilla/5.0 (X11; Linux x86_64; rv:115.0) Gecko/20100101 Firefox/115.0");
    visitor.get("/").await.assert_status(406).assert_contains("Your browser is not supported.");
    visitor.get("/up").await.assert_ok();
}

#[tokio::test]
async fn the_blog_can_be_installed() {
    let visitor = visitor().await;
    visitor.get("/").await.assert_ok().assert_select("head link[rel=manifest][href='/manifest.json']", 1);
    let manifest: serde_json::Value = visitor.get("/manifest.json").await.assert_ok().json();
    assert_eq!((&manifest["name"], &manifest["start_url"]), (&json!("Noolara Blog"), &json!("/")));
    visitor.get("/service-worker.js").await.assert_ok();
}
