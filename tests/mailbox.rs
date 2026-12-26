//! Incoming mails: which mailbox gets them, what becomes of them, and how they arrive.

mod support;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use hmac::{Hmac, Mac};
use noolara::config::{Config, Environment};
use noolara::jobs::EnqueuedJob;
use noolara::mailbox::{InboundEmail, IncinerationJob, Ingress, RoutingJob, Status, when};
use noolara::prelude::*;
use noolara::storage::Memory;
use noolara::support::time::now;
use noolara::testing::{TestClient, TestResponse};
use sha1::Sha1;
use sha2::Sha256;
use std::sync::Arc;

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Post {
    id: Id,
    title: String,
    token: String,
    body: HasRichText,
}
impl Model for Post {}

#[derive(Model, Debug, Clone, Default, Serialize, PartialEq)]
struct Comment {
    id: Id,
    #[validates(presence)]
    author: String,
    body: String,
}
impl Model for Comment {}

struct CreateTables;
impl Migration for CreateTables {
    fn version(&self) -> &'static str {
        "20260101000000"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("posts", |t| {
            t.string("title").not_null();
            t.string("token").not_null();
        });
        s.create_table("comments", |t| {
            t.string("author").not_null();
            t.text("body").not_null();
        });
    }
}

/// Answers to a post, if its token is right.
struct RepliesMailbox;
impl Mailbox for RepliesMailbox {
    async fn process(mail: IncomingMail) -> Result<()> {
        let post = Post::find_by(mail.db()?, "token", mail.param("token")).await?;
        let post = post.ok_or_else(|| mail.bounce_with(Mail::new().subject("Which one?").text("There is no such post.")))?;
        let author = format!("{} on {}", mail.from().address, post.title);
        Comment::create(mail.db()?, Comment { author, body: mail.text().into(), ..Default::default() }).await?;
        Ok(())
    }
}

/// Mails with pictures and files become posts.
struct PostsMailbox;
impl Mailbox for PostsMailbox {
    async fn process(mail: IncomingMail) -> Result<()> {
        let mut post = Post { title: mail.subject().into(), ..Default::default() };
        post.body.set(mail.rich_text().await?);
        post.save(mail.db()?).await
    }
}

/// Says what it has got, and doesn't always succeed.
struct NotesMailbox;
impl Mailbox for NotesMailbox {
    async fn process(mail: IncomingMail) -> Result<()> {
        // What it does doesn't depend on who has called it.
        let comment = Comment { author: App::current()?.config().app_name.clone(), body: mail.subject().into(), ..Default::default() };
        Comment::create(mail.db()?, comment).await?;
        match mail.subject() {
            "error" => Err(Error::msg("no")),
            "panic" => panic!("oh"),
            "bounce" => Err(mail.bounce()),
            "bad answer" => Err(mail.bounce_with(Mail::new().to("nobody").text("x"))),
            "answer" => mail.answer().text("Thanks").deliver_later().await,
            "bounce with an answer" => Err(mail.bounce_with(mail.answer().text("No, thanks"))),
            _ => Ok(()),
        }
    }
}

/// Those that nobody else wants.
struct RestMailbox;
impl Mailbox for RestMailbox {
    async fn process(mail: IncomingMail) -> Result<()> {
        assert!(mail.params().is_empty());
        Ok(())
    }
}

/// `test` is the name of the database.
async fn client(test: &str, change: impl FnOnce(Application) -> Application) -> TestClient {
    let mut config = Config::defaults(Environment::Test);
    config.app_name = "Blog".into();
    let application = Application::with_config(config)
        .database(support::database(&format!("mailbox_{test}")).await)
        .storage_service("local", Memory::default())
        .migrations(vec![Box::new(CreateTables)])
        .mailbox::<RepliesMailbox>("reply+:token@example.com")
        .mailbox::<PostsMailbox>(["post@example.com", "posts@example.com"])
        .mailbox::<NotesMailbox>("notes");
    TestClient::build(change(application)).await.unwrap()
}

fn mail(to: &str, subject: &str) -> Mail {
    Mail::new().from("Ada <ada@example.org>").to(to).subject(subject).text("I agree!")
}

async fn comments(client: &TestClient) -> Vec<String> {
    let comments = Comment::query().order("id").all(client.db()).await.unwrap();
    comments.iter().map(|comment| format!("{}: {}", comment.author, comment.body)).collect()
}

