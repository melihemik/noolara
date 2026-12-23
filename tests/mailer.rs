//! Mails: how they are made, and how they get to a server.

use noolara::config::{Config, Environment};
use noolara::mailer::{Attachment, DeliverMailJob, DeliveryMethod};
use noolara::prelude::*;
use noolara::testing::TestClient;
use std::path::Path;
use std::sync::{Arc, Mutex};

const FILES: [(&str, &str); 9] = [
    ("app/views/layouts/mailer.html", "<html><body>{{ content }}</body></html>"),
    ("app/views/user_mailer/welcome.html", "<h1>Hi {{ user.name }}!</h1>{{ link_to('Start', root_url()) }}"),
    ("app/views/user_mailer/welcome.text", "Hi {{ user.name }} & friends!\n{{ root_path() }}"),
    ("app/views/user_mailer/welcome.tr.text", "Merhaba {{ user.name }}!"),
    ("app/views/user_mailer/reminder.html", "{{ image_tag('logo.png') }}{{ image_tag('cid:logo.png') }}{{ link_to('Post', post) }}"),
    ("app/views/user_mailer/new_invoice.text", "{{ number }} of {{ app_name }}"),
    ("app/assets/images/logo.png", "png"),
    ("config/locales/en.yml", "en:\n  user_mailer:\n    welcome:\n      subject: \"Welcome, %{name}!\""),
    ("config/locales/tr.yml", "tr:\n  user_mailer:\n    welcome:\n      subject: \"Hoş geldin %{name}\""),
];

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Post {
    id: Id,
    title: String,
}

impl Model for Post {}

#[derive(Serialize)]
struct User {
    name: String,
}

fn ada() -> User {
    User { name: "Ada".into() }
}

fn welcome(user: &User) -> noolara::Result<Mail> {
    Ok(Mail::render("user_mailer/welcome", context! { user, name => user.name })?.to("ada@example.com"))
}

