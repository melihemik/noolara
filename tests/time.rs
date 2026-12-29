//! Time zones, from what somebody types to what others read, and tests that travel in time.

mod support;

use noolara::config::{Config, Environment};
use noolara::prelude::*;
use noolara::support::time::in_zone;
use noolara::testing::TestClient;
use std::path::Path;
use tempfile::TempDir;

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Event {
    id: Id,
    #[validates(presence, comparison(greater_than = self.announced_at))]
    starts_at: Option<DateTime<Utc>>,
    announced_at: Option<DateTime<Utc>>,
    #[validates(comparison(less_than_or_equal_to = self.starts_at))]
    day: Option<NaiveDate>,
    time_zone: Tz,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl Model for Event {
    async fn after_create_commit(&self, _db: &Db) -> Result<()> {
        TellJob { event_id: self.id.required()? }.perform_later().await
    }
}

struct CreateEvents;

impl Migration for CreateEvents {
    fn version(&self) -> &'static str {
        "20261224000001"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("events", |t| {
            t.datetime("starts_at");
            t.datetime("announced_at");
            t.date("day");
            t.string("time_zone").not_null();
            t.timestamps();
        });
    }
}

/// Writes to somebody in Tokyo as well.
#[derive(Debug, Serialize, Deserialize)]
struct TellJob {
    event_id: i64,
}

impl Job for TellJob {
    async fn perform(self, app: App) -> Result<()> {
        let event = Event::find(app.db()?, self.event_id).await?;
        let mail = || Mail::render("event_mailer/news", context! { event => &event });
        mail()?.to("here@example.com").deliver_now().await?;
        in_zone(Tz::Asia__Tokyo, mail)?.to("tokyo@example.com").deliver_now().await
    }
}

struct EventsController;

impl Controller for EventsController {
    async fn before_action(c: &mut Context) -> Result<()> {
        if let Some(zone) = c.cookie("time_zone") {
            c.set_time_zone(&zone);
        }
        Ok(())
    }
}

impl Resource for EventsController {
    async fn index(c: Context) -> Result<Response> {
        let events = Event::query().where_range("starts_at", today().all_day()).all(c.db()?).await?;
        Ok(Response::text(format!("{} on {} in {}", events.len(), today(), c.time_zone())))
    }

    async fn show(c: Context) -> Result<Response> {
        let event = Event::find(c.db()?, c.id()?).await?;
        c.fresh_when(&event)?;
        c.render("events/show", context! { event })
    }

    async fn new(c: Context) -> Result<Response> {
        c.render("events/form", context! { event => Event::default() })
    }

    async fn create(c: Context) -> Result<Response> {
        let params = c.params().expect("event", &["starts_at", "announced_at", "day", "time_zone"])?;
        let mut event = Event::default();
        match event.update(c.db()?, &params).await {
            Ok(_) => Ok(Response::redirect(c.path_to(&event)?)),
            Err(Error::RecordInvalid(errors)) => c.render_status(422, "events/form", context! { event, errors }),
            Err(error) => Err(error),
        }
    }
}

const FILES: [(&str, &str); 3] = [
    (
        "events/show.html",
        "{{ l(event.starts_at, 'short') }}|{{ event.starts_at | strftime('%H:%M %Z') }}|{{ time_tag(event.starts_at) }}|{{ l(event.day) }}|{{ time_zone }}|\
         {% call cache(event) %}{{ l(event.starts_at, '%H:%M') }}{% endcall %}",
    ),
    (
        "events/form.html",
        "{% call(f) form_with(model=event) %}{{ f.error_messages() }}{{ f.datetime_field('starts_at', min=event.announced_at) }}{{ f.date_field('starts_at') }}\
         {{ f.time_zone_select('time_zone', priority=['Europe/Istanbul', 'Asia/Tokyo']) }}{{ f.date_select('day', prompt=true) }}{% endcall %}",
    ),
    ("event_mailer/news.text", "It starts at {{ l(event.starts_at, '%H:%M') }} in {{ time_zone }}."),
];