async fn post(client: &TestClient) -> Post {
    Post::create(client.db(), Post { title: "First".into(), token: "k3m9".into(), ..Default::default() }).await.unwrap()
}

#[tokio::test]
async fn mails_become_comments() {
    let client = client("comments", |app| app).await;
    post(&client).await;
    let received = client.receive_mail(mail("reply+k3m9@example.com", "Re: First")).await.unwrap();
    assert_eq!((received.status, received.mailbox.as_deref()), (Status::Delivered, Some("RepliesMailbox")));
    assert!(received.is_delivered() && !received.is_bounced());
    assert_eq!(comments(&client).await, ["ada@example.org on First: I agree!"]);
    assert!(client.app().mailer().deliveries().is_empty());

    let stored = InboundEmail::find(client.db(), received.id.required().unwrap()).await.unwrap();
    assert_eq!((stored.status, stored.message_checksum.len()), (Status::Delivered, 64));
    let message = stored.message(client.db()).await.unwrap();
    assert_eq!((message.subject(), message.message_id()), ("Re: First", Some(stored.message_id.as_str())));
    assert!(stored.source(client.db()).await.unwrap().starts_with(b"Date: "));
}

#[tokio::test]
async fn mails_that_a_mailbox_does_not_want() {
    let client = client("bounces", |app| app).await;
    let mailer = client.app().mailer();
    let received = client.receive_mail(mail("reply+nope@example.com", "Hi").header("References", "<1@x> <2@x>")).await.unwrap();
    assert!(received.is_bounced());
    client.app().jobs().perform_enqueued().await.unwrap();
    let [answer] = &mailer.deliveries()[..] else { panic!("there should be one answer") };
    assert_eq!((answer.to.as_slice(), answer.subject.as_str()), (&["Ada <ada@example.org>".to_string()][..], "Which one?"));
    let header = |name: &str| answer.headers.iter().find(|(header, _)| header == name).map(|(_, value)| value.clone()).unwrap();
    let id = format!("<{}>", received.message_id);
    assert_eq!((header("In-Reply-To"), header("References")), (id.clone(), format!("<1@x> <2@x> {id}")));
    assert_eq!(header("Auto-Submitted"), "auto-replied");

    // Two programs that answer each other would never stop.
    mailer.clear_deliveries();
    let automatic = mail("reply+nope@example.com", "I'm not here").header("Auto-Submitted", "auto-replied");
    assert!(client.receive_mail(automatic).await.unwrap().is_bounced());
    // Without an answer it's a secret.
    assert!(client.receive_mail(mail("notes@example.com", "bounce")).await.unwrap().is_bounced());
    assert_eq!(comments(&client).await, ["Blog: bounce"], "what was done before stays");
    // There is no mailbox.
    let lost = client.receive_mail(mail("nobody@example.com", "Hello?")).await.unwrap();
    assert_eq!((lost.status, lost.mailbox), (Status::Bounced, None));
    client.app().jobs().perform_enqueued().await.unwrap();
    assert!(mailer.deliveries().is_empty());
}

#[tokio::test]
async fn mailboxes_that_fail() {
    let client = client("failures", |app| app).await;
    let status = async || InboundEmail::query().order("id DESC").first(client.db()).await.unwrap().unwrap().status;
    for (subject, message) in [
        ("error", "NotesMailbox failed: no"),
        ("panic", "NotesMailbox failed: panicked: oh"),
        ("bad answer", "NotesMailbox failed: The mail can't be delivered: "),
    ] {
        let error = client.receive_mail(mail("notes@example.com", subject)).await.unwrap_err();
        assert!(matches!(&error, Error::Mailbox(name, _) if name == "NotesMailbox"), "{error:?}");
        assert!(error.to_string().starts_with(message), "{error}");
        assert_eq!(status().await, Status::Failed, "{subject}");
    }
    let mut fails = InboundEmail::query().first(client.db()).await.unwrap().unwrap();
    assert!(client.app().mailboxes().route(&mut fails).await.is_err());
    assert_eq!(comments(&client).await.len(), 4, "it can be tried again");
}

