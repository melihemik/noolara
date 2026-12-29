//! Column types, transactions and errors on the real database. Runs on SQLite by default; set
//! `TEST_DATABASE_URL` (and the matching cargo features) for PostgreSQL or MySQL.

mod support;

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use noolara::prelude::*;
use noolara::record::db::Dialect;
use noolara::record::{Json, Migrator};
use noolara::{Error, Result, values};
use rust_decimal::Decimal;
use std::time::Duration;
use uuid::Uuid;

#[derive(Default, Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Settings {
    theme: String,
    limits: Vec<i64>,
}

/// One column of every type.
#[derive(Model, Debug, Clone, Default, PartialEq, serde::Serialize)]
#[model(table = "things")]
pub struct Thing {
    pub id: Option<i64>,
    pub name: String,
    pub body: Option<String>,
    pub small: i16,
    pub count: i64,
    pub ratio: f64,
    pub price: Decimal,
    pub exact: Option<Decimal>,
    pub active: bool,
    pub starts_at: Option<DateTime<Utc>>,
    pub day: Option<NaiveDate>,
    pub opens: Option<NaiveTime>,
    pub data: Vec<u8>,
    pub tags: Vec<String>,
    pub settings: Json<Settings>,
    pub token: Option<Uuid>,
}
impl Model for Thing {}

struct CreateThings;
impl Migration for CreateThings {
    fn version(&self) -> &'static str {
        "20260101000000"
    }
    fn name(&self) -> &'static str {
        "CreateThings"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("things", |t| {
            t.string("name").not_null().unique();
            t.text("body");
            t.column("small", ColumnType::SmallInt).not_null().default(0);
            t.bigint("count").not_null().default(0);
            t.float("ratio").not_null().default(0.5);
            t.column("price", ColumnType::Decimal(Some((10, 2)))).not_null().default("0.00".parse::<Decimal>().unwrap());
            t.decimal("exact");
            t.boolean("active").not_null().default(true);
            t.datetime("starts_at");
            t.date("day");
            t.time("opens");
            t.binary("data").not_null();
            t.json("tags").not_null();
            t.json("settings").not_null();
            t.uuid("token");
        });
        s.create_table("parts", |t| {
            t.string("label").not_null();
            t.references("thing").not_null();
        });
    }
}

async fn setup(test: &str) -> Db {
    let db = support::database(test).await;
    let migrations: Vec<Box<dyn Migration>> = vec![Box::new(CreateThings)];
    Migrator::new(&db, &migrations).migrate().await.unwrap();
    db
}

fn micros(n: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_micros(n).unwrap()
}

fn sample() -> Thing {
    Thing {
        name: "Çay bardağı ☕".into(),
        body: Some("satır 1\nsatır 2 'tırnaklı' \"ve\" ? işaretli".into()),
        small: -7,
        count: 9_007_199_254_740_993,
        ratio: 0.1,
        price: "1234567.89".parse().unwrap(),
        exact: Some("0.1".parse().unwrap()),
        active: false,
        starts_at: Some(micros(1_709_164_799_123_456)),
        day: NaiveDate::from_ymd_opt(2024, 2, 29),
        opens: NaiveTime::from_hms_opt(23, 59, 1),
        data: vec![0, 255, 39, 63],
        tags: vec!["sıcak".into(), "cam".into()],
        settings: Json(Settings { theme: "koyu".into(), limits: vec![1, 2, 3] }),
        token: Some(Uuid::from_u128(0x1234_5678_9abc_def0_1122_3344_5566_7788)),
        ..Default::default()
    }
}

#[tokio::test]
async fn every_column_type_survives_a_roundtrip() {
    let db = setup("types").await;
    let mut thing = sample();
    thing.save(&db).await.unwrap();
    let loaded = Thing::find(&db, thing.id.unwrap()).await.unwrap();
    assert_eq!(loaded, thing);

    // ... and through an UPDATE that clears the optional ones
    thing.body = None;
    thing.exact = None;
    thing.starts_at = None;
    thing.day = None;
    thing.opens = None;
    thing.token = None;
    thing.active = true;
    thing.save(&db).await.unwrap();
    assert_eq!(Thing::find(&db, thing.id.unwrap()).await.unwrap(), thing);
}