fn write(dir: &Path, name: &str, content: &str) {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// An app with the templates above. The directory must outlive it.
struct Site {
    app: App,
    client: TestClient,
    dir: tempfile::TempDir,
}

async fn site(configure: impl FnOnce(&mut Config), extend: impl FnOnce(Application) -> Application) -> Site {
    let dir = tempfile::tempdir().unwrap();
    FILES.iter().for_each(|(name, content)| write(dir.path(), name, content));
    let mut config = Config::load_from(dir.path(), Environment::Test).unwrap();
    config.app_name = "Shop".into();
    config.mailer.default_from = "Shop <shop@example.com>".into();
    config.mailer.default_url_host = "https://shop.example.com/".into();
    configure(&mut config);
    let app = extend(Application::with_config(config).routes(|r| {
        r.root(|_c: Context| async { Ok(Response::text("")) });
        r.get("/posts/:id", |_c: Context| async { Ok(Response::text("")) }).name("post");
    }));
    let app = app.build().await.unwrap();
    app.migrate().await.unwrap();
    Site { client: TestClient::new(app.clone()), app, dir }
}

#[tokio::test]
async fn templates() {
    let site = site(|_| (), |app| app).await;
    let app = &site.app;
    let mail = app.scope(async { welcome(&ada()) }).await.unwrap();
    assert_eq!(mail.subject, "Welcome, Ada!");
    assert_eq!(
        mail.html_body.as_deref(),
        Some("<html><body><h1>Hi Ada!</h1><a href=\"https://shop.example.com/\">Start</a></body></html>")
    );
    assert_eq!(mail.text_body.as_deref(), Some("Hi Ada & friends!\nhttps://shop.example.com/"), "without a layout");

    // In another language, and without a current app.
    let mail = app.scope(async { noolara::i18n::in_locale("tr", || welcome(&ada())) }).await.unwrap();
    assert_eq!((mail.subject.as_str(), mail.text_body.as_deref()), ("Hoş geldin Ada", Some("Merhaba Ada!")));
    let mail = app.mailer().compose("user_mailer/new_invoice", context! { number => 7 }).unwrap();
    assert_eq!((mail.subject.as_str(), mail.text_body.as_deref(), mail.html_body), ("New invoice", Some("7 of Shop"), None));
    let elsewhere = std::thread::spawn(|| Mail::render("user_mailer/welcome", ()).unwrap_err().to_string());
    assert!(elsewhere.join().unwrap().contains("no current app"));
    let error = app.mailer().compose("user_mailer/nothing", ()).unwrap_err().to_string();
    assert!(error.starts_with("Missing template user_mailer/nothing.html or user_mailer/nothing.text in "), "{error}");

    // Nothing in a mail is relative.
    let post = Post { id: 7.into(), title: "Hi".into() };
    let html = app.mailer().compose("user_mailer/reminder", context! { post }).unwrap().html_body.unwrap();
    assert!(html.contains("<img src=\"https://shop.example.com/assets/logo.png?v="), "{html}");
    assert!(html.contains("<img src=\"cid:logo.png\"><a href=\"https://shop.example.com/posts/7\">Post</a>"), "{html}");
}

#[tokio::test]
async fn now_and_later() {
    let site = site(|_| (), |app| app).await;
    let (app, db) = (&site.app, site.app.db().unwrap());
    let later = async {
        welcome(&ada())?.deliver_later().await?;
        welcome(&ada())?.deliver_in(5.minutes()).await?;
        app.jobs().queue("urgent").perform_later(DeliverMailJob::new(welcome(&ada())?)).await
    };
    app.scope(later).await.unwrap();
    let enqueued = app.jobs().enqueued();
    assert_eq!(enqueued.iter().map(|job| job.queue.as_str()).collect::<Vec<_>>(), ["mailers", "mailers", "urgent"]);
    assert_eq!(enqueued.iter().map(|job| job.run_at.is_some()).collect::<Vec<_>>(), [false, true, false]);
    assert!(app.mailer().deliveries().is_empty());
    app.jobs().perform_enqueued().await.unwrap();
    let mails = app.mailer().deliveries();
    assert_eq!((mails.len(), mails[0].from.as_str()), (3, "Shop <shop@example.com>"));
    app.mailer().clear_deliveries();

    // Mails of a transaction that is undone never leave.
    app.jobs().clear_enqueued();
    let undone = db.transaction(|_| async {
        app.mailer().deliver_later(Mail::new().to("ada@example.com")).await?;
        Err::<(), _>(Error::msg("undo"))
    });
    assert_eq!(undone.await.unwrap_err().to_string(), "undo");
    assert!(app.jobs().enqueued().is_empty());

    // Mistakes show at once, not in the job.
    for (mail, problem) in [
        (Mail::new().text("Hi"), "it has no recipients"),
        (Mail::new().to("ada"), "\"ada\" is no mail address"),
        (Mail::new().to("a@x.com").subject("a\nb"), "its subject has a line break"),
        (Mail::new().to("a@x.com").header("Subject", "x"), "Subject is no additional header, Mail has a field for it"),
    ] {
        let error = app.mailer().deliver_later(mail).await.unwrap_err().to_string();
        assert_eq!(error, format!("The mail can't be delivered: {problem}"));
    }
}

#[tokio::test]
async fn interceptors_and_observers() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let observed = seen.clone();
    let site = site(
        |_| (),
        |app| {
            app.intercept_mail(|mail| (mail.subject != "Spam").then_some(mail))
                .intercept_mail(|mail| Some(Mail { to: vec!["team@example.com".into()], ..mail }.header("X-To", "somebody")))
                .observe_mail(move |mail| observed.lock().unwrap().push(mail.subject.clone()))
        },
    )
    .await;
    let mailer = site.app.mailer();
    for subject in ["Hi", "Spam", "Bye"] {
        mailer.deliver(Mail::new().to("ada@example.com").subject(subject)).await.unwrap();
    }
    let sent = mailer.deliveries();
    assert_eq!(
        sent.iter().map(|mail| (mail.subject.as_str(), mail.to[0].as_str())).collect::<Vec<_>>(),
        [("Hi", "team@example.com"), ("Bye", "team@example.com")]
    );
    assert_eq!(*seen.lock().unwrap(), ["Hi", "Bye"]);
}

