//! Attributes that only the application can read.

mod support;

use noolara::config::{Config, Environment};
use noolara::prelude::*;
use noolara::record::{Encryption, Json, Migrator};
use noolara::support::time::with_zone;
use noolara::testing::TestClient;
use std::sync::Mutex;

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Doctor {
    id: Id,
    email: String,
    #[encrypts(deterministic)]
    #[normalizes(upcase)]
    licence: String,
    patients: HasMany<Patient>,
}
impl Model for Doctor {}

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Patient {
    id: Id,
    #[encrypts(deterministic)]
    #[normalizes(strip, downcase)]
    #[validates(presence, uniqueness)]
    email: String,
    #[encrypts]
    #[validates(length(max = 100))]
    history: Option<String>,
    #[encrypts]
    seen_at: Option<DateTime<Utc>>,
    #[encrypts(deterministic)]
    born_on: Option<NaiveDate>,
    #[encrypts]
    weight: Option<Decimal>,
    #[encrypts(deterministic)]
    visits: i64,
    #[encrypts]
    is_insured: bool,
    #[encrypts]
    allergies: Json<Vec<String>>,
    #[encrypts]
    picture: Option<Vec<u8>>,
    doctor_id: Option<i64>,
    doctor: BelongsTo<Doctor>,
    updated_at: Option<DateTime<Utc>>,
}
impl Model for Patient {}

struct CreatePatients;

impl Migration for CreatePatients {
    fn version(&self) -> &'static str {
        "20261224000001"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("doctors", |t| {
            t.string("email").not_null();
            t.text("licence").not_null();
        });
        s.create_table("patients", |t| {
            t.string("email").not_null();
            for name in ["history", "seen_at", "born_on", "weight", "visits", "is_insured", "allergies", "picture"] {
                t.text(name);
            }
            t.references("doctor");
            t.datetime("updated_at");
            t.index(&["email"], true);
        });
    }
}

const KEY: &str = "a key that is only good for these tests";
const OLD_KEY: &str = "the key that was used before that one";

async fn hospital(test: &str) -> Db {
    let db = support::database(&format!("encryption_{test}")).await;
    Migrator::new(&db, &[Box::new(CreatePatients)]).migrate().await.unwrap();
    db.encrypt_with(Encryption::new(KEY).unwrap());
    db
}

fn ada() -> Patient {
    Patient {
        email: " Ada@Example.com".into(),
        history: Some("Çok gizli bir öykü".into()),
        seen_at: "2026-03-29T01:02:03.456789Z".parse().ok(),
        born_on: NaiveDate::from_ymd_opt(1815, 12, 10),
        weight: Some(Decimal::new(5_225, 2)),
        visits: 3,
        is_insured: true,
        allergies: Json(vec!["nuts".into(), "cats".into()]),
        picture: Some(vec![0, 255, 7]),
        ..Default::default()
    }
}

/// What the database has in a column.
async fn stored(db: &Db, table: &str, column: &str) -> Vec<Option<String>> {
    Query::<()>::table(table).order("id").pluck(db, column).await.unwrap()
}

fn assert_encrypted(value: &Option<String>) {
    assert!(value.as_ref().is_some_and(|value| value.starts_with("enc:")), "{value:?}");
}

/// The record as the database has it.
async fn again(db: &Db, patient: &Patient) -> Result<Patient> {
    Patient::find(db, patient.id.required()?).await
}

fn message<T: std::fmt::Debug>(result: Result<T>) -> String {
    result.unwrap_err().to_string()
}

