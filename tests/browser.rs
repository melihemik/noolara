//! System tests: what people do in a real browser. They need Chrome. Runs on every database, see
//! `support::database`.

mod support;

use futures_util::FutureExt;
use noolara::cable::Broadcastable;
use noolara::config::Config;
use noolara::prelude::*;
use noolara::testing::TestClient;
use serde_json::Value;
use std::fs;
use std::panic::AssertUnwindSafe;
use std::time::{Duration, Instant};
use tempfile::TempDir;

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Task {
    id: Id,
    #[validates(presence)]
    title: String,
}
impl Model for Task {
    async fn after_create_commit(&self, _db: &Db) -> Result<()> {
        self.broadcast_to("tasks").append().await
    }
}

struct CreateTasks;
impl Migration for CreateTasks {
    fn version(&self) -> &'static str {
        "20260101000000"
    }
    fn name(&self) -> &'static str {
        "CreateTasks"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("tasks", |t| {
            t.string("title").not_null();
        });
    }
}

const LAYOUT: &str = r#"<!DOCTYPE html>
<html lang="en">
  <head>
    <title>{{ content_for("title") or "A site" }}</title>
    <link rel="icon" href="data:,">
    {{ csrf_meta_tags() }}
    {{ javascript_importmap_tags() }}
  </head>
  <body>
    {% if notice %}<p role="status">{{ notice }}</p>{% endif %}
    {{ content }}
  </body>
</html>"#;

/// Repeats what it gets, and only the names of files.
async fn echo(c: Context) -> Result<Response> {
    let mut params = c.params().clone();
    params.remove("authenticity_token");
    let mut sent = params.to_value();
    for file in c.params().uploads() {
        let field = file.field.trim_end_matches("[]");
        let names: Vec<&str> = c.params().files(field).iter().map(|file| file.filename.as_str()).collect();
        sent[field] = if file.field.ends_with("[]") { json!(names) } else { json!(names[0]) };
    }
    c.flash("notice", sent.to_string());
    Ok(c.redirect_to("/result"))
}

async fn show(c: Context) -> Result<Response> {
    let name = c.param("page").unwrap_or_default();
    c.render(&format!("pages/{name}"), context! { visitor => c.cookie("visitor"), language => c.header("accept-language") })
}

async fn tasks(c: Context) -> Result<Response> {
    c.render("pages/tasks", context! { tasks => Task::all(c.db()?).await?, task => Task::default() })
}

async fn create_task(c: Context) -> Result<Response> {
    let mut task = Task::new_from(&c.params().expect("task", &["title"])?)?;
    match task.save(c.db()?).await {
        Ok(()) => Ok(c.redirect_to("/tasks")),
        Err(Error::RecordInvalid(errors)) => c.render_status(422, "pages/tasks", context! { task, errors }),
        Err(e) => Err(e),
    }
}

/// Nobody will see the end of this transaction.
async fn import_tasks(c: Context) -> Result<Response> {
    let db = c.db()?;
    db.transaction(|tx| async move {
        Task::create(&tx, Task { title: "Half done".into(), ..Task::default() }).await?;
        tokio::time::sleep(Duration::from_secs(60)).await;
        Ok(())
    })
    .await?;
    Ok(c.head(200))
}

/// Fails for one reason or another.
async fn fail(c: Context) -> Result<Response> {
    match c.param("id").as_deref() {
        Some("record") => Err(Error::RecordNotFound("Task 7".into())),
        _ => Err(Error::msg("the printer is on fire")),
    }
}

/// What a step says when it fails.
async fn failure(step: impl Future<Output = ()>) -> String {
    let panic = AssertUnwindSafe(step).catch_unwind().await.expect_err("this should have failed");
    *panic.downcast::<String>().unwrap()
}