#[tokio::test]
async fn into_files_and_own_hands() {
    let site = site(|config| config.mailer.delivery_method = DeliveryMethod::File, |app| app).await;
    let mail = Mail::new().to(["Ada <ada@example.com>", "ada/../joe@example.com"]).subject("Hi").text("One");
    site.app.mailer().deliver(mail.clone()).await.unwrap();
    site.app.mailer().deliver(mail.text("Two")).await.unwrap();
    let read = |name: &str| std::fs::read_to_string(site.dir.path().join("tmp/mails").join(name)).unwrap();
    let ada = read("ada@example.com");
    assert_eq!((ada.matches("Subject: Hi\r\n").count(), ada.contains("\r\n\r\nOne\r\n")), (2, true), "{ada}");
    assert_eq!(read("ada_.._joe@example.com").matches("Subject: Hi").count(), 2);

    let taken: Arc<Mutex<Vec<Mail>>> = Arc::default();
    let hands = taken.clone();
    let configure = |config: &mut Config| config.mailer.delivery_method = DeliveryMethod::Custom;
    let deliver = move |mail| {
        hands.lock().unwrap().push(mail);
        async { Err(Error::msg("the service is asleep")) }
    };
    let site = self::site(configure, |app| app.deliver_mail_with(deliver)).await;
    let error = site.app.mailer().deliver(Mail::new().to("ada@example.com").subject("Hi")).await.unwrap_err();
    assert_eq!((error.to_string().as_str(), taken.lock().unwrap()[0].subject.as_str()), ("the service is asleep", "Hi"));

    let mut config = Config::defaults(Environment::Test);
    configure(&mut config);
    let error = Application::with_config(config.clone()).build().await.err().unwrap().to_string();
    assert!(error.contains("deliver_mail_with"), "{error}");
    config.mailer.delivery_method = DeliveryMethod::Smtp;
    let error = Application::with_config(config).build().await.err().unwrap().to_string();
    assert!(error.contains("mailer.smtp.host is missing"), "{error}");
}