#[tokio::test]
async fn answers() {
    let client = client("answers", |app| app).await;
    client.receive_mail(mail("notes@example.com", "answer")).await.unwrap();
    client.app().jobs().perform_enqueued().await.unwrap();
    let answer = client.app().mailer().deliveries().remove(0);
    assert_eq!((answer.to.join(", ").as_str(), answer.subject.as_str()), ("Ada <ada@example.org>", "Re: answer"));

    client.app().mailer().clear_deliveries();
    client.receive_mail(mail("notes@example.com", "bounce with an answer")).await.unwrap();
    client.app().jobs().perform_enqueued().await.unwrap();
    let answer = client.app().mailer().deliveries().remove(0);
    let headers: Vec<&str> = answer.headers.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!((answer.subject.as_str(), headers), ("Re: bounce with an answer", vec!["In-Reply-To", "References", "Auto-Submitted"]));
}

/// Nothing that somebody writes into a mail makes the database refuse it.
#[tokio::test]
async fn mails_from_people_with_bad_intentions() {
    let client = client("odd", |app| app).await;
    let long = "x".repeat(3000);
    for (source, id) in [
        ("Message-ID: <a\0b\u{1}c@x>\nSubject: A\0B\nFrom: A\0 <a\0@x>\nTo: notes@x\n\nx\0y", "abc@x"),
        (&format!("Message-ID: <{long}>\nSubject: {long}\nTo: notes@x\n\n"), &long[..255]),
        ("Message-ID: <\u{1f600}é@x>\nSubject: \u{1f600}\nTo: notes@x\n\n", "\u{1f600}é@x"),
        ("Message-ID: <>\nTo: notes@x\nContent-Type: text/html; charset=utf-16le\n\n&#0;&#xD800;\0", ""),
        ("Message-ID: ' OR 1=1 --\nTo: \"%_\\\"@x, reply+%@example.com, notes@x\n\n", "'"),
    ] {
        let known = client.receive_mail(source).await.unwrap_or_else(|error| panic!("{source:?}: {error}"));
        assert_eq!(known.message_id, id, "{source:?}");
        let mail = known.message(client.db()).await.unwrap();
        assert!(![mail.text(), mail.html(), mail.subject()].iter().any(|text| text.contains('\0')), "{source:?}");
        assert_eq!(client.app().mailboxes().receive(source).await.unwrap().id, known.id, "{source:?} is known");
    }
}

#[tokio::test]
async fn which_mailbox_gets_a_mail() {
    let client = client("routes", |app| {
        let app = app.mailbox::<RestMailbox>(when(|mail| mail.attachments().iter().any(|file| file.filename.ends_with(".pdf"))));
        app.mailbox::<RepliesMailbox>("late").mailbox::<RestMailbox>("*")
    })
    .await;
    let mailbox = async |source: &str| client.receive_mail(source).await.unwrap().mailbox.unwrap();
    // The first one that is right.
    assert_eq!(mailbox("To: x@example.com, NOTES@Example.org\nCc: post@example.com\n\n").await, "PostsMailbox");
    assert_eq!(mailbox("To: x@example.com, NOTES@Example.org\n\n").await, "NotesMailbox");
    // This mail was sent to both, and this is what the second one gets.
    let sent = "To: notes@example.com, post@example.com\nSubject: Hi\n\nHi";
    assert_eq!(mailbox(&format!("X-Original-To: notes@example.com\n{sent}")).await, "NotesMailbox");
    assert_eq!(mailbox(&format!("Delivered-To: post@example.com\n{sent}")).await, "PostsMailbox");
    // There is no mailbox for the address that it was sent on to.
    assert_eq!(mailbox(&format!("X-Original-To: app@inbound.example.com\n{sent}")).await, "PostsMailbox");
    // The order counts for functions as well.
    let pdf = "Content-Disposition: attachment; filename=a.pdf\nSubject: Bill\n\nx";
    assert_eq!(mailbox(&format!("X-Original-To: late@example.com\n{pdf}")).await, "RestMailbox");
    assert_eq!(mailbox(&format!("X-Original-To: notes@example.com\n{pdf}")).await, "NotesMailbox");
    assert_eq!(mailbox("\n").await, "RestMailbox");
}