/// An app with these pages.
async fn site(pages: &[(&str, &str)]) -> (TempDir, TestClient) {
    let root = tempfile::tempdir().unwrap();
    let write = |path: &str, content: &str| {
        let path = root.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    };
    write("app/views/layouts/application.html", LAYOUT);
    write("app/javascript/application.js", "import \"@hotwired/turbo-rails\"\n");
    write("app/views/pages/result.html", "<h1>Result</h1>");
    write("app/views/tasks/_task.html", "<li id=\"{{ dom_id(task) }}\">{{ task.title }}</li>");
    for (name, page) in pages {
        write(&format!("app/views/pages/{name}.html"), page);
    }
    let mut config = Config::test(root.path()).unwrap();
    if let Ok(server) = std::env::var("TEST_DATABASE_URL")
        && support::is_server()
    {
        config.database.url = format!("{}/noolara_test_browser", server.trim_end_matches('/'));
    }
    let application = Application::with_config(config).migrations(vec![Box::new(CreateTasks)]).routes(|r| {
        r.post("/echo", echo);
        r.get("/tasks", tasks);
        r.post("/tasks", create_task);
        r.get("/import", import_tasks);
        r.get("/failures/:id", fail);
        r.get("/:page", show);
    });
    let client = TestClient::build(application).await.unwrap();
    (root, client)
}

#[tokio::test]
async fn forms() {
    let form = r#"
        <h1>New post</h1>
        {% call form_tag("/echo", multipart=true) %}
          <label for="title">Title</label> <input id="title" name="title" value="Old">
          <label>Text <textarea name="text"></textarea></label>
          <input name="email" type="email" placeholder="you@example.com">
          <input name="amount" type="number" step="any" aria-label="Amount">
          <label>Day <input name="day" type="date"></label>
          <label>Time <input name="time" type="datetime-local"></label>
          <label for="born_on">Born on</label> {{ date_select_tag("born_on", prompt=true, start_year=1990, end_year=2000) }}
          <label>Color <input name="color" type="color"></label>
          <label>Category <select name="category"><option value="">None</option><option value="r">Rust</option><option>Ruby</option></select></label>
          <label>Tags <select name="tags[]" multiple><option>a</option><option selected>b</option><option>c</option></select></label>
          <label><input type="checkbox" name="published" value="1"> Published</label>
          <label><input type="checkbox" name="pinned" value="1" checked> Pinned</label>
          <label><input type="radio" name="size" value="s" checked> Small</label>
          <label><input type="radio" name="size" value="l"> Large</label>
          <label>Picture <input type="file" name="picture" hidden></label>
          <label>Notes <input type="file" name="notes[]" multiple></label>
          <button>Create Post</button>
        {% endcall %}"#;
    let (root, client) = site(&[("new", form)]).await;
    let file = |name: &str| root.path().join(format!("app/views/{name}"));
    let page = client.browser().await;
    page.visit("/new").await;
    page.assert_text("New post").await;
    page.fill_in("Title", "Hello wörld").await;
    page.fill_in("Text", "One\nTwo").await;
    page.fill_in("you@example.com", "ada@example.com").await;
    page.fill_in("Amount", "1.5").await;
    page.fill_in("Day", "2026-12-31").await;
    page.fill_in("Time", "2026-12-31T23:59").await;
    // The label leads to the first of the three.
    for (field, choice) in [("Born on", "1994"), ("Born on: Month", "May"), ("Born on: Day", "31")] {
        page.select(field, choice).await;
    }
    page.fill_in("Color", "#ff8800").await;
    page.select("Category", "Rust").await;
    page.select("Tags", "c").await;
    page.unselect("Tags", "b").await;
    page.check("Published").await;
    page.uncheck("Pinned").await;
    page.choose("Large").await;
    page.attach_file("Picture", file("pages/new.html")).await;
    page.attach_files("Notes", [file("pages/new.html"), file("layouts/application.html")]).await;
    for (name, value) in [("Title", "Hello wörld"), ("Category", "Rust"), ("Tags", "c"), ("Published", "on"), ("Small", "off")] {
        assert_eq!(page.value_of(name).await, value, "{name}");
    }
    page.click_on("Create Post").await;
    page.assert_path("/result").await;
    let sent: Value = serde_json::from_str(&page.within("[role=status]").text().await).unwrap();
    let expected = json!({
        "title": "Hello wörld", "text": "One\r\nTwo", "email": "ada@example.com", "amount": "1.5", "day": "2026-12-31",
        "time": "2026-12-31T23:59", "born_on": "1994-05-31", "color": "#ff8800", "category": "r", "tags": ["c"], "published": "1", "size": "l",
        "picture": "new.html", "notes": ["new.html", "application.html"],
    });
    assert_eq!(sent, expected);
}

