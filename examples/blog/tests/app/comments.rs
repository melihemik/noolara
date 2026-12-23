use crate::support::{sign_in, signed_in};
use blog::models::{Comment, Post};
use noolara::prelude::*;

#[tokio::test]
async fn commenting() {
    let client = signed_in("ada").await;
    let post: Post = client.fixture("compiler").await;
    let path = format!("/posts/{}/comments", post.to_param());
    client.post_form(&path, &[("comment[body]", " ")]).await.assert_status(422);
    // Like Turbo does, which changes the page instead of loading it again.
    client.default_header("accept", "text/vnd.turbo-stream.html, text/html");
    let page = client.post_form(&path, &[("comment[body]", "Impossible!")]).await.assert_ok();
    let (comment, form) = page.body.split_once("target=\"new_comment\"").unwrap();
    assert!(comment.contains("Impossible!") && form.contains("</textarea>") && !form.contains("Impossible!"), "{form}");

    let comment = post.comments().sole(client.db()).await.unwrap();
    let post = Post::find(client.db(), post.id.unwrap()).await.unwrap();
    assert_eq!((comment.body.as_str(), post.comments_count), ("Impossible!", 1));

    // Those who have the page open see it, and its author gets a mail.
    let broadcasts = client.app().cable().broadcasts(&post);
    assert!(broadcasts[0].as_str().unwrap().contains(r#"<turbo-stream action="append" target="comments">"#), "{broadcasts:?}");
    client.app().jobs().perform_enqueued().await.unwrap();
    let mails = client.app().mailer().deliveries();
    assert_eq!((mails.len(), &*mails[0].subject), (1, "Ada has commented on “The first compiler”"));
    assert!(mails[0].to == ["grace@example.com"] && mails[0].body_text().contains("Impossible!"));
}

#[tokio::test]
async fn taking_comments_back() {
    let client = signed_in("grace").await;
    let (post, praise): (Post, Comment) = (client.fixture("engine").await, client.fixture("praise").await);
    let path = format!("/posts/{}/comments", post.to_param());
    client.post_form(&path, &[("comment[body]", "And one more thing")]).await.assert_redirect();
    let second = post.comments().last(client.db()).await.unwrap().unwrap();
    client.delete(&format!("{path}/{}", praise.id)).await.assert_redirect();

    // Ada may delete what is below her post, but nothing elsewhere.
    let ada = client.new_session();
    sign_in(&ada, "ada").await;
    ada.delete(&format!("{path}/{}", second.id)).await.assert_redirect();
    assert_eq!(Comment::count(client.db()).await.unwrap(), 0);

    let compiler: Post = client.fixture("compiler").await;
    let path = format!("/posts/{}/comments", compiler.to_param());
    client.post_form(&path, &[("comment[body]", "My own post")]).await.assert_redirect();
    let own = compiler.comments().sole(client.db()).await.unwrap();
    ada.delete(&format!("{path}/{}", own.id)).await.assert_status(403);
}