#[tokio::test]
async fn values_filter_by_their_own_type() {
    let db = setup("filters").await;
    let mut thing = sample();
    thing.save(&db).await.unwrap();
    let mut other = Thing { name: "other".into(), starts_at: Some(micros(0)), price: "5.00".parse().unwrap(), ..Default::default() };
    other.save(&db).await.unwrap();

    async fn names(q: Query<Thing>, db: &Db) -> Vec<String> {
        q.order_asc("id").pluck(db, "name").await.unwrap()
    }
    let me = vec![thing.name.clone()];
    assert_eq!(names(Thing::where_eq("price", thing.price), &db).await, me);
    assert_eq!(names(Thing::query().where_gt("price", Decimal::from(100)), &db).await, me);
    assert_eq!(names(Thing::query().where_gt("price", 100), &db).await, me);
    assert_eq!(names(Thing::query().where_gt("price", 99.5), &db).await, me);
    assert_eq!(names(Thing::where_eq("starts_at", thing.starts_at), &db).await, me);
    assert_eq!(names(Thing::query().where_lt("starts_at", micros(10)), &db).await, vec!["other"]);
    assert_eq!(names(Thing::where_eq("day", thing.day), &db).await, me);
    assert_eq!(names(Thing::where_eq("opens", thing.opens), &db).await, me);
    assert_eq!(names(Thing::where_eq("token", thing.token), &db).await, me);
    assert_eq!(names(Thing::where_eq("active", false), &db).await, vec![thing.name.clone(), "other".into()]);
    assert_eq!(names(Thing::where_eq("day", None::<NaiveDate>), &db).await, vec!["other"]);

    // The same SQL with differently typed values must not share a prepared statement.
    for value in values![4, 4.5, Decimal::new(45, 1)] {
        assert_eq!(Thing::query().filter("ratio * 10 < ?", vec![value]).count(&db).await.unwrap(), 2);
    }
    // NULL parameters in raw SQL
    assert_eq!(
        db.scalar::<i64>("SELECT COUNT(*) FROM things WHERE COALESCE(?, name) = ?", &values![None::<String>, "other"]).await.unwrap(),
        1
    );
}

#[tokio::test]
async fn aggregates_are_readable() {
    let db = setup("aggregates").await;
    for (name, price, count) in [("a", "1.10", 1), ("b", "2.20", 2), ("c", "3.30", 4)] {
        Thing::create(&db, Thing { name: name.into(), price: price.parse().unwrap(), count, ..Default::default() }).await.unwrap();
    }
    assert_eq!(Thing::query().sum::<Decimal>(&db, "price").await.unwrap(), "6.60".parse::<Decimal>().unwrap());
    assert_eq!(Thing::query().sum::<i64>(&db, "count").await.unwrap(), 7);
    let average = Thing::query().average::<f64>(&db, "count").await.unwrap().unwrap();
    assert!((average - 7.0 / 3.0).abs() < 0.001, "{average}");
    assert_eq!(Thing::query().maximum::<Decimal>(&db, "price").await.unwrap(), Some("3.30".parse().unwrap()));
    assert_eq!(Thing::query().none().sum::<i64>(&db, "count").await.unwrap(), 0);
}

#[tokio::test]
async fn constraint_violations_have_their_own_errors() {
    let db = setup("constraints").await;
    Thing::create(&db, sample()).await.unwrap();
    let duplicate = Thing::create(&db, sample()).await.unwrap_err();
    assert!(matches!(duplicate, Error::RecordNotUnique(_)), "{duplicate:?}");
    assert_eq!(duplicate.status(), 409);
    let orphan = db.execute("INSERT INTO parts (label, thing_id) VALUES (?, ?)", &values!["x", 999]).await.unwrap_err();
    assert!(matches!(orphan, Error::InvalidForeignKey(_)), "{orphan:?}");
    let missing = db.execute("INSERT INTO parts (label, thing_id) VALUES (?, ?)", &values![None::<String>, 1]).await.unwrap_err();
    assert!(matches!(missing, Error::NotNullViolation(_)), "{missing:?}");
    let invalid = db.fetch_all("SELECT nope FROM things", &[]).await.unwrap_err();
    assert!(matches!(&invalid, Error::StatementInvalid { sql, .. } if sql.contains("nope")), "{invalid:?}");
}