#[tokio::test]
async fn names() {
    let html = r##"
        <nav><a href="/result">Home</a> <a href="/result"><img src="data:," alt="Search"></a> <a href="/result" title="Your account">Ada</a></nav>
        <button id="save_button">Save</button> <button>Save and close</button> <input type="submit" value="Send">
        <div role="button" aria-label="Menu">≡</div>
        <p id="first"><a href="#one">Edit</a></p> <p id="second"><a href="#two">Edit</a></p>
        <button hidden>Secret</button> <button disabled>Later</button>
        <div style="position: relative">
          <button>Below</button><div class="cover" style="position: absolute; inset: 0"></div>
        </div>
        <span id="terms">Terms</span> <input type="checkbox" aria-labelledby="terms">
        <label for="agree">I agree to <a href="/result">all of the terms</a></label>
        <input type="checkbox" id="agree" style="position: absolute; width: 1px; height: 1px; clip: rect(0, 0, 0, 0)">
        <script>addEventListener("click", event => document.title = event.target.outerHTML)</script>"##;
    let (_root, client) = site(&[("names", html)]).await;
    let page = client.browser().await;
    page.set_patience(Duration::ZERO);
    page.visit("/names").await;
    // The whole name wins.
    page.click_on("Save").await;
    page.assert_title(r#"<button id="save_button">Save</button>"#).await;
    page.click_on("and close").await;
    page.assert_title("<button>Save and close</button>").await;
    page.click_on("save_button").await;
    page.assert_title(r#"<button id="save_button">Save</button>"#).await;
    page.click_on("Menu").await;
    page.assert_title("<div role=\"button\" aria-label=\"Menu\">≡</div>").await;
    page.within("#second").click_on("Edit").await;
    assert_eq!(page.path().await, "/names");
    assert_eq!(page.evaluate::<String>("location.hash").await, "#two");
    page.check("Terms").await;
    page.assert_checked("Terms").await;
    page.check("I agree").await;
    page.assert_checked("I agree").await;
    page.uncheck("agree").await;
    page.assert_unchecked("I agree").await;
    assert_eq!(page.within("nav a:last-child").attribute("title").await.as_deref(), Some("Your account"));
    assert_eq!(page.within("nav").attribute("title").await, None);
    assert_eq!((page.count("nav a").await, page.count("button").await, page.count("video").await), (3, 4, 0));

    let nav = page.within("nav");
    for (step, problem) in [
        (page.click_on("Edit").boxed_local(), "there are 2 links or buttons \"Edit\": say which one with `within`"),
        (page.click_on("Secret").boxed_local(), "the link or button \"Secret\" is hidden"),
        (page.click_on("Later").boxed_local(), "\"Later\" is disabled"),
        (page.click_on("Below").boxed_local(), "\"Below\" is covered by <div class=\"cover\" style=\"position: absolute; inset: 0\">"),
        (nav.click_on("Save").boxed_local(), "there is no link or button \"Save\", only \"Home\", \"Search\", \"Ada\""),
        (nav.fill_in("Title", "x").boxed_local(), "there is no field \"Title\""),
        (page.within("p").click().boxed_local(), "there are 2 elements for \"p\""),
        (page.within("video").click().boxed_local(), "there is no element for \"video\""),
        (page.within("p[").click().boxed_local(), "\"p[\" is not a CSS selector"),
    ] {
        let message = failure(step).await;
        assert_eq!(message.lines().next(), Some(problem), "{message}");
        assert!(message.contains("\n  at tests/browser.rs:") && message.contains("\n  on the page /names\n"), "{message}");
    }
    page.click_on("Search").await;
    page.assert_path("/result").await;
}

#[tokio::test]
async fn text() {
    let html = r#"
        <div id="text">
          <h2 style="text-transform: uppercase">Hello <em>there</em>,</h2> <p>dear<br>  reader!</p>
          <ul><li>One</li><li>Two</li></ul>
          <table><tr><td>1</td><td>2</td></tr></table>
          <pre>a  b
c</pre>
          <span hidden>nothing</span> <span style="visibility: hidden">nothing <b style="visibility: visible">something</b></span>
          <details><summary>More</summary> details</details>
          <select><option>x</option></select> <textarea>y</textarea> <script>/* z */</script>
          <div style="display: contents"><b>In</b> <i>between</i></div>
        </div>"#;
    let (_root, client) = site(&[("text", html)]).await;
    let page = client.browser().await;
    page.visit("/text").await;
    let expected = "Hello there,\ndear\nreader!\nOne\nTwo\n1 2\na b\nc\nsomething\nMore\nIn between";
    assert_eq!(page.within("#text").text().await, expected);
    page.assert_text("dear reader! One").await;
    page.assert_no_text("HELLO").await;
    page.within("ul").assert_no_text("Hello").await;
    assert!(page.has_text("Two").await && !page.has_text("Three").await);
    page.within("summary").click().await;
    page.assert_text("More details").await;
    page.within("[id=text] > h2 em").assert_text("there").await;
    assert_eq!(page.within("em").html().await, "<em>there</em>");
    page.set_patience(Duration::ZERO);
    let message = failure(page.within("ul").assert_text("Three")).await;
    assert!(message.starts_with("\"Three\" isn't there. What can be read is:\nOne\nTwo\n"), "{message}");
}

#[tokio::test]
async fn waiting() {
    let html = r#"
        <p id="old">Old</p> <button id="lazy" disabled>Lazy</button> <ul></ul>
        <button id="mover" style="position: relative">Mover</button>
        <script>
          setTimeout(() => { old.remove(); lazy.disabled = false }, 300)
          setTimeout(() => document.querySelector("ul").innerHTML = "<li>1</li><li>2</li>", 400)
          setTimeout(() => document.title = "Later", 500)
          mover.animate([{ left: "0px" }, { left: "500px" }], { duration: 600, fill: "forwards" })
          mover.onclick = () => mover.textContent = "Clicked"
          lazy.onclick = () => lazy.textContent = "Awake"
        </script>"#;
    let (_root, client) = site(&[("later", html)]).await;
    let page = client.browser().await;
    page.visit("/later").await;
    page.click_on("Mover").await;
    page.assert_text("Clicked").await;
    page.click_on("Lazy").await;
    page.assert_text("Awake").await;
    page.assert_no_selector("#old").await;
    page.assert_no_text("Old").await;
    page.assert_selector("li").await;
    page.assert_count("li", 2).await;
    page.assert_title("Later").await;

    page.set_patience(Duration::from_millis(200));
    let started = Instant::now();
    let message = failure(page.assert_count("li", 3)).await;
    assert!(message.starts_with("there are 2 elements for \"li\" instead of 3\n"), "{message}");
    assert!(started.elapsed() >= Duration::from_millis(200));
}

#[tokio::test]
async fn navigation() {
    let start = r#"
        {{ content_for("title", "Start") }}
        <h1>Start</h1> <a href="/other?page=2">Other</a>
        <a href="/framed" data-turbo-frame="box">Into the frame</a> <turbo-frame id="box">Empty</turbo-frame>
        <script>window.visits = (window.visits ?? 0) + 1</script>"#;
    let other = r#"{{ content_for("title", "Other") }} <h1>Other</h1> <a href="/start" data-turbo="false">Start again</a>"#;
    let framed = r#"<turbo-frame id="box"><p>Framed</p> <a href="/start">Start</a></turbo-frame>"#;
    let (_root, client) = site(&[("start", start), ("other", other), ("framed", framed)]).await;
    let page = client.browser().await;
    page.visit("/start").await;
    page.assert_title("Start").await;
    page.execute("window.isSame = true").await;
    page.click_on("Other").await;
    // Everything has been loaded by now.
    page.set_patience(Duration::ZERO);
    page.assert_path("/other").await;
    page.assert_path("/other?page=2").await;
    page.assert_title("Other").await;
    assert_eq!((page.path().await.as_str(), page.title().await.as_str()), ("/other?page=2", "Other"));
    assert!(page.evaluate::<Option<bool>>("window.isSame").await == Some(true), "Turbo has only replaced the content");
    page.go_back().await;
    page.assert_title("Start").await;
    page.click_on("Into the frame").await;
    page.within("turbo-frame").assert_text("Framed").await;
    page.assert_path("/start").await;
    page.go_forward().await;
    page.assert_title("Other").await;
    page.click_on("Start again").await;
    page.assert_path("/start").await;
    assert_eq!(page.evaluate::<Option<bool>>("window.isSame").await, None);
    page.reload().await;
    assert_eq!(page.evaluate::<u32>("window.visits").await, 1);
    let message = failure(page.go_forward()).await;
    assert!(message.starts_with("there is no page to go forward to\n"), "{message}");
}

#[tokio::test]
async fn dialogs() {
    let html = r#"
        <button onclick="this.textContent = confirm('Really?') ? 'Gone' : 'Kept'">Delete</button>
        <button onclick="this.textContent = prompt('Your name?', 'Nobody')">Introduce</button>
        <button onclick="setTimeout(() => { alert('Time is up'); this.textContent = 'Late' }, 200)">Wait</button>
        <button>Nothing</button>
        <form action="/echo" method="post" data-turbo-confirm="Send it?">
          {{ hidden_authenticity_token() }} <input name="text"> <button>Send</button>
        </form>"#;
    let (_root, client) = site(&[("dialogs", html)]).await;
    let page = client.browser().await;
    page.visit("/dialogs").await;
    assert_eq!(page.dismiss_confirm(page.click_on("Delete")).await, "Really?");
    assert_eq!(page.accept_confirm(page.click_on("Kept")).await, "Really?");
    page.assert_text("Gone").await;
    assert_eq!(page.accept_prompt("Ada", page.click_on("Introduce")).await, "Your name?");
    page.assert_text("Ada").await;
    page.dismiss_prompt(page.click_on("Ada")).await;
    page.assert_no_text("Ada").await;
    assert_eq!(page.accept_alert(page.click_on("Wait")).await, "Time is up");
    page.assert_text("Late").await;

    page.set_patience(Duration::from_millis(100));
    let message = failure(page.click_on("Gone")).await;
    let expected = "the page asks \"Really?\": answer with `accept_confirm` or `dismiss_confirm`\n";
    assert!(message.starts_with(expected), "{message}");
    let message = failure(page.accept_alert(page.click_on("Nothing")).map(|_| ())).await;
    assert!(message.starts_with("the page hasn't asked anything\n"), "{message}");

    page.dismiss_confirm(page.click_on("Send")).await;
    page.assert_path("/dialogs").await;
    page.accept_confirm(page.click_on("Send")).await;
    page.assert_path("/result").await;
}

#[tokio::test]
async fn keys() {
    let html = r#"
        <form action="/echo" method="post">{{ hidden_authenticity_token() }} <label>Text <input name="text"></label></form>
        <textarea id="area" autofocus></textarea> <ol></ol>
        <script>
          area.onkeydown = event => document.querySelector("ol").innerHTML += `<li>${event.key} ${event.code} ${event.ctrlKey}</li>`
          area.oninput = event => document.title = event.inputType
        </script>"#;
    let (_root, client) = site(&[("keys", html)]).await;
    let page = client.browser().await;
    page.visit("/keys").await;
    page.fill_in("area", "aB\nç").await;
    assert_eq!(page.within("ol").text().await, "a KeyA false\nB KeyB false\nEnter Enter false");
    page.press("Control+a").await;
    page.press("Backspace").await;
    page.assert_field("area", "").await;
    page.assert_title("deleteContentBackward").await;
    page.fill_in("area", "text").await;
    page.fill_in("area", "").await;
    page.assert_field("area", "").await;
    let long = "ü text ".repeat(1_000);
    page.fill_in("area", &long).await;
    page.assert_field("area", &long).await;
    let message = failure(page.press("Return")).await;
    assert!(message.starts_with("there is no key \"Return\"\n"), "{message}");
    page.fill_in("Text", "sent").await;
    page.press("Enter").await;
    page.assert_text(r#"{"text":"sent"}"#).await;
}

#[tokio::test]
async fn failures() {
    let html = r#"<h1>Broken</h1> <a href="/failures/server">Print</a> <a href="/failures/record">Task</a>
        <a href="javascript:void setTimeout(() => missing.call())">Script</a>"#;
    let (root, client) = site(&[("broken", html)]).await;
    let page = client.browser().await;
    page.visit("/broken").await;
    let message = failure(page.click_on("Print")).await;
    let expected = "the app has failed\nGET /failures/server: the printer is on fire\n  at tests/browser.rs:";
    assert!(message.starts_with(expected), "{message}");
    let picture = root.path().join("tmp/screenshots/failure_failures.png");
    assert!(message.ends_with(&format!("\n  on the page /failures/server\n  which looks like {}", picture.display())), "{message}");
    assert!(fs::read(&picture).unwrap().starts_with(b"\x89PNG"));

    // What isn't there is no mistake of the app, and answers to the test itself are its own affair.
    client.get("/failures/server").await.assert_status(500);
    page.visit("/broken").await;
    page.click_on("Task").await;
    page.assert_text("404").await;
    page.visit("/broken").await;
    page.click_on("Script").await;
    page.assert_text("Broken").await;
    let errors = page.script_errors();
    assert!(errors.len() == 1 && errors[0].starts_with("ReferenceError: missing is not defined"), "{errors:?}");
    page.set_patience(Duration::ZERO);
    let message = failure(page.assert_text("Fine")).await;
    assert!(message.contains("\na script has failed: ReferenceError: missing is not defined"), "{message}");

    page.expect_errors();
    page.click_on("Print").await;
    page.assert_text("the printer is on fire").await;
    let message = failure(page.visit("http://localhost:1/")).await;
    assert!(message.starts_with("http://localhost:1/ can't be visited: net::ERR_"), "{message}");
}

#[tokio::test]
async fn visitors() {
    let html = r#"<p id="visitor">{{ visitor or "Nobody" }}</p> <p id="language">{{ language }}</p>"#;
    let (_root, client) = site(&[("me", html)]).await;
    client.set_cookie("visitor", "Ada Lovelace; ö");
    client.default_header("accept-language", "tr");
    let (ada, somebody) = (client.browser().await, client.new_session().browser().await);
    let (a, b) = (ada.visit("/me"), somebody.visit("/me"));
    tokio::join!(a, b);
    ada.within("#visitor").assert_text("Ada Lovelace; ö").await;
    ada.within("#language").assert_text("tr").await;
    somebody.within("#visitor").assert_text("Nobody").await;
    somebody.execute("document.cookie = 'visitor=Grace'; localStorage.name = 'Grace'").await;
    somebody.reload().await;
    somebody.assert_text("Grace").await;
    ada.reload().await;
    ada.assert_text("Ada").await;
    assert_eq!(ada.evaluate::<Option<String>>("localStorage.name").await, None);
    // The browsers can stay longer than the client.
    drop(client);
    ada.resize(390, 844).await;
    assert_eq!(ada.evaluate::<(u32, u32)>("[innerWidth, innerHeight]").await, (390, 844));
    let picture = ada.save_screenshot("ada").await;
    assert!(picture.ends_with("tmp/screenshots/ada.png") && fs::metadata(picture).unwrap().len() > 100);
}

#[tokio::test]
async fn records() {
    let html = r#"
        {{ turbo_stream_from("tasks") }}
        <ul id="tasks">{% for task in tasks %}{{ render(task) }}{% endfor %}</ul>
        {% call(f) form_with(model=task) %}
          {{ f.error_messages() }} {{ f.label("title") }} {{ f.text_field("title") }} {{ f.submit() }}
        {% endcall %}"#;
    let (_root, client) = site(&[("tasks", html)]).await;
    let create = async |title: &str| Task::create(client.db(), Task { title: title.into(), ..Task::default() }).await.unwrap();
    create("Milk").await;
    let (ada, bob) = (client.browser().await, client.browser().await);
    ada.visit("/tasks").await;
    bob.visit("/tasks").await;
    ada.click_on("Create Task").await;
    ada.assert_text("Title can't be blank").await;
    ada.fill_in("Title", "Bread").await;
    ada.click_on("Create Task").await;
    for page in [&ada, &bob] {
        page.assert_count("#tasks li", 2).await;
        page.within("#tasks").assert_text("Milk Bread").await;
    }
    assert_eq!(Task::query().count(client.db()).await.unwrap(), 2);
    let eggs = create("Eggs").await;
    ada.within(&format!("#task_{}", eggs.id)).assert_text("Eggs").await;
    bob.assert_text("Eggs").await;

    // Nothing is left when the test ends, not even of what the app is still doing.
    ada.evaluate::<()>("void fetch('/import')").await;
    let started = Instant::now();
    drop((ada, bob, client));
    let (_root, client) = site(&[]).await;
    assert_eq!(Task::query().count(client.db()).await.unwrap(), 0);
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn editors() {
    let html = r#"
        <form action="/echo" method="post">
          {{ hidden_authenticity_token() }}
          <label for="body">Body</label> <input type="hidden" id="input" name="body"> <trix-editor id="body" input="input"></trix-editor>
          <div contenteditable aria-label="Note" oninput="note.value = textContent">Old</div> <input type="hidden" id="note" name="note">
          <button>Send</button>
        </form>
        <script type="module">import "trix"</script>"#;
    let (_root, client) = site(&[("editors", html)]).await;
    let page = client.browser().await;
    page.visit("/editors").await;
    page.fill_in("Note", "New & old").await;
    page.fill_in_rich_text("Body", "<h1>Title</h1><div>Some <strong>text</strong></div>").await;
    page.assert_field("Body", "Title\nSome text").await;
    page.fill_in("Body", "Typed").await;
    page.assert_field("Body", "Typed").await;
    page.fill_in_rich_text("Body", "<div><em>Loaded</em></div>").await;
    page.click_on("Send").await;
    page.assert_text(r#"{"body":"<div><em>Loaded</em></div>","note":"New & old"}"#).await;
}

#[tokio::test]
async fn parts() {
    let html = r#"
        <ul id="tasks">
          {% for task in ["Milk", "Bread", "Rye bread"] %}<li><b>{{ task }}</b> <button onclick="this.closest('li').remove()">Delete</button></li>{% endfor %}
        </ul>
        <iframe src="/inner" style="margin: 30px; border: 5px solid; padding: 10px; width: 600px; height: 200px"></iframe>
        <iframe id="foreign" src="data:text/html,<p>Foreign</p>"></iframe>
        <div style="height: 5000px"></div>
        <turbo-frame id="more" src="/more" loading="lazy" style="display: block">...</turbo-frame>"#;
    let inner = r#"<div style="height: 1000px"></div> <h2>Inner page</h2> <label>Name <input></label>
        <a href="/result">Leave</a> <button onclick="this.textContent = document.querySelector('input').value">Copy</button>"#;
    let more = r#"<turbo-frame id="more">Much more</turbo-frame>"#;
    let (_root, client) = site(&[("outer", html), ("inner", inner), ("more", more)]).await;
    let page = client.browser().await;
    page.visit("/outer").await;
    assert_eq!(page.texts("#tasks li b").await, ["Milk", "Bread", "Rye bread"]);
    page.within("html").assert_no_selector("html html, body html").await;
    page.within("#tasks li").with_text("Rye").click_on("Delete").await;
    page.assert_texts("#tasks b", &["Milk", "Bread"]).await;
    page.within("#tasks").within("li").with_text("Bread").click_on("Delete").await;
    page.assert_texts("#tasks b", &["Milk"]).await;

    let inside = page.within("iframe[src='/inner']");
    inside.assert_text("Inner page").await;
    inside.fill_in("Name", "Ada").await;
    inside.click_on("Copy").await;
    inside.within("button").assert_text("Ada").await;
    inside.click_on("Leave").await;
    inside.assert_text("Result").await;
    page.assert_path("/outer").await;

    page.assert_text("...").await;
    page.within("#more").scroll_into_view().await;
    page.within("#more").assert_text("Much more").await;

    page.set_patience(Duration::ZERO);
    for (step, problem) in [
        (page.within("li").with_text("Eggs").click().boxed_local(), "there is no element for \"li\" with \"Eggs\""),
        (page.within("#foreign").assert_text("Foreign").boxed_local(), "the page in \"#foreign\" is from another site"),
        (page.assert_texts("#tasks b", &["Bread"]).boxed_local(), "what can be read in \"#tasks b\" is [\"Milk\"]"),
    ] {
        let message = failure(step).await;
        assert_eq!(message.lines().next(), Some(problem), "{message}");
    }
}

#[tokio::test]
async fn mouse() {
    let html = r#"
        <style>.box { width: 200px; height: 100px; border: 1px solid; margin: 10px } #menu ul { display: none } #menu:hover ul { display: block }</style>
        <div id="card" class="box" draggable="true">Card</div> <div id="todo" class="box">To do</div> <div id="done" class="box">Done</div>
        <div id="slider" class="box" style="position: relative">Slider</div>
        <nav id="menu">Menu <ul><li><a href="/result">Settings</a></li></ul></nav> <p id="word">Word</p>
        <script>
          card.ondragstart = event => event.dataTransfer.setData("text/plain", "card")
          for (const column of [todo, done]) {
            column.ondragover = event => event.preventDefault()
            column.ondrop = event => { event.preventDefault(); column.append(document.getElementById(event.dataTransfer.getData("text/plain"))) }
          }
          slider.onpointerdown = down => {
            slider.setPointerCapture(down.pointerId)
            slider.onpointermove = move => slider.style.left = `${move.clientX - down.clientX}px`
            slider.onpointerup = () => { slider.onpointermove = null; slider.textContent = `At ${slider.style.left}` }
          }
          word.ondblclick = () => word.textContent = getSelection().toString().trim() + " twice"
        </script>"#;
    let (_root, client) = site(&[("mouse", html)]).await;
    let page = client.browser().await;
    page.visit("/mouse").await;
    page.within("#card").drag_to(&page.within("#done")).await;
    page.assert_selector("#done #card").await;
    page.within("#card").drag_to(&page.within("#todo")).await;
    page.assert_selector("#todo #card").await;
    page.execute("done.style.marginLeft = '110px'").await;
    page.within("#slider").drag_to(&page.within("#done")).await;
    page.assert_text("At 100px").await;
    page.within("#word").double_click().await;
    page.assert_text("Word twice").await;
    page.assert_no_text("Settings").await;
    page.within("#menu").hover().await;
    page.click_on("Settings").await;
    page.assert_path("/result").await;
}

#[tokio::test]
async fn tabs() {
    let html = r#"
        <a href="/result" target="_blank">Result</a> <button onclick="window.open('/tabs?number=2')">More</button>
        <p>{{ visitor }}, {{ language }}</p>"#;
    let (_root, client) = site(&[("tabs", html)]).await;
    client.default_header("accept-language", "tr");
    let page = client.browser().await;
    page.visit("/tabs").await;
    page.execute("document.cookie = 'visitor=Ada%20L.'").await;
    assert_eq!(page.cookie("visitor").await.as_deref(), Some("Ada L."));
    assert_eq!(page.cookie("nothing").await, None);
    let result = page.opened_by(page.click_on("Result")).await;
    result.assert_text("Result").await;
    result.assert_path("/result").await;
    let more = page.opened_by(page.click_on("More")).await;
    more.assert_path("/tabs?number=2").await;
    more.assert_text("Ada L.").await;
    more.reload().await;
    more.assert_text("Ada L., tr").await;
    // Unlike other settings, this is for all of them.
    let clock = "Intl.DateTimeFormat().resolvedOptions().timeZone";
    assert_eq!(page.evaluate::<String>(clock).await, "UTC");
    page.set_time_zone("Europe/Istanbul").await;
    let third = page.opened_by(page.click_on("More")).await;
    assert_eq!(third.evaluate::<String>(clock).await, "Europe/Istanbul");

    page.set_patience(Duration::ZERO);
    let message = failure(page.set_time_zone("Istanbul")).await;
    assert!(message.starts_with("there is no time zone \"Istanbul\", did you mean \"Europe/Istanbul\"?\n"), "{message}");
    let message = failure(page.opened_by(page.assert_text("More")).map(|_| ())).await;
    assert!(message.starts_with("the page hasn't opened a new tab\n"), "{message}");
    // It can go on without the one that has opened it.
    drop(page);
    more.click_on("More").await;
    more.assert_text("Ada L.").await;
}