#[tokio::test]
async fn the_same_mail_is_taken_once() {
    let client = client("twice", |app| app).await;
    let mailboxes = client.app().mailboxes();
    let source = "Message-ID: <1@example.org>\nTo: notes@example.com\nSubject: Once\n\nHi";
    let first = mailboxes.receive(source).await.unwrap();
    assert_eq!((first.message_id.as_str(), first.status), ("1@example.org", Status::Pending));
    assert_eq!(mailboxes.receive(source.as_bytes().to_vec()).await.unwrap().id, first.id);
    // Anybody can write this id into another mail.
    assert_ne!(mailboxes.receive(source.replace("Once", "Twice")).await.unwrap().id, first.id);
    // Without an id it's the content that counts.
    let nameless = mailboxes.receive("To: notes@example.com\n\nHi").await.unwrap();
    assert_eq!(nameless.message_id, "");
    assert_eq!(mailboxes.receive("To: notes@example.com\n\nHi").await.unwrap().id, nameless.id);
    let jobs: Vec<RoutingJob> = client.app().jobs().enqueued_of();
    assert_eq!(jobs.iter().map(|job| Some(job.mail_id)).collect::<Vec<_>>(), [*first.id, first.id.map(|id| id + 1), *nameless.id]);

    client.app().jobs().perform_enqueued().await.unwrap();
    assert_eq!(comments(&client).await, ["Blog: Once", "Blog: Twice", "Blog: "]);
    // The process has ended before it could say that the job is done.
    client.app().jobs().perform_now(jobs[0].clone()).await.unwrap();
    assert_eq!(comments(&client).await.len(), 3);
    client.app().jobs().perform_now(RoutingJob { mail_id: 999 }).await.unwrap();
}

#[tokio::test]
async fn many_at_the_same_time() {
    let client = client("races", |app| app).await;
    let mails = client.app().mailboxes();
    let received = futures_util::future::join_all((0..8).map(|_| mails.receive("Message-ID: <1@x>\nTo: notes@example.com\n\nHi"))).await;
    let ids: std::collections::BTreeSet<_> = received.into_iter().map(|mail| *mail.unwrap().id).collect();
    assert_eq!((ids.len(), InboundEmail::query().count(client.db()).await.unwrap()), (1, 1));
    assert_eq!(client.app().jobs().enqueued_of::<RoutingJob>().len(), 1);
}

#[tokio::test]
async fn jobs_do_not_repeat_what_a_mailbox_has_done() {
    let client = client("retries", |app| app).await;
    let (jobs, mailboxes) = (client.app().jobs(), client.app().mailboxes());
    mailboxes.receive(mail("notes@example.com", "error")).await.unwrap();
    assert_eq!(jobs.perform_enqueued().await.unwrap_err().to_string(), "NotesMailbox failed: no");
    let later = |error: Error| <RoutingJob as Job>::after_failure(&error, 1) == noolara::jobs::Retry::Never;
    assert!(later(Error::Mailbox("X".into(), Error::msg("no").into())));
    assert!(!later(Error::NotConnected("it".into())), "the mailbox hasn't seen the mail yet");
}

#[tokio::test]
async fn formatting_pictures_and_files() {
    let client = client("rich_text", |app| app).await;
    let png = BASE64.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==").unwrap();
    let html = "<h1>News</h1><p>Look: <img src=\"cid:cat.png\" onerror=\"alert(1)\"> <script>alert(2)</script></p>";
    let message = mail("post@example.com", "Cats").html(html).attach_inline("cat.png", png.clone()).attach("notes.txt", "meow");
    assert!(client.receive_mail(message).await.unwrap().is_delivered());
    let post = Post::query().includes("body").last(client.db()).await.unwrap().unwrap();
    let body = post.body.get().unwrap();
    assert_eq!((post.title.as_str(), body.to_plain_text().as_str()), ("Cats", "News\n\nLook: [cat.png]\n\n[notes.txt]"));
    let files: Vec<Blob> = Blob::query().order("id").all(client.db()).await.unwrap();
    assert_eq!(files.iter().map(|file| file.filename.as_str()).collect::<Vec<_>>(), ["message.eml", "cat.png", "notes.txt"]);
    assert_eq!(files.iter().map(|file| file.content_type.as_str()).collect::<Vec<_>>(), ["message/rfc822", "image/png", "text/plain"]);
    assert_eq!(client.app().storage().download(&files[1]).await.unwrap(), png);

    client.receive_mail(mail("post@example.com", "Text")).await.unwrap();
    let post = Post::query().includes("body").last(client.db()).await.unwrap().unwrap();
    assert_eq!(post.body.get().unwrap().source(), "<div>I agree!</div>");
}

