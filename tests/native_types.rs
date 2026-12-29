//! What only PostgreSQL has: enumerations, arrays, addresses and other types of its own. The other
//! databases keep the same fields in other ways. Runs on every database: see `support::database`.

mod support;

use chrono::NaiveDate;
use noolara::prelude::*;
use noolara::record::{Dialect, Migrator};
use noolara::{Error, values};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::net::IpAddr;
use std::ops::{Bound, Range};

/// A database of PostgreSQL, or nothing on the others.
async fn postgres(name: &str) -> Option<Db> {
    let db = support::database(name).await;
    (db.dialect() == Dialect::Postgres).then_some(db)
}

#[tokio::test]
async fn all_types_can_be_read() {
    let Some(db) = postgres("native_read").await else { return };
    db.execute_batch(
        "CREATE EXTENSION citext; CREATE EXTENSION hstore; CREATE EXTENSION ltree;
         CREATE TYPE mood AS ENUM ('sad', 'so ''so''');
         CREATE DOMAIN positive AS int CHECK (VALUE > 0);
         CREATE TYPE place AS (x int, \"the y\" numeric(9, 1), label text);
         CREATE SCHEMA other; CREATE TYPE other.size AS ENUM ('s', 'm');",
    )
    .await
    .unwrap();
    for (literal, kind, expected) in [
        ("sad", "mood", json!("sad")),
        ("m", "other.size", json!("m")),
        ("{sad,NULL,\"so 'so'\"}", "mood[]", json!(["sad", null, "so 'so'"])),
        ("{m,s}", "other.size[]", json!(["m", "s"])),
        ("Ünal", "citext", json!("Ünal")),
        ("{a,B}", "citext[]", json!(["a", "B"])),
        ("{}", "text[]", json!([])),
        ("{a,\"b,\\\"c\\\"\",NULL,\"NULL\"}", "varchar(20)[]", json!(["a", "b,\"c\"", null, "NULL"])),
        ("{{1,2},{3,4}}", "int[]", json!([[1, 2], [3, 4]])),
        ("{{{1},{2}},{{3},{4}}}", "bigint[]", json!([[[1], [2]], [[3], [4]]])),
        ("[0:1]={5,6}", "smallint[]", json!([5, 6])),
        ("{t,f}", "bool[]", json!([true, false])),
        ("{1.5,-0.25}", "float4[]", json!([1.5, -0.25])),
        ("{1.50,NaN}", "numeric[]", json!(["1.50", "NaN"])),
        ("{2026-01-31,infinity}", "date[]", json!(["2026-01-31", chrono::NaiveDate::MAX.to_string()])),
        ("{2026-01-31 10:00:00.25+02}", "timestamptz[]", json!(["2026-01-31T08:00:00.250Z"])),
        ("{\"{\\\"a\\\": [1]}\",\"[]\"}", "jsonb[]", json!([{ "a": [1] }, []])),
        ("{\"{\\\"b\\\": 1, \\\"a\\\": 2}\"}", "json[]", json!([{ "b": 1, "a": 2 }])),
        ("{00000000-0000-0000-0000-000000000001}", "uuid[]", json!(["00000000-0000-0000-0000-000000000001"])),
        ("7", "positive", json!(7)),
        ("{7}", "positive[]", json!([7])),
        ("(1,2.55,\"a \"\"b\"\"\")", "place", json!({ "x": 1, "the y": "2.6", "label": "a \"b\"" })),
        ("{\"(1,,)\"}", "place[]", json!([{ "x": 1, "the y": null, "label": null }])),
        ("192.168.0.1", "inet", json!("192.168.0.1")),
        ("192.168.0.1/24", "inet", json!("192.168.0.1/24")),
        ("::1", "inet", json!("::1")),
        ("10.0.0.0/8", "cidr", json!("10.0.0.0/8")),
        ("10.0.0.1/32", "cidr", json!("10.0.0.1/32")),
        ("{127.0.0.1}", "inet[]", json!(["127.0.0.1"])),
        ("08:00:2b:01:02:03", "macaddr", json!("08:00:2b:01:02:03")),
        ("08:00:2b:01:02:03:04:05", "macaddr8", json!("08:00:2b:01:02:03:04:05")),
        ("10110", "bit(5)", json!("10110")),
        ("1011000011", "bit varying", json!("1011000011")),
        ("[2026-01-01,2026-01-31]", "daterange", json!("[2026-01-01,2026-02-01)")),
        ("(,5]", "int4range", json!("(,6)")),
        ("empty", "int8range", json!("empty")),
        ("(1.5,2.5]", "numrange", json!("(1.5,2.5]")),
        ("[2026-01-01 10:00+00,)", "tstzrange", json!("[2026-01-01T10:00:00Z,)")),
        ("<a href=\"/\">x</a>", "xml", json!("<a href=\"/\">x</a>")),
        ("a.b.c", "ltree", json!("a.b.c")),
        ("a=>1, \"b c\"=>NULL, d=>\"x\\\"y\"", "hstore", json!({ "a": "1", "d": "x\"y", "b c": null })),
        ("(1.5,-2)", "point", json!("(1.5,-2)")),
        ("a", "\"char\"", json!("a")),
        ("ab", "char(4)", json!("ab  ")),
        ("pg_class", "name", json!("pg_class")),
        ("1 mon 2 days 03:04:05.5", "interval", json!("1 mon 2 days 03:04:05.5")),
        ("-1234.56", "money", json!("-1234.56")),
        ("23:59:59.5", "time", json!("23:59:59.500")),
        ("24:00", "time", json!("00:00:00")),
        ("infinity", "timestamptz", json!(chrono::DateTime::<chrono::Utc>::MAX_UTC)),
        ("-infinity", "timestamp", json!(chrono::DateTime::<chrono::Utc>::MIN_UTC)),
        ("-infinity", "date", json!(chrono::NaiveDate::MIN.to_string())),
        ("0044-03-15 BC", "date", json!("-0043-03-15")),
        ("1.5", "float4", json!(1.5)),
        ("4294967295", "oid", json!(4_294_967_295_i64)),
    ] {
        let sql = format!("SELECT '{}'::{kind} AS value", literal.replace('\'', "''"));
        let row = db.fetch_one(&sql, &[]).await.unwrap_or_else(|error| panic!("{sql}: {error}"));
        assert_eq!(row.values()[0].to_json(), expected, "{sql}");
    }
}

#[tokio::test]
async fn columns_get_values_of_their_type() {
    let Some(db) = postgres("native_write").await else { return };
    db.execute_batch(
        "CREATE EXTENSION citext; CREATE EXTENSION hstore; CREATE EXTENSION ltree;
         CREATE TYPE mood AS ENUM ('sad', 'so ''so''');
         CREATE DOMAIN positive AS int CHECK (VALUE > 0); CREATE DOMAIN shortcut AS varchar(9); CREATE DOMAIN settings AS jsonb;
         CREATE TYPE place AS (x int, \"the y\" numeric(9, 1), label text);
         CREATE SCHEMA other; CREATE TYPE other.size AS ENUM ('s', 'm');",
    )
    .await
    .unwrap();
    let (last, first) = (chrono::DateTime::<chrono::Utc>::MAX_UTC, chrono::NaiveDate::MIN);
    let values = [
        ("mood", Value::from("sad"), "sad"),
        ("mood[]", json!(["so 'so'", null, "sad"]).into(), "{\"so 'so'\",NULL,sad}"),
        ("mood[]", "{sad}".into(), "{sad}"),
        ("other.size", "m".into(), "m"),
        ("other.size[]", json!(["m"]).into(), "{m}"),
        ("citext", "Ünal".into(), "Ünal"),
        ("text", "it's \"x\" \\ ?".into(), "it's \"x\" \\ ?"),
        ("varchar(3)", "abc".into(), "abc"),
        ("char(4)", "ab".into(), "ab"),
        ("name", "pg_class".into(), "pg_class"),
        ("\"char\"", "a".into(), "a"),
        ("shortcut", "abc".into(), "abc"),
        ("positive", "7".into(), "7"),
        ("positive", 7.into(), "7"),
        ("text[]", json!([]).into(), "{}"),
        ("text[]", json!(["a", "b,\"c\"", "NULL", "\\", ""]).into(), "{a,\"b,\\\"c\\\"\",\"NULL\",\"\\\\\",\"\"}"),
        ("char(4)[]", json!(["ab", "abcd"]).into(), "{\"ab  \",abcd}"),
        ("int[]", json!([1, 2]).into(), "{1,2}"),
        ("bigint[]", json!([[1, 2], [3, 4]]).into(), "{{1,2},{3,4}}"),
        ("numeric(9, 2)[]", json!(["1.5", 2]).into(), "{1.50,2.00}"),
        ("bool[]", json!([true, false]).into(), "{t,f}"),
        ("date[]", json!(["2026-01-31"]).into(), "{2026-01-31}"),
        ("jsonb", json!({ "b": [1, null], "a": "x" }).into(), "{\"a\": \"x\", \"b\": [1, null]}"),
        ("jsonb", "{\"a\":1}".into(), "{\"a\": 1}"),
        ("json", json!({ "b": 1, "a": 2 }).into(), "{\"b\":1,\"a\":2}"),
        ("json", "[1,2]".into(), "[1,2]"),
        ("settings", json!({ "a": 1 }).into(), "{\"a\": 1}"),
        ("jsonb[]", json!([{ "a": 1 }, [1], "x"]).into(), "{\"{\\\"a\\\": 1}\",[1],\"\\\"x\\\"\"}"),
        // Texts can hold JSON too, and it keeps its order there.
        ("text", json!({ "b": 1, "a": "x" }).into(), "{\"b\":1,\"a\":\"x\"}"),
        ("text", json!("x").into(), "\"x\""),
        ("place", json!({ "x": 1, "the y": 2.55, "label": "a \"b\", c" }).into(), "(1,2.6,\"a \"\"b\"\", c\")"),
        ("place[]", json!([{ "x": 1 }]).into(), "{\"(1,,)\"}"),
        ("hstore", json!({ "a": 1, "b": "x\"y", "c": null }).into(), "\"a\"=>\"1\", \"b\"=>\"x\\\"y\", \"c\"=>NULL"),
        ("inet", "192.168.0.1".into(), "192.168.0.1/32"),
        ("cidr", "10.0.0.0/8".into(), "10.0.0.0/8"),
        ("inet[]", json!(["::1", "127.0.0.1"]).into(), "{::1,127.0.0.1}"),
        ("macaddr", "08-00-2b-01-02-03".into(), "08:00:2b:01:02:03"),
        ("bit(3)", "101".into(), "101"),
        ("bit(3)[]", json!(["101", "010"]).into(), "{101,010}"),
        ("varbit", "1011".into(), "1011"),
        ("daterange", "[2026-01-01,2026-01-31]".into(), "[2026-01-01,2026-02-01)"),
        ("tstzrange", "[2026-01-01T10:00:00Z,)".into(), "[\"2026-01-01 10:00:00+00\",)"),
        ("xml", "<a>1</a>".into(), "<a>1</a>"),
        ("ltree", "a.b".into(), "a.b"),
        ("point", "(1.5,2)".into(), "(1.5,2)"),
        ("interval", "2 days 03:00".into(), "2 days 03:00:00"),
        ("uuid", "00000000-0000-0000-0000-000000000001".into(), "00000000-0000-0000-0000-000000000001"),
        ("timestamptz", "2026-01-31 10:00+02".into(), "2026-01-31 08:00:00+00"),
        ("timestamptz", last.into(), "infinity"),
        ("timestamp", last.into(), "infinity"),
        ("date", first.into(), "-infinity"),
        ("date", chrono::NaiveDate::from_ymd_opt(1999, 12, 31).unwrap().into(), "1999-12-31"),
        ("bigint", "5000000000".into(), "5000000000"),
        ("numeric(9, 2)", "1.5".into(), "1.50"),
        ("bool", "yes".into(), "true"),
    ];
    for (i, (kind, value, shown)) in values.into_iter().enumerate() {
        db.execute_batch(&format!("CREATE TABLE t{i} (value {kind})")).await.unwrap();
        let run = async |sql: &str, value: &Value| {
            let sql = sql.replace("table", &format!("t{i}"));
            let count = sql.matches('?').count();
            let row = db.fetch_optional(&sql, &vec![value.clone(); count]).await;
            row.unwrap_or_else(|error| panic!("{kind} {value:?}: {error}")).and_then(|row| row.values().first().cloned())
        };
        let read = run("INSERT INTO table (value) VALUES (?) RETURNING value", &value).await.unwrap();
        assert_eq!(run("SELECT value::text FROM table", &value).await.unwrap().to_string().trim_end(), shown, "{kind} {value:?}");

        // What was read can be written, and is found again.
        run("UPDATE table SET value = ?", &read).await;
        assert_eq!(run("SELECT value::text FROM table", &value).await.unwrap().to_string().trim_end(), shown, "{kind} {read:?}");
        // The first three have no `=`, and PostgreSQL doesn't guess composite types.
        if !["json", "xml", "point", "place"].contains(&kind) {
            for value in [&value, &read] {
                let found = run("SELECT 1 FROM table WHERE value = ? AND value IN (?) AND ? = value", value).await;
                assert!(found.is_some(), "{kind} {value:?}");
            }
        }
    }
}

/// Migrations change types while the application runs.
#[tokio::test]
async fn columns_can_change_their_type() {
    let Some(db) = postgres("native_change").await else { return };
    db.execute_batch("CREATE TABLE people (id bigserial PRIMARY KEY, mood text, tags jsonb)").await.unwrap();
    let write = async |db: &Db| {
        let values = values!["happy", vec!["sad", "happy"]];
        db.execute("INSERT INTO people (mood, tags) VALUES (?, ?)", &values).await?;
        db.scalar::<i64>("SELECT COUNT(*) FROM people WHERE mood = ? AND tags = ?", &values).await
    };
    // On every connection of the pool.
    let everywhere = async || futures_util::future::try_join_all((0..8).map(|_| write(&db))).await;
    everywhere().await.unwrap();
    for change in [
        "CREATE TYPE mood AS ENUM ('happy', 'sad'); ALTER TABLE people ALTER mood TYPE mood USING mood::mood;",
        "TRUNCATE people; ALTER TABLE people ALTER tags TYPE text[] USING NULL;",
        "ALTER TABLE people ALTER tags TYPE mood[] USING tags::mood[];",
        "ALTER TYPE mood RENAME TO feeling;",
        "ALTER TABLE people DROP mood, DROP tags; DROP TYPE feeling; CREATE TYPE mood AS ENUM ('sad', 'happy');
         ALTER TABLE people ADD mood mood, ADD tags mood[];",
        "ALTER TABLE people ALTER mood TYPE varchar(9), ALTER tags TYPE varchar(9)[];",
    ] {
        db.execute_batch(change).await.unwrap();
        everywhere().await.unwrap_or_else(|error| panic!("{change}: {error}"));
    }

    // Other mistakes are only made once.
    let wrong = db.execute("UPDATE people SET id = ?", &values!["many"]).await.unwrap_err();
    assert!(wrong.to_string().contains("invalid input syntax for type bigint: \"many\""), "{wrong}");
    let wrong = db.scalar::<i64>("SELECT id FROM people WHERE lower(id) = ?", &values!["1"]).await.unwrap_err();
    assert!(wrong.to_string().contains("function lower(bigint) does not exist"), "{wrong}");
}

#[tokio::test]
async fn numbers_of_any_size_can_be_read() {
    let Some(db) = postgres("native_numbers").await else { return };
    for number in [
        "0",
        "1",
        "-1",
        "0.00",
        "10",
        "100",
        "1000",
        "10000",
        "100000000",
        "0.1",
        "0.01",
        "0.0001",
        "0.00001",
        "-0.00000001",
        "9999",
        "99999999",
        "12345678.12345678",
        "-98765.4321",
        "10000.0001",
        "1.10",
        "5000000000000000000000",
        "0.0000000000000000000000000001",
        "79228162514264337593543950335",
        "1234567890123456789.123456789",
    ] {
        let decimal: Decimal = number.parse().unwrap();
        let row = db.fetch_one(&format!("SELECT '{number}'::numeric AS n, ? AS same"), &values![decimal]).await.unwrap();
        assert_eq!(row.get("n"), Some(&Value::Decimal(decimal)), "{number}");
        assert_eq!(row.get("n").unwrap().to_string(), number);
        assert_eq!(row.get("same"), row.get("n"), "{number}");
    }
    // Rust's decimals end here.
    for (sql, expected) in
        [("1234567890123456789012345678901", "1234567890123456789012345678901"), ("NaN", "NaN"), ("-Infinity", "-Infinity")]
    {
        let row = db.fetch_one(&format!("SELECT '{sql}'::numeric AS n"), &[]).await.unwrap();
        assert_eq!(row.get("n"), Some(&Value::from(expected)));
    }
    let third: Decimal = db.scalar("SELECT 1::numeric(60, 40) / 3", &[]).await.unwrap();
    assert!(third.to_string().starts_with("0.33333333333333"), "{third}");
}

noolara::db_enum! {
    pub enum Mood { Calm = "calm", Happy = "happy", Sad = "sad" }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Model)]
struct Room {
    id: Id,
    mood: Mood,
    moods: Vec<Mood>,
    tags: Vec<String>,
    sizes: Option<Vec<i32>>,
    prices: Vec<Decimal>,
    days: Vec<NaiveDate>,
    grid: Vec<Vec<Option<i64>>>,
    words: Vec<String>,
    address: Option<IpAddr>,
    stay: Option<Range<NaiveDate>>,
    hours: Option<(Bound<i64>, Bound<i64>)>,
}

impl Model for Room {}

struct CreateRooms;
impl Migration for CreateRooms {
    fn version(&self) -> &str {
        "1"
    }
    fn change(&self, s: &mut Schema) {
        s.create_enum("mood", &Mood::values());
        s.create_table("rooms", |t| {
            t.enumeration("mood", "mood").not_null().default(Mood::Calm);
            t.enumeration("moods", "mood").array().not_null();
            t.string("tags").array().not_null();
            t.integer("sizes").array();
            t.decimal("prices").precision(8, 2).array().not_null();
            t.date("days").array().not_null();
            t.bigint("grid").array().not_null();
            // A list doesn't need an array.
            t.json("words").not_null();
        });
        let types = [("address", "inet"), ("stay", "daterange"), ("hours", "int8range")];
        for (column, native) in types {
            s.only(Dialect::Postgres, |s| {
                s.add_column("rooms", column, native);
            });
            for dialect in [Dialect::Sqlite, Dialect::MySql] {
                s.only(dialect, |s| {
                    s.add_column("rooms", column, ColumnType::String(Some(80)));
                });
            }
        }
    }
}

async fn rooms(name: &str) -> Db {
    let db = support::database(name).await;
    let migrations: Vec<Box<dyn Migration>> = vec![Box::new(CreateRooms)];
    Migrator::new(&db, &migrations).migrate().await.unwrap();
    db
}

fn day(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
}

fn texts(texts: &[&str]) -> Vec<String> {
    texts.iter().map(ToString::to_string).collect()
}

fn full() -> Room {
    Room {
        mood: Mood::Happy,
        moods: vec![Mood::Sad, Mood::Happy],
        tags: texts(&["a", "", "b \"c\", {d}", "NULL", "ü"]),
        sizes: Some(vec![3, -1]),
        prices: vec!["19.90".parse().unwrap(), "0.50".parse().unwrap()],
        days: vec![day(28), day(31)],
        grid: vec![vec![Some(1), None], vec![Some(3), Some(4)]],
        words: texts(&["x", ""]),
        address: Some("192.168.0.1".parse().unwrap()),
        stay: Some(day(28)..day(31)),
        hours: Some((Bound::Included(9), Bound::Unbounded)),
        ..Room::default()
    }
}

#[tokio::test]
async fn models_with_lists_and_ranges() {
    let db = rooms("native_models").await;
    let id = Room::create(&db, full()).await.unwrap().id.unwrap();
    assert_eq!(Room::find(&db, id).await.unwrap(), Room { id: id.into(), ..full() });
    let mut empty = Room::create(&db, Room::default()).await.unwrap();
    empty.reload(&db).await.unwrap();
    assert_eq!(empty, Room { id: empty.id.clone(), ..Room::default() });

    // What didn't change isn't written, and the rest is.
    let mut room = Room::find(&db, id).await.unwrap();
    assert!(!room.has_changes());
    room.moods.push(Mood::Calm);
    room.sizes = Some(Vec::new());
    room.address = Some("::1".parse().unwrap());
    room.hours = None;
    assert_eq!(room.changes().iter().map(|change| change.attribute).collect::<Vec<_>>(), ["moods", "sizes", "address", "hours"]);
    room.save(&db).await.unwrap();
    assert_eq!(Room::find(&db, id).await.unwrap(), room);

    // Several at once.
    let many = [full(), Room { mood: Mood::Sad, ..Room::default() }];
    Room::insert_all(&db, many.clone()).await.unwrap();
    let found = Room::query().where_not_in("id", [id, empty.id.unwrap()]).order("id").all(&db).await.unwrap();
    assert_eq!(found.iter().map(|room| Room { id: Id::default(), ..room.clone() }).collect::<Vec<_>>(), many);
    let changes = values![vec!["z"], Mood::Calm, day(1)..day(2)];
    let changes: Vec<_> = ["tags", "mood", "stay"].into_iter().zip(changes).collect();
    assert_eq!(Room::query().update_all(&db, &changes).await.unwrap(), 4);
    let rows: Vec<(Mood, Vec<String>, Range<NaiveDate>)> = Room::query().distinct().pluck(&db, "mood, tags, stay").await.unwrap();
    assert_eq!(rows, [(Mood::Calm, texts(&["z"]), day(1)..day(2))]);
}

#[tokio::test]
async fn lists_and_ranges_can_be_found() {
    const NOWHERE: [i64; 0] = [];
    let db = rooms("native_queries").await;
    let full = Room::create(&db, full()).await.unwrap();
    let small = Room { mood: Mood::Sad, tags: texts(&["a", "z"]), sizes: None, words: texts(&["x", "y"]), ..Room::default() };
    let small = Room::create(&db, small).await.unwrap();
    let (full_id, small_id) = (full.id.unwrap(), small.id.unwrap());
    let both = vec![full_id, small_id];
    let ids = async |query: Query<Room>| query.order("id").pluck::<i64>(&db, "id").await.unwrap_or_else(|error| panic!("{error}"));

    for (column, value) in full.attributes() {
        assert_eq!(ids(Room::where_eq(column, value.clone())).await, [full_id], "{column} = {value:?}");
        let others = if small.attribute(column).unwrap().is_null() { vec![] } else { vec![small_id] };
        assert_eq!(ids(Room::query().where_not(column, value.clone())).await, others, "{column} != {value:?}");
        assert_eq!(ids(Room::query().where_in(column, [value.clone()])).await, [full_id], "{column} IN {value:?}");
    }
    assert_eq!(ids(Room::query().where_in("mood", [Mood::Sad, Mood::Calm])).await, [small_id]);
    assert_eq!(ids(Room::where_eq("mood", "nothing like that")).await, NOWHERE);
    assert_eq!(ids(Room::where_eq("address", "somewhere")).await, NOWHERE);

    let any = |column: &str, values: Vec<Value>| Room::query().where_has_any(column, values);
    let all = |column: &str, values: Vec<Value>| Room::query().where_has_all(column, values);
    assert_eq!(ids(any("tags", values!["z", "ü"])).await, both);
    assert_eq!(ids(any("tags", values!["b \"c\", {d}", "c"])).await, [full_id]);
    assert_eq!(ids(all("tags", values!["a", "z"])).await, [small_id]);
    assert_eq!(ids(all("rooms.tags", values!["a"])).await, both);
    assert_eq!(ids(all("tags", values!["a", "c"])).await, NOWHERE);
    assert_eq!(ids(any("moods", values![Mood::Happy])).await, [full_id]);
    assert_eq!(ids(any("moods", values!["happy", "nothing like that"])).await, [full_id]);
    assert_eq!(ids(all("moods", values!["happy", "nothing like that"])).await, NOWHERE);
    assert_eq!(ids(any("sizes", values![3, 7])).await, [full_id]);
    assert_eq!(ids(any("sizes", values!["3"])).await, [full_id]);
    assert_eq!(ids(any("prices", values!["0.50".parse::<Decimal>().unwrap()])).await, [full_id]);
    assert_eq!(ids(all("days", values![day(28), "2026-12-31"])).await, [full_id]);
    assert_eq!(ids(any("words", values!["y"])).await, [small_id]);
    assert_eq!(ids(all("words", values!["x"])).await, both);
    assert_eq!(ids(any("words", vec![])).await, NOWHERE);
    assert_eq!(ids(all("tags", vec![])).await, both);

    // The opposite leaves out rows without a list, as always in SQL.
    assert_eq!(ids(Room::query().not(|rooms| rooms.where_has_any("tags", ["z"]))).await, [full_id]);
    assert_eq!(ids(Room::query().not(|rooms| rooms.where_has_any("sizes", [7]))).await, [full_id]);
    assert_eq!(ids(Room::query().not(|rooms| rooms.where_has_all("sizes", [3, 7]))).await, [full_id]);
}

#[tokio::test]
async fn forms_can_send_lists_and_ranges() {
    let mut room = Room::new_from(&Params::from_value(json!({
        "mood": "sad", "moods": ["", "happy"], "tags": [""], "sizes": ["", "1", "2"], "days": ["2026-12-28"], "address": " 10.0.0.1 ", "stay": "",
    })))
    .unwrap();
    assert_eq!((room.mood, &room.moods, &room.tags), (Mood::Sad, &vec![Mood::Happy], &vec![]));
    assert_eq!((&room.sizes, &room.days, &room.stay), (&Some(vec![1, 2]), &vec![day(28)], &None));
    assert_eq!(room.address.unwrap().to_string(), "10.0.0.1");
    let wrong = json!({ "sizes": ["1", "many"], "days": ["2026-12-28", "soon"], "moods": ["funny"], "address": "home", "stay": "long" });
    room.assign(&Params::from_value(wrong)).unwrap();
    let errors = room.validate_record(&rooms("native_forms").await).await.unwrap();
    let expected =
        ["Sizes is not a number", "Days is invalid", "Moods is not included in the list", "Address is invalid", "Stay is invalid"];
    assert_eq!(errors.full_messages(), expected);
}

/// Next to an operator that has nothing to do with texts, a text is what the other side is.
#[tokio::test]
async fn operators_tell_the_type() {
    let Some(db) = postgres("native_operators").await else { return };
    for (condition, value) in [
        ("inet '192.168.1.5' << ?", "192.168.1.0/24"),
        ("inet '192.168.1.0/24' >>= ?", "192.168.1.5"),
        (r#"jsonb '{"a": [1, 2]}' @> ?"#, r#"{"a": [2]}"#),
        (r#"jsonb '{"a": [1, 2]}' #> ? = '2'"#, "{a,1}"),
        (r#"jsonb '{"a": [1, 2]}' @?? ?"#, "$.a[*] ? (@ > 1)"),
        (r#"jsonb '{"a": [1, 2]}' ?? ?"#, "a"),
        ("ARRAY['a', 'b'] && ?", "{b,c}"),
        ("ARRAY['a', 'b'] || ? = '{a,b,c}'", "c"),
        ("to_tsvector('simple', 'a fat cat') @@ ?", "fat & cat"),
        ("point '(0,0)' <-> ? = 5", "(3,4)"),
        ("daterange '[2026-01-01,2026-02-01)' -|- ?::daterange", "[2026-02-01,)"),
    ] {
        let found = db.scalar::<bool>(&format!("SELECT {condition}"), &[value.into()]).await;
        assert!(found.as_ref().is_ok_and(|found| *found), "{condition} with {value}: {found:?}");
    }
}

/// Two guests can't have the same room at the same time.
#[tokio::test]
async fn ranges_exclude_each_other() {
    let Some(db) = postgres("native_stays").await else { return };
    let migrations: Vec<Box<dyn Migration>> = vec![Box::new(CreateRooms)];
    Migrator::new(&db, &migrations).migrate().await.unwrap();
    db.execute("ALTER TABLE rooms ADD EXCLUDE USING gist (stay WITH &&)", &[]).await.unwrap();
    let room = |from, to| Room { stay: Some(day(from)..day(to)), ..Room::default() };
    Room::create(&db, room(1, 5)).await.unwrap();
    Room::create(&db, room(5, 7)).await.unwrap();
    let error = Room::create(&db, room(6, 9)).await.unwrap_err();
    assert!(matches!(error, Error::ExclusionViolation(_)), "{error:?}");
    let count = async |sql: &str, value: Value| Room::query().filter(sql, [value]).count(&db).await.unwrap();
    assert_eq!(count("stay @> ?::date", day(5).to_value()).await, 1);
    assert_eq!(count("stay && ?::daterange", (day(4)..day(6)).to_value()).await, 2);
    assert_eq!(count("stay << ?::daterange", (day(5)..day(6)).to_value()).await, 1);
    Room::create(&db, full()).await.unwrap();
    assert_eq!(count("address << ?", "192.168.0.0/16".into()).await, 1);
    assert_eq!(count("address << ?", "10.0.0.0/8".into()).await, 0);
}