#[tokio::test]
async fn a_failed_write_can_be_undone_inside_a_transaction() {
    let db = setup("savepoints").await;
    let id = db
        .transaction(|tx| async move {
            let first = Thing::create(&tx, sample()).await?;
            // PostgreSQL refuses every further statement after an error, unless a savepoint undoes it.
            let duplicate = tx.transaction(|tx| async move { Thing::create(&tx, sample()).await }).await;
            assert!(matches!(duplicate, Err(Error::RecordNotUnique(_))));
            tx.execute("INSERT INTO parts (label, thing_id) VALUES (?, ?)", &values!["lid", first.id]).await?;
            Ok(first.id.unwrap())
        })
        .await
        .unwrap();
    assert_eq!(db.scalar::<i64>("SELECT COUNT(*) FROM parts WHERE thing_id = ?", &values![id]).await.unwrap(), 1);
    assert_eq!(Thing::count(&db).await.unwrap(), 1);

    let undone: Result<()> = db
        .transaction(|tx| async move {
            tx.execute("DELETE FROM parts", &[]).await?;
            Err(Error::msg("never mind"))
        })
        .await;
    assert!(undone.is_err());
    assert_eq!(db.scalar::<i64>("SELECT COUNT(*) FROM parts", &[]).await.unwrap(), 1);
}

async fn add_one(db: &Db, id: i64) -> Result<()> {
    db.execute("UPDATE steps SET n = n + 1 WHERE id = ?", &[id.into()]).await.map(|_| ())
}

/// Change the row 1, and the row 2 when `other` has that one and waits for the first. MySQL doesn't
/// give up the transaction that has changed more, and PostgreSQL not the one that came last.
async fn cross<T: Send + 'static>(db: &Db, other: impl Future<Output = T> + Send + 'static) -> T {
    let work = db.transaction(|tx| async move {
        for id in [1, 3, 4, 5] {
            add_one(&tx, id).await?;
        }
        let other = tokio::spawn(other);
        tokio::time::sleep(Duration::from_millis(300)).await;
        add_one(&tx, 2).await?;
        Ok(other)
    });
    work.await.unwrap().await.unwrap()
}

#[tokio::test]
async fn deadlocks() {
    if !support::is_server() {
        return; // In SQLite only one can write at a time.
    }
    let db = support::database("database_deadlocks").await;
    let rows: Vec<String> = (1..=200).map(|id| format!("({id}, 0)")).collect();
    db.execute_batch("CREATE TABLE steps (id INT PRIMARY KEY, n INT NOT NULL)").await.unwrap();
    db.execute(&format!("INSERT INTO steps (id, n) VALUES {}", rows.join(", ")), &[]).await.unwrap();

    // Nothing of a statement alone has happened, so it's tried again.
    let both = match db.dialect() {
        Dialect::MySql => "UPDATE steps SET n = n + 10 WHERE id IN (1, 2) ORDER BY id DESC",
        _ => {
            "WITH first AS (SELECT id FROM steps WHERE id IN (1, 2) ORDER BY id DESC FOR UPDATE)
             UPDATE steps SET n = n + 10 WHERE id IN (SELECT id FROM first)"
        }
    };
    let alone = db.clone();
    let changed = cross(&db, async move { alone.execute(both, &[]).await }).await.unwrap();
    assert_eq!(changed.rows_affected, 2);
    let numbers: Vec<i64> = Query::<()>::table("steps").order("id").limit(3).pluck(&db, "n").await.unwrap();
    assert_eq!(numbers, [11, 11, 1]);

    // Only the application knows what else belongs to a transaction.
    let several = db.clone();
    let work = async move {
        let work = several.transaction(|tx| async move {
            add_one(&tx, 2).await?;
            add_one(&tx, 1).await
        });
        work.await
    };
    let error = cross(&db, work).await.unwrap_err();
    assert!(matches!(&error, Error::Deadlocked(message) if message.contains("\n  in: UPDATE steps SET")), "{error:?}");

    let other = db.clone();
    let work = db.transaction(|tx| async move {
        add_one(&tx, 1).await?;
        let impatient = async move { other.fetch_all("SELECT n FROM steps WHERE id = 1 FOR UPDATE NOWAIT", &[]).await };
        Ok(tokio::spawn(impatient).await.unwrap())
    });
    let error = work.await.unwrap().unwrap_err();
    assert!(matches!(&error, Error::LockTimeout(message) if message.contains("NOWAIT")), "{error:?}");
}

