use crate::support::{sign_in, signed_in};
use blog::models::Post;
use noolara::prelude::*;

/// Two people read the same post, and see what the other one does.
#[tokio::test]
async fn talking() {
    let client = signed_in("ada").await;
    let other = client.new_session();
    sign_in(&other, "grace").await;
    let (ada, grace) = (client.browser().await, other.browser().await);

    let post: Post = client.fixture("engine").await;
    let path = format!("/posts/{}", post.to_param());
    ada.visit(&path).await;
    ada.assert_text("Reading right now: 1").await;
    grace.visit(&path).await;
    ada.assert_text("Reading right now: 2").await;
    // It's Ada's post, and the only comment is by Grace.
    ada.click_on("Edit").await;
    ada.go_back().await;
    grace.assert_no_text("Edit").await;
    let words = "#comments .comment > p:not(.byline)";
    for page in [&ada, &grace] {
        page.assert_texts(words, &["Remarkable!"]).await;
        page.within("#comments").assert_text("✕").await;
    }

    grace.fill_in("Your comment", "I am here <b>now</b>").await;
    grace.click_on("Send").await;
    grace.assert_field("Your comment", "").await;
    for page in [&ada, &grace] {
        page.assert_texts(words, &["Remarkable!", "I am here <b>now</b>"]).await;
    }

    ada.within(".comment").with_text("I am here").click_on("✕").await;
    for page in [&ada, &grace] {
        page.assert_texts(words, &["Remarkable!"]).await;
    }
}