#[tokio::test]
async fn old_mails_are_deleted() {
    let client = client("incineration", |app| app).await;
    let count = async || InboundEmail::query().count(client.db()).await.unwrap();
    client.receive_mail(mail("notes@example.com", "done")).await.unwrap();
    client.receive_mail(mail("nobody@example.com", "bounced")).await.unwrap();
    client.receive_mail(mail("notes@example.com", "error")).await.unwrap_err();
    client.app().mailboxes().receive(mail("notes@example.com", "waits")).await.unwrap();
    client.app().jobs().clear_enqueued();
    client.travel(29.days());
    client.receive_mail(mail("notes@example.com", "new")).await.unwrap();
    client.app().jobs().perform_now(IncinerationJob {}).await.unwrap();
    assert_eq!(count().await, 5);
    client.travel(2.days());
    client.app().jobs().perform_now(IncinerationJob {}).await.unwrap();
    let left: Vec<Status> = InboundEmail::query().order("id").pluck(client.db(), "status").await.unwrap();
    assert_eq!(left, [Status::Pending, Status::Delivered], "those that wait aren't deleted");
    client.app().jobs().perform_enqueued().await.ok();
    assert_eq!(Blob::query().count(client.db()).await.unwrap(), 2, "their files are gone, too");
}

#[tokio::test]
async fn events() {
    let client = client("events", |app| app).await;
    let work = async {
        client.receive_mail(mail("notes@example.com", "fine")).await.unwrap();
        client.receive_mail(mail("notes@example.com", "error")).await.unwrap_err();
        client.receive_mail(mail("nobody@example.com", "lost")).await.unwrap();
    };
    let ((), events) = client.capture_events("process.mailbox", work).await;
    let told: Vec<_> = events.iter().map(|event| (event.payload.to_string(), event.error.as_deref())).collect();
    let payload = |id: i64, status: &str| json!({ "id": id, "mailbox": "NotesMailbox", "status": status }).to_string();
    assert_eq!(told, [(payload(1, "delivered"), None), (payload(2, "failed"), Some("NotesMailbox failed: no"))]);
}

// ----- how they arrive -----

const SOURCE: &str = "From: ada@example.org\r\nTo: list@example.net\r\nSubject: H\u{e9}\r\n\r\nHi";

async fn receiver(test: &str, ingress: Ingress) -> TestClient {
    let configure = move |config: &mut Config| {
        config.mailbox.ingress = Some(ingress);
        config.mailbox.secret = "top secret".into();
        // Neither browsers nor forms are involved.
        config.security.csrf_protection = true;
    };
    client(test, move |app| app.configure(configure)).await
}

fn basic(password: &str) -> String {
    format!("Basic {}", BASE64.encode(format!("mail:{password}")))
}

/// What the app has got, with the first line of the source.
async fn received(client: &TestClient) -> Vec<(String, String)> {
    let mut mails = Vec::new();
    for mail in InboundEmail::query().order("id").all(client.db()).await.unwrap() {
        let source = mail.source(client.db()).await.unwrap();
        let first = String::from_utf8_lossy(&source).lines().next().unwrap_or_default().to_string();
        mails.push((first, mail.message(client.db()).await.unwrap().subject().to_string()));
    }
    let routed: Vec<EnqueuedJob> = client.app().jobs().enqueued();
    assert_eq!(routed.len(), mails.len(), "each of them has a job");
    mails
}

fn delivered(address: &str) -> (String, String) {
    (format!("X-Original-To: {address}"), "H\u{e9}".to_string())
}