#[cfg(any(feature = "postgres", feature = "mysql"))]
#[tokio::test]
async fn an_unreachable_server_is_reported_as_such() {
    let url = if cfg!(feature = "postgres") { "postgres://u:secret@127.0.0.1:1/x" } else { "mysql://u:secret@127.0.0.1:1/x" };
    let options = noolara::record::db::PoolOptions { acquire_timeout: std::time::Duration::from_millis(300), ..Default::default() };
    let error = Db::connect_with(url, options).await.unwrap_err().to_string();
    assert!(error.to_lowercase().contains("refused"), "{error}");
}

#[tokio::test]
async fn introspection() {
    let db = setup("introspection").await;
    assert_eq!(db.tables().await.unwrap(), vec!["parts", "schema_migrations", "things"]);
    assert!(db.table_exists("things").await.unwrap());
    assert!(!db.table_exists("nothing").await.unwrap());
}

#[tokio::test]
async fn native_types_of_the_server_are_readable() {
    let db = support::database("native").await;
    match db.dialect() {
        Dialect::Sqlite => {
            let row = db.fetch_one("SELECT 1 AS a, 1.5 AS b, 'x' AS c, x'00ff' AS d, NULL AS e", &[]).await.unwrap();
            assert_eq!(row.values(), values![1, 1.5, "x", vec![0u8, 255], None::<i64>]);
        }
        Dialect::Postgres => {
            db.execute("CREATE TYPE mood AS ENUM ('sad', 'ok')", &[]).await.unwrap();
            let row = db
                .fetch_one(
                    "SELECT 'ok'::mood AS mood, ARRAY['a', NULL, 'b'] AS list, ARRAY[1, 2] AS ints, '1 day 02:03:04'::interval AS wait, \
                     '12.34'::money AS cash, 5::int2 AS small, 2.5::float4 AS f, '2024-01-02 03:04:05'::timestamp AS ts, \
                     '{\"a\": 1}'::json AS j, to_tsvector('simple', 'fat cat') AS v, 'x'::char(3) AS c, version() AS server",
                    &[],
                )
                .await
                .unwrap();
            assert_eq!(row.get_as::<String>("mood").unwrap(), "ok");
            assert_eq!(row.get("list").unwrap().to_json(), serde_json::json!(["a", null, "b"]));
            assert_eq!(row.get_as::<Vec<i64>>("ints").unwrap(), vec![1, 2]);
            assert_eq!(row.get_as::<String>("wait").unwrap(), "1 day 02:03:04");
            assert_eq!(row.get_as::<Decimal>("cash").unwrap().to_string(), "12.34");
            assert_eq!(row.get_as::<i64>("small").unwrap(), 5);
            assert_eq!(row.get_as::<f64>("f").unwrap(), 2.5);
            assert_eq!(row.get_as::<DateTime<Utc>>("ts").unwrap().to_rfc3339(), "2024-01-02T03:04:05+00:00");
            assert_eq!(row.get_as::<serde_json::Value>("j").unwrap()["a"], 1);
            assert!(matches!(row.get("v"), Some(Value::Bytes(_))));
            assert!(row.get_as::<String>("server").unwrap().starts_with("PostgreSQL"));
        }
        Dialect::MySql => {
            db.execute_batch(
                "CREATE TABLE n (e ENUM('sad','ok'), s SET('a','b'), t TINYINT, tu TINYINT UNSIGNED, b BIT(8), y YEAR, big BIGINT UNSIGNED, \
                 f FLOAT, d TIME, ts TIMESTAMP(6) NULL, j JSON, bin VARBINARY(9), c CHAR(3), tt TINYTEXT, m MEDIUMINT);
                 INSERT INTO n VALUES ('ok', 'a,b', -5, 200, b'101', 2024, 18446744073709551615, 2.5, '-30:00:00', \
                 '2024-01-02 03:04:05.5', '{\"a\": 1}', x'00ff', 'x', 'tiny', -8388608)",
            )
            .await
            .unwrap();
            let row = db.fetch_one("SELECT * FROM n", &[]).await.unwrap();
            assert_eq!(row.get_as::<String>("e").unwrap(), "ok");
            assert_eq!(row.get_as::<String>("s").unwrap(), "a,b");
            assert_eq!(row.get_as::<i64>("t").unwrap(), -5);
            assert_eq!(row.get_as::<i64>("tu").unwrap(), 200);
            assert_eq!(row.get_as::<i64>("b").unwrap(), 5);
            assert_eq!(row.get_as::<i64>("y").unwrap(), 2024);
            assert_eq!(row.get_as::<Decimal>("big").unwrap().to_string(), "18446744073709551615");
            assert_eq!(row.get_as::<f64>("f").unwrap(), 2.5);
            assert_eq!(row.get_as::<String>("d").unwrap(), "-30:00:00");
            assert_eq!(row.get_as::<DateTime<Utc>>("ts").unwrap().to_rfc3339(), "2024-01-02T03:04:05.500+00:00");
            assert_eq!(row.get_as::<serde_json::Value>("j").unwrap()["a"], 1);
            assert_eq!(row.get_as::<Vec<u8>>("bin").unwrap(), vec![0, 255]);
            assert_eq!(row.get_as::<String>("tt").unwrap(), "tiny");
            assert_eq!(row.get_as::<i64>("m").unwrap(), -8388608);
        }
    }
}