fn application(root: &Path) -> Application {
    for (file, content) in FILES {
        let path = root.join("app/views").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(root.join("config/settings.toml"), "time_zone = \"Europe/Istanbul\"\n[cache]\nstore = \"memory\"\n").unwrap();
    Application::with_config(Config::load_from(root, Environment::Test).unwrap())
        .migrations(vec![Box::new(CreateEvents)])
        .job::<TellJob>()
        .routes(|r| {
            r.resources::<EventsController>("events");
        })
}

async fn site(test: &str) -> (TempDir, TestClient) {
    let root = TempDir::new().unwrap();
    let app = application(root.path()).database(support::database(test).await);
    let client = TestClient::build(app).await.unwrap();
    (root, client)
}

fn at(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

#[tokio::test]
async fn people_have_clocks() {
    let (_root, client) = site("time_people_have_clocks").await;
    let there = client.new_session();
    there.set_cookie("time_zone", "America/New_York");

    let created = client.post_form("/events", &[("event[starts_at]", "2026-12-24T09:00"), ("event[time_zone]", "Asia/Tokyo")]).await;
    created.assert_redirected_to("/events/1");
    let event = Event::first(client.db()).await.unwrap().unwrap();
    assert_eq!((event.starts_at, event.time_zone), (Some(at("2026-12-24T06:00:00Z")), Tz::Asia__Tokyo));

    let shown = "24 Dec 09:00|09:00 +03|<time datetime=\"2026-12-24T06:00:00Z\">December 24, 2026 09:00</time>||Europe/Istanbul|09:00";
    let page = client.get("/events/1").await;
    assert_eq!(page.body, shown);
    let shown = "24 Dec 01:00|01:00 EST|<time datetime=\"2026-12-24T06:00:00Z\">December 24, 2026 01:00</time>||America/New_York|01:00";
    let other = there.get("/events/1").await;
    assert_eq!(other.body, shown, "a part that is cached is so for each zone");
    assert_ne!(page.header("etag"), other.header("etag"));

    // The job has the clocks of whoever has caused it.
    there.post_form("/events", &[("event[starts_at]", "2026-12-24T01:00"), ("event[time_zone]", "Asia/Tokyo")]).await.assert_redirect();
    client.app().jobs().perform_enqueued().await.unwrap();
    let texts: Vec<String> = client.app().mailer().deliveries().into_iter().filter_map(|mail| mail.text_body).collect();
    let (istanbul, tokyo) = ("It starts at 09:00 in Europe/Istanbul.", "It starts at 15:00 in Asia/Tokyo.");
    assert_eq!(texts, [istanbul, tokyo, "It starts at 01:00 in America/New_York.", tokyo]);
}

#[tokio::test]
async fn forms() {
    let (_root, client) = site("time_forms").await;
    let create = async |starts_at: &str, day: &str, zone: &str| {
        let fields =
            [("event[starts_at]", starts_at), ("event[announced_at]", "2026-12-24T09:00"), ("event[day]", day), ("event[time_zone]", zone)];
        client.post_form("/events", &fields).await
    };
    let page = create("2026-12-24T08:59", "2026-12-24", "Nowhere").await;
    page.assert_status(422)
        .assert_contains("Starts at must be greater than December 24, 2026 09:00")
        .assert_contains("Time zone is not included in the list")
        .assert_contains(
            "type=\"datetime-local\" name=\"event[starts_at]\" id=\"event_starts_at\" value=\"2026-12-24T08:59\" min=\"2026-12-24T09:00\"",
        )
        .assert_contains("type=\"date\" name=\"event[starts_at]\" id=\"event_starts_at\" value=\"2026-12-24\"");
    create("whenever", "2026-12-24", "Asia/Tokyo")
        .await
        .assert_status(422)
        .assert_contains("Starts at is invalid")
        .assert_contains("value=\"whenever\"");
    // Shortly after midnight, when it's still the day before in UTC.
    create("2026-12-25T00:30", "2026-12-25", "Asia/Tokyo").await.assert_redirect();
    create("2026-12-25T00:30", "2026-12-26", "Asia/Tokyo")
        .await
        .assert_contains("Day must be less than or equal to December 25, 2026 00:30");
    create("2026-12-24T22:30:15-01:00", "2026-12-25", "Asia/Tokyo").await.assert_redirect();
    let last = Event::last(client.db()).await.unwrap().unwrap();
    let written = Event::where_eq("starts_at", "2026-12-25T02:30:15");
    assert_eq!(
        client.app().scope(async { Event::where_eq("starts_at", "2026-12-25 02:30:15").count(client.db()).await }).await.unwrap(),
        1
    );
    assert_eq!(written.count(client.db()).await.unwrap(), 1, "queries take what forms do");
    assert_eq!(last.starts_at, Some(at("2026-12-24T23:30:15Z")), "scripts may say which zone they mean");

    // Chosen piece by piece.
    let create = async |day: [&str; 3]| {
        let day = day.iter().enumerate().map(|(i, text)| (format!("event[day({}i)]", i + 1), *text));
        let time = [("1d", "2026"), ("2d", "12"), ("3d", "24"), ("4i", "09"), ("5i", "30")];
        let time = time.map(|(piece, text)| (format!("event[starts_at({piece})]"), text));
        let fields: Vec<(String, &str)> = day.chain(time).chain([("event[time_zone]".to_string(), "Asia/Tokyo")]).collect();
        client.post_form("/events", &fields.iter().map(|(name, text)| (name.as_str(), *text)).collect::<Vec<_>>()).await
    };
    create(["2026", "12", "9"]).await.assert_redirect();
    create(["", "", ""]).await.assert_redirect();
    let last: Vec<(Option<NaiveDate>, Option<DateTime<Utc>>)> =
        Event::query().order("id DESC").limit(2).pluck(client.db(), "day, starts_at").await.unwrap();
    let starts_at = Some(at("2026-12-24T06:30:00Z"));
    assert_eq!(last, [(None, starts_at), (NaiveDate::from_ymd_opt(2026, 12, 9), starts_at)]);
    for (day, chosen) in [(["2026", "2", "31"], ["2026", "February", "31"]), (["2026", "", "9"], ["2026", "Month", "9"])] {
        let page = create(day).await.assert_status(422).assert_contains("Day is invalid");
        for (piece, text) in ["Year", "Month", "Day"].iter().zip(chosen) {
            let list = page.body.split(&format!("aria-label=\"Day: {piece}\">")).nth(1).unwrap().split("</select>").next().unwrap();
            let shown = list.split(" selected>").nth(1).or(list.split('>').nth(1)).unwrap().split('<').next().unwrap();
            assert_eq!(shown, text, "{piece} in {list}");
        }
    }

    let form = client.get("/events/new").await;
    let first = "<option value=\"Europe/Istanbul\">(GMT+03:00) Europe/Istanbul</option><option value=\"Asia/Tokyo\">(GMT+09:00) Asia/Tokyo</option>";
    let form = form.assert_contains(first).assert_contains("<option value=\"UTC\" selected>(GMT+00:00) UTC</option>");
    assert_eq!(form.body.matches("value=\"Asia/Tokyo\"").count(), 1);
}

#[tokio::test]
async fn settings() {
    let root = TempDir::new().unwrap();
    application(root.path());
    std::fs::write(root.path().join("config/settings.toml"), "time_zone = \"istanbul\"").unwrap();
    let error = Config::load_from(root.path(), Environment::Test).unwrap_err().to_string();
    assert!(error.ends_with("time_zone: there is no time zone \"istanbul\", did you mean \"Europe/Istanbul\"?"), "{error}");
    assert_eq!(Config::defaults(Environment::Production).time_zone, Tz::UTC);
}

#[tokio::test]
async fn days_begin_somewhere() {
    let (_root, client) = site("time_days_begin_somewhere").await;
    let there = client.new_session();
    there.set_cookie("time_zone", "America/New_York");
    client.travel_to(at("2026-12-24T03:00:00Z"));
    Event::create(client.db(), Event { starts_at: Some(now()), time_zone: Tz::Asia__Tokyo, ..Event::default() }).await.unwrap();
    assert_eq!(client.get("/events").await.body, "1 on 2026-12-24 in Europe/Istanbul");
    assert_eq!(there.get("/events").await.body, "1 on 2026-12-23 in America/New_York");
    client.travel(18.hours());
    assert_eq!(client.get("/events").await.body, "0 on 2026-12-25 in Europe/Istanbul");
    assert_eq!(there.get("/events").await.body, "0 on 2026-12-24 in America/New_York");
    there.set_cookie("time_zone", "Nowhere");
    assert_eq!(there.get("/events").await.body, "0 on 2026-12-25 in Europe/Istanbul");
}

#[tokio::test]
async fn travelling() {
    let root = TempDir::new().unwrap();
    let app = application(root.path()).database(support::database("time_travelling").await).configure(|config| {
        config.session.max_age = Some(3600);
        config.jobs.adapter = noolara::jobs::Adapter::Async;
    });
    let app = app.routes(|r| {
        r.get("/visit", |c: Context| async move {
            let count = c.session_get::<u32>("count").unwrap_or_default() + 1;
            c.session_set("count", count);
            c.set_cookie(SetCookie::new("seen", "yes").with_options(CookieOptions::new().expires_in(2.weeks())));
            let made = c.cache().fetch("made", 1.hour(), async || Ok(now())).await?;
            Ok(Response::text(format!("{count} {} {}", c.cookie("seen").unwrap_or_default(), (now() - made).num_minutes())))
        });
        r.get("/try", |c: Context| async move {
            c.rate_limit(1, 3.minutes()).await?;
            Ok(Response::text("ok"))
        });
    });
    let client = TestClient::build(app).await.unwrap();
    let visit = async || client.get("/visit").await.assert_ok().body.clone();

    let start = at("2030-01-01T00:00:00Z");
    client.travel_to(start);
    assert_eq!((now(), 1.hour().ago(), today().to_string().as_str()), (start, start - 1.hour(), "2030-01-01"));
    let event = Event::create(client.db(), Event { starts_at: Some(1.day().from_now()), time_zone: Tz::Asia__Tokyo, ..Event::default() })
        .await
        .unwrap();
    assert_eq!(event.created_at, start);
    assert!(event.starts_at.unwrap().is_tomorrow());

    assert_eq!([visit().await, visit().await], ["1 yes 0", "2 yes 0"]);
    client.travel(50.minutes());
    assert_eq!(visit().await, "3 yes 50");
    client.travel(50.minutes());
    assert_eq!(visit().await, "4 yes 0", "the session lasts longer if it's used, and the cache doesn't");
    client.travel(61.minutes());
    assert_eq!(visit().await, "1 yes 0");
    client.travel(2.weeks());
    assert_eq!(client.cookie("seen"), None);

    client.get("/try").await.assert_ok();
    client.get("/try").await.assert_status(429);
    client.travel(3.minutes());
    client.get("/try").await.assert_ok();

    let token = event.signed_id("invitation", 1.day()).unwrap();
    assert!(Event::find_signed(client.db(), "invitation", &token).await.unwrap().is_some());
    client.app().jobs().clear_enqueued();
    TellJob { event_id: event.id.required().unwrap() }.perform_in(1.day()).await.unwrap();
    assert_eq!(client.app().jobs().work_off().await.unwrap(), 0);
    client.travel(1.day() + 1.second());
    assert!(Event::find_signed(client.db(), "invitation", &token).await.unwrap().is_none());
    assert_eq!(client.app().jobs().work_off().await.unwrap(), 1);

    client.travel_back();
    assert!((Utc::now() - now()).abs() < 1.minute());
    client.freeze_time();
    let frozen = now();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert_eq!(now(), frozen);
}
