use crate::support::signed_in;
use blog::models::{Comment, Post};
use noolara::prelude::*;
use noolara::testing::TestClient;

/// Ada comments on a post of Grace. Where would the answer go?
async fn address(client: &TestClient) -> String {
    let post: Post = client.fixture("compiler").await;
    let path = format!("/posts/{}/comments", post.to_param());
    client.post_form(&path, &[("comment[body]", "Impossible!")]).await.assert_redirect();
    client.app().jobs().perform_enqueued().await.unwrap();
    let mail = client.app().mailer().deliveries().remove(0);
    client.app().mailer().clear_deliveries();
    assert!(mail.body_text().contains("Answer this mail"), "{}", mail.body_text());
    mail.reply_to.unwrap()
}

fn answer(to: &str, text: &str) -> Mail {
    Mail::new().from("Grace <grace@home.example>").to(to).subject("Re: Ada has commented").text(text)
}

#[tokio::test]
async fn answers_become_comments() {
    let client = signed_in("ada").await;
    let address = address(&client).await;
    let text = "See for yourself.\n\nOn Sat, Dec 26, 2026 at 10:00 AM Blog <hello@example.com> wrote:\n\n> Impossible!\n";
    // Some programs change the letters.
    assert!(client.receive_mail(answer(&address.to_uppercase(), text)).await.unwrap().is_delivered());

    let post: Post = client.fixture("compiler").await;
    let comment = post.comments().last(client.db()).await.unwrap().unwrap();
    assert_eq!((comment.body.as_str(), comment.user_id), ("See for yourself.", post.user_id));
    client.get(&format!("/posts/{}", post.to_param())).await.assert_contains("See for yourself.");
}

#[tokio::test]
async fn answers_that_are_none() {
    let client = signed_in("ada").await;
    let address = address(&client).await;
    let count = Comment::count(client.db()).await.unwrap();
    let mut mails = vec![answer(&address, "I'm on holiday").header("Auto-Submitted", "auto-replied")];
    mails.push(answer("replies+guess@example.com", "Hi"));
    for mail in mails {
        assert!(client.receive_mail(mail).await.unwrap().is_bounced());
    }
    client.app().jobs().perform_enqueued().await.unwrap();
    assert_eq!(client.app().mailer().deliveries().len(), 0);

    // Whoever has written something gets to know what is wrong with it.
    assert!(client.receive_mail(answer(&address, &"No! ".repeat(1000))).await.unwrap().is_bounced());
    client.app().jobs().perform_enqueued().await.unwrap();
    let mail = client.app().mailer().deliveries().remove(0);
    assert_eq!((mail.to.join(", ").as_str(), mail.subject.as_str()), ("Grace <grace@home.example>", "Your comment could not be published"));
    assert!(mail.body_text().contains("Comment is too long"), "{}", mail.body_text());
    assert_eq!(Comment::count(client.db()).await.unwrap(), count);
}