#[tokio::test]
async fn scripts_run_as_written() {
    let db = setup("scripts").await;
    let trigger = match db.dialect() {
        Dialect::Sqlite => {
            "CREATE TRIGGER t1 AFTER INSERT ON things BEGIN INSERT INTO log VALUES ('a;b?'); INSERT INTO log VALUES ('c'); END;"
        }
        Dialect::Postgres => {
            "CREATE FUNCTION f() RETURNS trigger AS $$ BEGIN INSERT INTO log VALUES ('a;b?'); INSERT INTO log VALUES ('c'); RETURN NEW; END; $$ \
             LANGUAGE plpgsql; CREATE TRIGGER t1 AFTER INSERT ON things FOR EACH ROW EXECUTE FUNCTION f();"
        }
        Dialect::MySql => {
            "CREATE TRIGGER t1 AFTER INSERT ON things FOR EACH ROW BEGIN INSERT INTO log VALUES ('a;b?'); INSERT INTO log VALUES ('c'); END;"
        }
    };
    db.execute_batch("CREATE TABLE log (line VARCHAR(20)); -- one; two\n INSERT INTO log VALUES ('start');").await.unwrap();
    db.execute_batch(trigger).await.unwrap();
    Thing::create(&db, sample()).await.unwrap();
    let lines: Vec<String> = db.fetch_all("SELECT line FROM log", &[]).await.unwrap().iter().map(|r| r.get_as("line").unwrap()).collect();
    assert_eq!(lines, vec!["start", "a;b?", "c"]);
}

/// Not even one that is given back at this moment. SQLite would leave a second file next to its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_leaves_no_connection_open() {
    let url = support::database("closing").await.url().to_string();
    for round in 0..100 {
        let db = Db::connect(&url).await.unwrap();
        db.scalar::<i64>("SELECT 1", &[]).await.unwrap();
        db.close().await;
        assert_eq!(db.pool_stats().0, 0, "in round {round}");
    }
}

/// Rust allows letters of all languages in names, and databases do too.
#[derive(Model, Debug, Clone, Default, PartialEq, serde::Serialize)]
#[model(table = "kişiler")]
struct Kişi {
    id: Option<i64>,
    #[validates(presence, uniqueness)]
    adı: String,
    yaş: i64,
}
impl Model for Kişi {}