#[tokio::test]
async fn from_a_mail_server() {
    let client = receiver("relay", Ingress::Relay).await;
    let send = async |password: &str, content_type: &str, body: &str| -> TestResponse {
        let request = Request::new("POST", "/noolara/mailbox/relay").with_header("content-type", content_type);
        client.request(request.with_header("authorization", basic(password)).with_body(body.to_string())).await
    };
    send("wrong", "message/rfc822", SOURCE).await.assert_status(401);
    send("", "message/rfc822", SOURCE).await.assert_status(401);
    send("top secret", "text/plain", SOURCE).await.assert_status(415);
    send("top secret", "message/rfc822", "").await.assert_status(422);
    assert_eq!(received(&client).await, []);
    send("top secret", "message/rfc822", SOURCE).await.assert_ok();
    send("top secret", "message/rfc822", SOURCE).await.assert_ok();
    assert_eq!(received(&client).await, [("From: ada@example.org".to_string(), "H\u{e9}".to_string())]);

    // Others aren't there, and neither are the pages.
    let request = Request::new("POST", "/noolara/mailbox/postmark").with_header("authorization", basic("top secret"));
    client.request(request.with_body("{}")).await.assert_status(404);
    client.get("/noolara/mailbox/relay").await.assert_status(404);
    client.get("/noolara/mailbox").await.assert_status(404);
}

#[tokio::test]
async fn from_postmark() {
    let client = receiver("postmark", Ingress::Postmark).await;
    let send = async |password: &str, body: noolara::serde_json::Value| {
        let request = Request::new("POST", "/noolara/mailbox/postmark").with_header("content-type", "application/json");
        client.request(request.with_header("authorization", basic(password)).with_body(body.to_string())).await
    };
    let body = json!({ "FromName": "Ada", "RawEmail": SOURCE, "OriginalRecipient": "notes@example.com" });
    send("wrong", body.clone()).await.assert_status(401);
    send("top secret", json!({ "TextBody": "Hi" })).await.assert_status(422).assert_contains("Include raw email content");
    send("top secret", json!([1])).await.assert_status(400);
    send("top secret", body).await.assert_ok();
    assert_eq!(received(&client).await, [delivered("notes@example.com")]);
    client.app().jobs().perform_enqueued().await.unwrap();
    assert_eq!(comments(&client).await, ["Blog: H\u{e9}"]);
}