#[tokio::test]
async fn only_the_application_can_read() -> Result<()> {
    let db = hospital("reading").await;
    let mut ada = Patient::create(&db, ada()).await?;
    for column in ["email", "history", "seen_at", "born_on", "weight", "visits", "is_insured", "allergies", "picture"] {
        assert_encrypted(&stored(&db, "patients", column).await[0]);
    }

    // Time zones are for people, not for what is stored.
    let found = with_zone(Tz::Asia__Tokyo, again(&db, &ada)).await?;
    assert_eq!(serde_json::to_value(&found)?, serde_json::to_value(&ada)?);
    assert_eq!((found.email.as_str(), found.history.as_deref()), ("ada@example.com", Some("Çok gizli bir öykü")));
    assert_eq!((found.weight, found.visits, found.is_insured), (Some(Decimal::new(5_225, 2)), 3, true));
    assert_eq!((found.allergies.0.len(), found.picture), (2, Some(vec![0, 255, 7])));

    // Nothing has changed, so nothing is written.
    let before = stored(&db, "patients", "history").await;
    ada = again(&db, &ada).await?;
    assert!(!ada.has_changes());
    ada.visits += 1;
    ada.save(&db).await?;
    assert_eq!(stored(&db, "patients", "history").await, before);
    ada.history = None;
    ada.save(&db).await?;
    assert_eq!(stored(&db, "patients", "history").await, [None]);
    ada.update_column(&db, "history", "Healthy").await?;
    assert_encrypted(&stored(&db, "patients", "history").await[0]);
    ada.visits = 0;
    ada.reload(&db).await?;
    assert_eq!((ada.visits, ada.history.as_deref()), (4, Some("Healthy")));
    ada.lock(&db).await?;
    assert_eq!(ada.history.as_deref(), Some("Healthy"));

    // Also without a value for all of them.
    Patient::insert_all(&db, vec![Patient { email: "bob@example.com".into(), ..Default::default() }]).await?;
    let bob = Patient { email: "Bob@example.com".into(), history: Some("Tired".into()), ..Default::default() };
    Patient::upsert_all(&db, vec![bob], &["email"]).await?;
    assert_eq!(Patient::count(&db).await?, 2);
    let histories = stored(&db, "patients", "history").await;
    histories.iter().for_each(assert_encrypted);
    assert_ne!(histories[0], histories[1]);

    // The rules are about what is meant, not about what is stored.
    let long = Patient { email: "cleo@example.com".into(), history: Some("x".repeat(101)), ..Default::default() };
    assert_eq!(message(Patient::create(&db, long).await), "Validation failed: History is too long (maximum is 100 characters)");
    Ok(())
}

#[tokio::test]
async fn searching() -> Result<()> {
    let db = hospital("searching").await;
    let doctor = Doctor::create(&db, Doctor { email: "who@example.com".into(), licence: "tr-1".into(), ..Default::default() }).await?;
    let ada = doctor.patients().create(&db, ada()).await?;
    let bob = Patient::create(&db, Patient { email: "bob@example.com".into(), visits: 3, ..Default::default() }).await?;

    assert_eq!(Patient::find_by(&db, "email", "ADA@example.com").await?.map(|p| p.id), Some(ada.id.clone()));
    assert_eq!(Patient::where_eq("visits", "3").count(&db).await?, 2);
    assert_eq!(Patient::where_eq("visits", "three").count(&db).await?, 0);
    assert_eq!(Patient::query().where_not("email", "ada@example.com").ids(&db).await?, [bob.id.required()?]);
    let emails = ["bob@example.com", "ada@example.com"];
    assert_eq!(Patient::query().where_in("email", emails).count(&db).await?, 2);
    let ordered = Patient::query().in_order_of("email", emails).pluck::<String>(&db, "email").await?;
    assert_eq!(ordered, emails);
    assert_eq!(Patient::query().in_order_of("visits", Vec::<i64>::new()).count(&db).await?, 0);
    assert!(Patient::query().in_order_of("visits", ["none"]).all(&db).await?.is_empty());
    assert_eq!(Patient::query().where_null("history").ids(&db).await?, [bob.id.required()?]);
    assert_eq!(Patient::query().count_by::<i64>(&db, "visits").await?, [(3, 2)]);
    assert_eq!(Patient::query().count_distinct(&db, "visits").await?, 1);

    // Unique, whatever the database is able to compare.
    let twin = || Patient { email: "Ada@example.com ".into(), ..Default::default() };
    assert_eq!(message(Patient::create(&db, twin()).await), "Validation failed: Email has already been taken");
    let known = Patient::where_eq("email", "ada@example.com").first_or_create(&db, Patient::default()).await?;
    assert_eq!(known.id, ada.id);
    let cleo = Patient::where_eq("email", "cleo@example.com").first_or_create(&db, Patient::default()).await?;
    assert_eq!(again(&db, &cleo).await?.email, "cleo@example.com");

    // Conditions on other tables are those of their models, whichever way they are joined.
    let of_doctor = || Patient::query().joins("doctor").where_eq("doctors.licence", "TR-1");
    assert_eq!(of_doctor().ids(&db).await?, [ada.id.required()?]);
    assert_eq!(Patient::query().where_eq("doctors.licence", "tr-1").joins("doctor").count(&db).await?, 1);
    assert_eq!(Patient::query().joins("doctor").merge(Doctor::where_eq("licence", "tr-1")).count(&db).await?, 1);
    let both: Vec<(String, String, String)> = of_doctor().pluck(&db, "patients.email, doctors.email, doctors.licence").await?;
    assert_eq!(both, [("ada@example.com".into(), "who@example.com".into(), "TR-1".into())]);
    let doctors = Doctor::query().includes("patients").all(&db).await?;
    assert_eq!((doctors[0].licence.as_str(), doctors[0].patients.get()?[0].history.as_deref()), ("TR-1", Some("Çok gizli bir öykü")));

    // Changes without records.
    assert_eq!(Patient::where_eq("email", "BOB@example.com").update_all(&db, &[("history", "New".into()), ("visits", 9.into())]).await?, 1);
    let bob = again(&db, &bob).await?;
    assert_eq!((bob.history.as_deref(), bob.visits), (Some("New"), 9));
    let refused = Patient::query().update_all(&db, &[("visits", "many".into())]).await;
    assert_eq!(message(refused), "`visits` can't be \"many\"");
    Ok(())
}