#[tokio::test]
async fn previews() {
    let previews = |app: Application| {
        app.mail_preview("user_mailer/welcome", |app: App| async move {
            // What it needs to save doesn't stay.
            app.db().unwrap().execute("INSERT INTO notes (text) VALUES ('x')", &[]).await?;
            let logo = Attachment { filename: "logo.png".into(), content_type: "image/png".into(), data: b"png".into(), is_inline: true };
            let mut mail = welcome(&ada())?.attach("rechnung für ada.pdf", "%PDF");
            mail.html_body.as_mut().unwrap().push_str("<img src='cid:logo.png'><script>alert(1)</script>");
            mail.attachments.push(logo);
            Ok(mail)
        })
        .mail_preview("user_mailer/broken", |_| async { Err(Error::msg("no such user")) })
    };
    let site = site(|config| config.mailer.previews = true, previews).await;
    let db = site.app.db().unwrap();
    db.execute_batch("CREATE TABLE notes (text TEXT)").await.unwrap();

    let list = site.client.get("/noolara/mailers").await.assert_ok();
    list.assert_contains("<a href=\"/noolara/mailers/user_mailer/welcome\">user_mailer/welcome</a>").assert_contains("Choose a mail");
    let page = site.client.get("/noolara/mailers/user_mailer/welcome").await.assert_ok();
    let page = page.assert_contains("<dt>Subject</dt><dd>Welcome, Ada!</dd>").assert_contains("<dd>Shop &lt;shop@example.com&gt;</dd>");
    let page = page.assert_contains("rechnung für ada.pdf</a> (4 Bytes)").assert_contains("?locale=tr\">tr</a>");
    page.assert_contains("<iframe src=\"/noolara/mailers/user_mailer/welcome?locale=en&amp;frame=html\"");
    assert_eq!(db.scalar::<i64>("SELECT COUNT(*) FROM notes", &[]).await.unwrap(), 0);

    let frame = site.client.get("/noolara/mailers/user_mailer/welcome?frame=html&locale=en").await.assert_ok();
    let frame = frame.assert_contains("<h1>Hi Ada!</h1>").assert_contains("<img src='data:image/png;base64,cG5n'>");
    assert_eq!(frame.header("content-security-policy"), Some("sandbox allow-popups allow-popups-to-escape-sandbox"), "no scripts");
    let turkish = site.client.get("/noolara/mailers/user_mailer/welcome?part=text&locale=tr").await;
    turkish.assert_contains("Hoş geldin Ada").assert_contains("<pre>Merhaba Ada!</pre>");
    let source = site.client.get("/noolara/mailers/user_mailer/welcome?part=source").await;
    source.assert_contains("Content-Type: multipart/mixed;");
    let file = site.client.get("/noolara/mailers/user_mailer/welcome?attachment=0").await.assert_ok();
    assert_eq!((file.header("content-type"), file.body.as_str()), (Some("application/pdf"), "%PDF"));
    for (path, status) in [("welcome?attachment=9", 404), ("broken", 500), ("nothing", 404)] {
        site.client.get(&format!("/noolara/mailers/user_mailer/{path}")).await.assert_status(status);
    }

    // They are only for developers.
    let site = self::site(|_| (), previews).await;
    site.client.get("/noolara/mailers").await.assert_status(404);
    assert!(Config::defaults(Environment::Development).mailer.previews && !Config::defaults(Environment::Production).mailer.previews);
}

#[tokio::test]
async fn other_processes_know_the_job() {
    let site = site(|_| (), |app| app).await;
    assert!(site.app.jobs().registered().contains(&"ActionMailer::MailDeliveryJob".to_string()));
}