#[tokio::test]
async fn from_sendgrid() {
    let client = receiver("sendgrid", Ingress::Sendgrid).await;
    client.default_header("authorization", &basic("top secret"));
    let part = |name: &str, content: &[u8]| {
        [format!("--X\r\ncontent-disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(), content, b"\r\n"].concat()
    };
    let send = async |parts: Vec<Vec<u8>>| {
        let request = Request::new("POST", "/noolara/mailbox/sendgrid").with_header("content-type", "multipart/form-data; boundary=X");
        client.request(request.with_body([parts.concat(), b"--X--\r\n".to_vec()].concat())).await
    };
    // Its bytes aren't valid UTF-8, as is usual for mails.
    let latin = SOURCE.replace('\u{e9}', "\u{1}").into_bytes().into_iter().map(|byte| if byte == 1 { 0xe9 } else { byte });
    let envelope = br#"{"to":["notes@example.com","x@example.com"],"from":"ada@example.org"}"#;
    send(vec![part("text", b"Hi")]).await.assert_status(422).assert_contains("raw, full MIME message");
    send(vec![part("email", &latin.collect::<Vec<_>>()), part("envelope", envelope)]).await.assert_ok();
    assert_eq!(received(&client).await, [delivered("notes@example.com")]);
    send(vec![part("email", SOURCE.as_bytes())]).await.assert_ok();
    assert_eq!(received(&client).await[1].0, "From: ada@example.org", "it can do without the envelope");
}

#[tokio::test]
async fn from_mailgun() {
    let client = receiver("mailgun", Ingress::Mailgun).await;
    let sign = |time: i64, key: &str| {
        let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).unwrap();
        mac.update(format!("{time}abc").as_bytes());
        hex::encode(mac.finalize().into_bytes())
    };
    let send = async |time: i64, signature: &str| {
        let time = time.to_string();
        let fields = [("recipient", "notes@example.com"), ("body-mime", SOURCE), ("token", "abc"), ("timestamp", &time)];
        client.post_form("/noolara/mailbox/mailgun/mime", &[&fields[..], &[("signature", signature)]].concat()).await
    };
    let time = now().timestamp();
    send(time, &sign(time, "wrong")).await.assert_status(401);
    send(time + 1, &sign(time, "top secret")).await.assert_status(401);
    send(time - 200, &sign(time - 200, "top secret")).await.assert_status(401);
    client.post_form("/noolara/mailbox/mailgun/mime", &[]).await.assert_status(401);
    assert_eq!(received(&client).await, []);
    send(time, &sign(time, "top secret")).await.assert_ok();
    assert_eq!(received(&client).await, [delivered("notes@example.com")]);
}

#[tokio::test]
async fn from_mandrill() {
    let client = receiver("mandrill", Ingress::Mandrill).await;
    let events = json!([
        { "event": "inbound", "msg": { "raw_msg": SOURCE, "email": "notes@example.com" } },
        { "event": "send", "msg": { "email": "x@example.com" } },
        { "event": "inbound", "msg": { "raw_msg": SOURCE, "email": "x@example.com" } },
    ]);
    let events = events.to_string();
    let send = async |key: &str| {
        let mut mac = Hmac::<Sha1>::new_from_slice(key.as_bytes()).unwrap();
        mac.update(format!("http://localhost/noolara/mailbox/mandrillmandrill_events{events}test1").as_bytes());
        let session = client.new_session();
        session.default_header("x-mandrill-signature", &BASE64.encode(mac.finalize().into_bytes()));
        session.post_form("/noolara/mailbox/mandrill", &[("test", "1"), ("mandrill_events", &events)]).await
    };
    client.head("/noolara/mailbox/mandrill").await.assert_ok();
    send("wrong").await.assert_status(401);
    send("top secret").await.assert_ok();
    assert_eq!(received(&client).await, [delivered("notes@example.com"), delivered("x@example.com")]);
}

#[tokio::test]
async fn settings_that_can_not_work() {
    let build = async |change: fn(&mut Config), rule: &str| {
        let app = Application::with_config(Config::defaults(Environment::Test)).configure(change);
        app.mailbox::<NotesMailbox>(rule).build().await.map(|_| ()).unwrap_err().to_string()
    };
    let problem = build(|config| config.mailbox.ingress = Some(Ingress::Postmark), "notes").await;
    assert!(problem.contains("mailbox.ingress needs mailbox.secret"), "{problem}");
    assert!(build(|config| config.database.url.clear(), "notes").await.contains("mailboxes need a database"));
    assert!(build(|config| config.mailbox.service = "amazon".into(), "notes").await.contains("amazon"));
    let problem = build(|_| {}, "a b@example.com").await;
    assert!(problem.contains("NotesMailbox: \"a b@example.com\" is no pattern for mail addresses"), "{problem}");

    let mut config = Config::defaults(Environment::Test);
    config.mailbox.secret = "top secret".into();
    assert!(!format!("{:?}", config.mailbox).contains("top secret"));
}

// ----- pages for developers -----

#[tokio::test]
async fn pages() {
    let with_pages = |config: &mut Config| {
        config.mailbox.pages = true;
        config.security.csrf_protection = true;
    };
    let client = client("pages", |app| app.configure(with_pages)).await;
    post(&client).await;
    let page = client.get("/noolara/mailbox").await.assert_ok().assert_contains("There are none yet.");
    page.assert_contains("<td>RepliesMailbox</td><td><code>reply+:token@example.com</code></td>");
    let token = client.csrf_token("/noolara/mailbox").await.unwrap();
    client.post_form("/noolara/mailbox", &[("source", SOURCE)]).await.assert_status(422);

    let fields = [("from", "ada@example.org"), ("to", "reply+k3m9@example.com"), ("subject", "<b>Hi</b>"), ("body", "I agree!")];
    let send = async |fields: &[(&str, &str)]| {
        client.post_form("/noolara/mailbox", &[fields, &[("authenticity_token", token.as_str())]].concat()).await
    };
    send(&fields).await.assert_redirected_to("/noolara/mailbox/1");
    assert_eq!(comments(&client).await, ["ada@example.org on First: I agree!"]);
    let page = client.get("/noolara/mailbox/1").await.assert_ok().assert_contains("<span class=\"status delivered\">");
    page.assert_contains("<dt>Subject</dt><dd>&lt;b&gt;Hi&lt;/b&gt;</dd>").assert_contains("<pre>I agree!</pre>");
    client.get("/noolara/mailbox/1?part=source").await.assert_contains("MIME-Version: 1.0");
    client.get("/noolara/mailbox/1?part=headers").await.assert_contains("To: reply+k3m9@example.com");
    client.get("/noolara/mailbox").await.assert_contains("<td>&lt;b&gt;Hi&lt;/b&gt;</td>").assert_contains("<td>RepliesMailbox</td>");

    // An error is shown next to the mail that has caused it.
    send(&[("to", "notes@example.com"), ("subject", "error")]).await.assert_redirected_to("/noolara/mailbox/2");
    client.get("/noolara/mailbox/2").await.assert_contains("role=\"alert\">NotesMailbox failed: no</p>").assert_contains("status failed");
    let page = send(&[("to", "not an address"), ("body", "Hi!")]).await.assert_status(422);
    page.assert_contains("role=\"alert\">The mail can&#39;t be delivered: ").assert_contains("name=\"body\">Hi!</textarea>");

    let html = "To: notes@example.com\nSubject: Page\nContent-Type: multipart/mixed; boundary=X\n\n--X\nContent-Type: text/html\n\n\
                <p onclick=\"x()\">Hi <img src=\"cid:a%40b\"><img src=\"https://example.com/spy.gif\"></p>\n--X\n\
                Content-Type: image/png; name=a.png\nContent-ID: <a@b>\n\nPNG\n--X--";
    send(&[("source", html)]).await.assert_redirected_to("/noolara/mailbox/3");
    client
        .get("/noolara/mailbox/3")
        .await
        .assert_contains("<iframe src=\"/noolara/mailbox/3?frame=1\"")
        .assert_contains("a.png</a> (3 Bytes)");
    let frame = client.get("/noolara/mailbox/3?frame=1").await.assert_contains("src=\"data:image/png;base64,UE5H\"");
    let policy = frame.header("content-security-policy").unwrap().to_string();
    assert!(policy.starts_with("default-src 'none'; img-src data:;") && policy.contains("sandbox allow-popups"), "{policy}");
    let file = client.get("/noolara/mailbox/3?attachment=0").await.assert_ok();
    assert!(file.header("content-disposition").unwrap().starts_with("attachment;"));
    client.get("/noolara/mailbox/3?attachment=1").await.assert_status(404);
    send(&[("source", html)]).await.assert_redirected_to("/noolara/mailbox/3");
    client.get("/noolara/mailbox/3").await.assert_contains("This mail has been here before");

    let token = [("authenticity_token", token.as_str())];
    client.post_form("/noolara/mailbox/1/route", &token).await.assert_redirected_to("/noolara/mailbox/1");
    assert_eq!(comments(&client).await.len(), 4);
    client.post_form("/noolara/mailbox/1/delete", &token).await.assert_redirected_to("/noolara/mailbox");
    client.get("/noolara/mailbox/1").await.assert_status(404);
    for path in ["/noolara/mailbox/x", "/noolara/mailboxes", "/noolara/mailbox/2/route"] {
        client.get(path).await.assert_status(404);
    }
}

#[tokio::test]
async fn with_files_from_the_form() {
    let client = client("form", |app| app.configure(|config| config.mailbox.pages = true)).await;
    let file = UploadedFile::new("notes.txt", "text/plain", "meow");
    let fields = [("to", "post@example.com"), ("subject", "Cats"), ("in_reply_to", "<1@x>"), ("body", "Look")];
    client.post_multipart("/noolara/mailbox", &fields, &[("files[]", file)]).await.assert_redirected_to("/noolara/mailbox/1");
    let mail = InboundEmail::query().first(client.db()).await.unwrap().unwrap().message(client.db()).await.unwrap();
    assert_eq!((mail.in_reply_to(), mail.attachments()[0].filename.as_str()), (&["1@x".to_string()][..], "notes.txt"));
    assert_eq!(mail.from().address, "from@example.com");
}

#[tokio::test]
async fn in_the_middle_of_a_transaction() {
    let client = client("transaction", |app| app).await;
    let app = Arc::new(client.app().clone());
    let outcome: Result<()> = client
        .db()
        .transaction(|_| async {
            app.mailboxes().receive(mail("notes@example.com", "x")).await?;
            Err(Error::msg("no"))
        })
        .await;
    assert_eq!(outcome.unwrap_err().to_string(), "no");
    assert_eq!(InboundEmail::query().count(client.db()).await.unwrap(), 0);
}