#[tokio::test]
async fn what_the_database_cant_do() -> Result<()> {
    let db = hospital("limits").await;
    Patient::create(&db, ada()).await?;
    let only_equal = "is encrypted: the database can only tell whether it's equal to something";
    let not_even = "is encrypted differently each time, only #[encrypts(deterministic)] lets it be compared";
    let all = Patient::query;
    for (column, reason) in [("history", not_even), ("email", only_equal), ("patients.email", only_equal)] {
        let expected = format!("`{column}` {only_equal}");
        assert_eq!(message(all().where_contains(column, "a").count(&db).await), expected);
        assert_eq!(message(all().where_gt(column, "a").all(&db).await), expected);
        assert_eq!(message(all().order_desc(column).all(&db).await), expected);
        assert_eq!(message(all().order(column).first(&db).await), expected);
        assert_eq!(message(all().maximum::<String>(&db, column).await), expected);
        assert_eq!(message(all().sum_by::<String, i64>(&db, "visits", column).await), expected);
        if reason == not_even {
            let expected = format!("`{column}` {reason}");
            assert_eq!(message(all().where_eq(column, "a").exists(&db).await), expected);
            assert_eq!(message(all().where_in(column, ["a"]).delete_all(&db).await), expected);
            assert_eq!(message(all().count_by::<String>(&db, column).await), expected);
            assert_eq!(message(all().count_distinct(&db, column).await), expected);
        }
    }
    let through = Doctor::query().joins("patients").where_contains("patients.email", "a").all(&db).await;
    assert_eq!(message(through), format!("`patients.email` {only_equal}"));
    assert_eq!(all().where_null("history").count(&db).await?, 0);
    Ok(())
}