struct CreateKişiler;
impl Migration for CreateKişiler {
    fn version(&self) -> &'static str {
        "20260102000000"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("kişiler", |t| {
            t.string("adı").not_null().unique();
            t.integer("yaş").not_null().default(0);
            t.check_constraint("yaş >= 0");
        });
    }
}

#[tokio::test]
async fn names_in_other_languages() {
    let db = support::database("names").await;
    let migrations: Vec<Box<dyn Migration>> = vec![Box::new(CreateKişiler)];
    Migrator::new(&db, &migrations).migrate().await.unwrap();
    for (adı, yaş) in [("Şule", 31), ("Çınar", 9), ("Öykü", 18)] {
        Kişi::create(&db, Kişi { adı: adı.into(), yaş, ..Default::default() }).await.unwrap();
    }
    let names = async |query: Query<Kişi>| query.pluck::<String>(&db, "adı").await.unwrap();
    let all = Kişi::query;
    assert_eq!(names(all().filter("yaş >= ? AND adı <> ?", values![18, "Şule"])).await, ["Öykü"]);
    assert_eq!(names(all().order("yaş DESC").limit(2)).await, ["Şule", "Öykü"]);
    assert_eq!(names(all().where_in("adı", ["Şule", "Çınar"]).order("yaş")).await, ["Çınar", "Şule"]);
    assert_eq!(names(all().filter("yaş < ?", [20]).annotate("kaç yaşında? /*/ neden?").order("yaş")).await, ["Çınar", "Öykü"]);
    assert_eq!(all().sum::<i64>(&db, "yaş").await.unwrap(), 58);
    let mut kişi = Kişi::find_by(&db, "adı", "Çınar").await.unwrap().unwrap();
    kişi.yaş += 1;
    kişi.save(&db).await.unwrap();
    assert_eq!(Kişi::find(&db, 2).await.unwrap(), kişi);
    let twice = Kişi { adı: "Şule".into(), ..Default::default() }.save(&db).await.unwrap_err();
    assert_eq!(twice.to_string(), "Validation failed: Adı has already been taken");
    let refused = db.execute("UPDATE kişiler SET yaş = ? WHERE adı = ?", &values![-1, "Şule"]).await;
    assert!(matches!(refused, Err(Error::CheckViolation(_))), "{refused:?}");
    assert_eq!(db.tables().await.unwrap().iter().filter(|name| *name == "kişiler").count(), 1);
}

#[tokio::test]
async fn prepared_statements_notice_changed_tables() {
    let db = support::database("prepared").await;
    db.execute("CREATE TABLE parts (label VARCHAR(20))", &[]).await.unwrap();
    let all = async |db: &Db| db.fetch_all("SELECT * FROM parts", &[]).await;
    db.execute("INSERT INTO parts (label) VALUES ('a')", &[]).await.unwrap();
    // Prepare the statement on every connection of the pool.
    let prepare = async || {
        let held = (0..4).map(|_| db.transaction(|tx| async move { tx.fetch_all("SELECT * FROM parts", &[]).await }));
        for transaction in held {
            transaction.await.unwrap();
        }
        futures_util::future::join_all((0..8).map(|_| all(&db))).await
    };
    let before = prepare().await.remove(0).unwrap()[0].values().len();
    db.execute("ALTER TABLE parts ADD COLUMN color VARCHAR(20)", &[]).await.unwrap();
    for rows in futures_util::future::join_all((0..8).map(|_| all(&db))).await {
        assert_eq!(rows.unwrap()[0].values().len(), before + 1);
    }
    db.execute("ALTER TABLE parts DROP COLUMN color", &[]).await.unwrap();
    // Inside a transaction there may be one error, but not a second one.
    let inside = async || db.transaction(|tx| async move { tx.fetch_all("SELECT * FROM parts", &[]).await }).await;
    let results = futures_util::future::join_all((0..8).map(|_| inside())).await;
    assert!(results.iter().flatten().all(|rows| rows[0].values().len() == before));
    for _ in 0..8 {
        if let Err(e) = inside().await {
            assert!(e.to_string().contains("cached plan"), "{e}");
        }
    }
    assert_eq!(inside().await.unwrap()[0].values().len(), before);
}