#[cfg(feature = "smtp")]
mod with_a_server {
    use super::*;
    use noolara::config::SmtpSecurity;
    use noolara::jobs::{Adapter, JobStats};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    /// A mail server that writes down what it's told. Mails to `refused@...` are refused for good, and
    /// those to `later@...` for now.
    struct Server {
        port: u16,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl Server {
        async fn start() -> Server {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let server = Server { port: listener.local_addr().unwrap().port(), log: Arc::default() };
            let log = server.log.clone();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    log.lock().unwrap().push("connected".into());
                    tokio::spawn(talk(stream, log.clone()));
                }
            });
            server
        }

        fn read(&self) -> Vec<String> {
            std::mem::take(&mut *self.log.lock().unwrap())
        }
    }

    async fn talk(stream: TcpStream, log: Arc<Mutex<Vec<String>>>) -> std::io::Result<()> {
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        writer.write_all(b"220 test ESMTP\r\n").await?;
        while let Some(line) = lines.next_line().await? {
            let command = line.split([' ', ':']).next().unwrap_or_default().to_ascii_uppercase();
            let answer = match command.as_str() {
                "EHLO" => "250-test\r\n250-8BITMIME\r\n250 AUTH PLAIN\r\n",
                "AUTH" if line.contains("AGFkYQB3cm9uZw==") => "535 who are you?\r\n",
                "AUTH" => "235 welcome\r\n",
                "RCPT" if line.contains("refused@") => "550 nobody here\r\n",
                "RCPT" if line.contains("later@") => "451 come back later\r\n",
                "DATA" => {
                    writer.write_all(b"354 go on\r\n").await?;
                    let mut text = String::new();
                    while let Some(line) = lines.next_line().await?.filter(|line| line != ".") {
                        text.push_str(line.strip_prefix('.').unwrap_or(&line));
                        text.push('\n');
                    }
                    log.lock().unwrap().push(text);
                    "250 thanks\r\n"
                }
                _ => "250 fine\r\n",
            };
            if command != "DATA" {
                log.lock().unwrap().push(line);
            }
            writer.write_all(answer.as_bytes()).await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn smtp() {
        let server = Server::start().await;
        let configure = |config: &mut Config| {
            config.mailer.delivery_method = DeliveryMethod::Smtp;
            config.jobs.adapter = Adapter::Database;
            let smtp = &mut config.mailer.smtp;
            (smtp.host, smtp.port, smtp.security) = ("127.0.0.1".into(), server.port, SmtpSecurity::None);
            (smtp.username, smtp.password, smtp.domain) = (Some("ada".into()), Some("secret".into()), Some("shop.example.com".into()));
        };
        let site = super::site(configure, |app| app).await;
        let app = &site.app;
        let mail = Mail::new().to("Şule <sule@example.com>").cc("joe@example.com").bcc(["eve@example.com", "joe@example.com"]);
        let mail = mail.subject("Merhaba Şule").text(".Hi\n..\nbye").attach("a.txt", "x");
        let mail = Mail { return_path: Some("bounces@example.com".into()), ..mail };
        app.mailer().deliver(mail.clone()).await.unwrap();
        // The connection goes back into the pool in the background.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        app.mailer().deliver(Mail { return_path: None, ..mail }).await.unwrap();
        let log = server.read();
        let commands: Vec<&str> = log.iter().map(String::as_str).filter(|line| !line.contains('\n')).collect();
        assert_eq!(commands[..3], ["connected", "EHLO shop.example.com", "AUTH PLAIN AGFkYQBzZWNyZXQ="]);
        assert_eq!(
            commands[3..7],
            ["MAIL FROM:<bounces@example.com>", "RCPT TO:<sule@example.com>", "RCPT TO:<joe@example.com>", "RCPT TO:<eve@example.com>"]
        );
        assert!(commands[7..].iter().any(|line| line.starts_with("MAIL FROM:<shop@example.com>")), "{commands:?}");
        assert_eq!(commands.iter().filter(|line| **line == "connected").count(), 1, "the connection stays open");
        let text = log.iter().find(|line| line.contains('\n')).unwrap();
        assert!(text.contains("\nTo: =?UTF-8?B?xZ51bGU=?= <sule@example.com>\nCc: joe@example.com\n"), "{text}");
        assert!(text.contains("\n.Hi\n..\nbye\n") && !text.contains("eve@"), "{text}");

        // Whether it's tried again depends on the answer.
        for name in ["refused", "later"] {
            app.mailer().deliver_later(Mail::new().to(format!("{name}@example.com"))).await.unwrap();
        }
        assert_eq!(app.jobs().work_off().await.unwrap(), 2);
        assert_eq!(app.jobs().stats().await.unwrap(), JobStats { failed: 1, scheduled: 1, ..Default::default() });
        let error = &app.jobs().failed().await.unwrap()[0].error;
        assert!(error.starts_with("The mail can't be delivered: ") && error.contains("nobody here"), "{error}");
        assert_eq!(server.read().iter().filter(|line| line.contains('\n')).count(), 0);

        // A wrong password isn't the fault of the mail.
        let wrong = |config: &mut Config| {
            configure(config);
            config.mailer.smtp.password = Some("wrong".into());
        };
        let site = super::site(wrong, |app| app).await;
        let error = site.app.mailer().deliver(Mail::new().to("a@example.com")).await.unwrap_err();
        assert!(matches!(&error, Error::Message(text) if text.contains("who are you?")), "{error:?}");
    }
}