#[tokio::test]
async fn keys_come_and_go() -> Result<()> {
    let db = hospital("keys").await;
    db.encrypt_with(Encryption::new(OLD_KEY)?);
    let old = Patient::create(&db, ada()).await?;
    // Without encryption, long ago.
    let row = [("email", "bob@example.com".into()), ("visits", "1".into()), ("is_insured", "false".into()), ("allergies", "[]".into())];
    Query::<()>::table("patients").insert(&db, &row).await?;

    db.encrypt_with(Encryption::new(KEY)?);
    let reason = "column `email`: it can't be decrypted: none of the keys fits, or somebody has changed it";
    assert_eq!(message(again(&db, &old).await), reason);
    let bob = Patient::query().last(&db).await;
    assert_eq!(message(bob), "column `email`: it isn't encrypted, and encryption.support_unencrypted_data is off");

    let all = Encryption::new(KEY)?.with_previous_key(OLD_KEY)?.support_unencrypted_data(true);
    db.encrypt_with(all);
    let emails = ["ada@example.com", "bob@example.com"];
    for email in emails {
        assert_eq!(Patient::where_eq("email", email).pluck::<String>(&db, "email").await?, [email]);
        let others = Patient::query().where_not("email", email).pluck::<String>(&db, "email").await?;
        assert!(others.len() == 1 && others[0] != email);
        let twin = Patient { email: email.into(), ..Default::default() };
        assert_eq!(message(Patient::create(&db, twin).await), "Validation failed: Email has already been taken");
    }
    assert_eq!(Patient::query().where_in("email", emails).count(&db).await?, 2);
    assert_eq!(Patient::query().where_not_in("email", emails).count(&db).await?, 0);
    let reversed = ["bob@example.com", "ada@example.com"];
    assert_eq!(Patient::query().in_order_of("email", reversed).pluck::<String>(&db, "email").await?, reversed);

    // Whatever somebody is changing in the meantime stays.
    let mut stale = old.clone();
    stale.history = Some("Not saved".into());
    Patient::where_eq("id", old.id).update_all(&db, &[("history", "Newer".into())]).await?;
    stale.encrypt(&db).await?;
    assert_eq!(stale.history.as_deref(), Some("Not saved"));
    Patient::query()
        .find_each(&db, |patient| {
            let db = db.clone();
            async move { patient.encrypt(&db).await }
        })
        .await?;

    db.encrypt_with(Encryption::new(KEY)?);
    let patients = Patient::query().order("id").all(&db).await?;
    assert_eq!(patients.iter().map(|p| p.email.as_str()).collect::<Vec<_>>(), emails);
    assert_eq!((patients[0].history.as_deref(), patients[0].seen_at), (Some("Newer"), old.seen_at));
    assert_eq!((patients[1].history.as_deref(), patients[1].visits), (None, 1));
    assert_eq!(stored(&db, "patients", "history").await[1], None);
    Ok(())
}

static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Logger;

impl log::Log for Logger {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, record: &log::Record) {
        LOG.lock().unwrap().push(record.args().to_string());
    }
    fn flush(&self) {}
}

struct PatientsController;
impl Controller for PatientsController {}
impl Resource for PatientsController {
    async fn create(c: Context) -> Result<Response> {
        let patient = Patient::create(c.db()?, Patient::new_from(&c.params().require("patient")?.permit(&["email", "history"]))?).await?;
        c.json(&patient)
    }
}

#[tokio::test]
async fn applications() -> Result<()> {
    let app = |config: Config, db: Db| {
        let app = Application::with_config(config).migrations(vec![Box::new(CreatePatients)]).database(db);
        app.routes(|r| {
            r.resources::<PatientsController>("patients");
        })
    };
    log::set_logger(&Logger).unwrap();
    log::set_max_level(log::LevelFilter::Debug);

    let mut config = Config::defaults(Environment::Test);
    config.security.filter_parameters.extend(["email".into(), "history".into()]);
    let db = support::database("encryption_app").await.with_query_logging(true);
    let client = TestClient::build(app(config, db)).await?;
    let ada = json!({ "patient": { "email": "ada@example.com", "history": "Confidential" } });
    client.post_json("/patients", &ada).await.assert_status(200).assert_contains("Confidential");
    assert_encrypted(&stored(client.db(), "patients", "history").await[0]);
    let log = LOG.lock().unwrap().join("\n");
    assert!(log.contains("INSERT INTO \"patients\"") || log.contains("INSERT INTO `patients`"), "{log}");
    assert!(log.contains("[ENCRYPTED]") && !log.contains("Confidential") && !log.contains("ada@"), "{log}");

    // An application that doesn't have a key gets to know what to do.
    let mut config = Config::defaults(Environment::Test);
    config.encryption.key.clear();
    let client = TestClient::build(app(config.clone(), support::database("encryption_no_key").await)).await?;
    let missing = "encrypted attributes need encryption.key: `cargo run -- db:encryption:init` makes one up";
    client.post_json("/patients", &ada).await.assert_status(500).assert_contains(missing);
    assert_eq!(Patient::count(client.db()).await?, 0);
    config.encryption.key = "short".into();
    let error = message(app(config, Db::memory().await?).build().await.map(|_| ()));
    assert!(error.contains("the key for encrypted attributes is too short"), "{error}");
    Ok(())
}
