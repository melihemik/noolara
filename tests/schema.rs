//! The file with the schema: what is in a database as Rust code, and new databases made from it.
//! Runs on every database: see `support::database`.

mod support;

use noolara::Result;
use noolara::config::Environment;
use noolara::prelude::*;
use noolara::record::{Deferrable, Dialect, Migrator, OnDelete};
use std::path::Path;

#[path = "support/schema/mysql.rs"]
mod mysql;
#[path = "support/schema/postgres.rs"]
mod postgres;
#[path = "support/schema/sqlite.rs"]
mod sqlite;

type Change = fn(&mut Schema);

/// A migration made of a function.
struct Step(&'static str, Change);

impl Migration for Step {
    fn version(&self) -> &'static str {
        self.0
    }
    fn name(&self) -> &'static str {
        "Step"
    }
    fn change(&self, s: &mut Schema) {
        (self.1)(s)
    }
}

const VERSIONS: [&str; 4] = ["20260101000001", "20260101000002", "20260101000003", "20260101000004"];

fn steps(changes: &[Change]) -> Vec<Box<dyn Migration>> {
    changes.iter().zip(VERSIONS).map(|(change, version)| Box::new(Step(version, *change)) as Box<dyn Migration>).collect()
}

/// What migrations have words for.
fn tables(s: &mut Schema) {
    s.create_table("users", |t| {
        t.comment("Who writes");
        t.string("email").not_null().unique();
        t.string("name").default("it's \\ \"new\"");
    });
    s.create_table("posts", |t| {
        t.string("title").limit(120).not_null();
        t.text("body").not_null().default("");
        t.decimal("price").precision(10, 2).not_null().default(0);
        t.decimal("rate").default(-1.5);
        t.float("score").default(0.25);
        t.integer("views").not_null().default(0);
        t.bigint("size").default(5_000_000_000i64);
        t.smallint("stars");
        t.boolean("published").not_null().default(false);
        t.json("settings").not_null().default(json!({ "tags": ["a", 1], "deep": { "x": null } }));
        t.binary("data");
        t.uuid("token");
        t.date("day").default("2026-01-31");
        t.time("at").default("10:30:00");
        t.datetime("seen_at").default_sql("CURRENT_TIMESTAMP");
        t.references("user").not_null().on_delete(OnDelete::Cascade);
        t.references("editor").foreign_key("users").on_delete(OnDelete::Nullify).on_update(OnDelete::Cascade);
        t.references("subject").polymorphic();
        t.string("shout").generated_as("upper(title)");
        t.string("labels").limit(20).array().not_null().default(json!([]));
        t.timestamps();
        t.index(&["views", "created_at DESC"], false);
        t.index(&["token"], true).name("one_token");
        t.check_constraint("views >= 0");
        t.check_constraint("price < 1000").name("cheap");
    });
    s.create_table("countries", |t| {
        t.primary_key("code", ColumnType::String(Some(2)));
        t.string("name").not_null().comment("in \"English\"");
        t.datetime("created_at");
    });
    s.create_table("lines", |t| {
        t.primary_key_on(&["shop_id", "number"]);
        t.bigint("shop_id").not_null();
        t.integer("number").not_null();
        t.integer("country");
    });
    s.create_table("parcels", |t| {
        t.bigint("shop_id").not_null();
        t.integer("line_number");
        t.integer("next_number");
        t.foreign_key("lines").column("shop_id, line_number").primary_key("shop_id, number").on_delete(OnDelete::Cascade);
        t.foreign_key("lines").column("shop_id, next_number").primary_key("shop_id, number").name("next_line");
    });
    s.create_table("small", |t| {
        t.id(ColumnType::Integer);
    });
    s.create_join_table("posts", "tags");
}

/// Changes to what is there already.
fn changes(s: &mut Schema) {
    s.create_table("sessions", |t| {
        t.id(ColumnType::Uuid);
        t.string("key").not_null();
        t.string("country_code").limit(2);
        t.foreign_key("countries").column("country_code").primary_key("code").name("from_country");
    });
    s.add_reference("sessions", "user");
    s.add_unique_constraint("sessions", &["user_id", "key"]);
    s.add_foreign_key("lines", "small").column("country");
    s.rename_column("users", "name", "full_name");
    s.change_column("posts", "stars", ColumnType::Integer);
    s.remove_index("posts", &["subject_type", "subject_id"]);
}

/// What only SQL can say.
fn others(s: &mut Schema) {
    s.only(Dialect::Sqlite, |s| {
        s.execute(
            "CREATE TABLE authors (
                id INTEGER PRIMARY KEY, -- not one that is never used again
                \"full name\" TEXT NOT NULL UNIQUE, [key] VARCHAR(20) UNIQUE COLLATE NOCASE,
                born DATE CONSTRAINT modern CHECK (born > '1900-01-01'), boss REFERENCES authors,
                `order` INTEGER DEFAULT (1 + 2), flag BOOLEAN DEFAULT TRUE, note NULL DEFAULT \"n/a\",
                initial TEXT AS (substr(\"full name\", 1, 1)), CHECK (length(key) > 2)
            );
            CREATE UNIQUE INDEX \"by key\" ON authors (key DESC, lower(\"full name\")) WHERE key IS NOT NULL;
            CREATE TABLE pairs (a INT, b INT, PRIMARY KEY (a, b)) WITHOUT ROWID;
            CREATE TABLE odd (
                id INTEGER PRIMARY KEY AUTOINCREMENT, x TEXT UNIQUE ON CONFLICT REPLACE,
                author INTEGER REFERENCES authors (id) DEFERRABLE INITIALLY DEFERRED
            );
            CREATE INDEX odd_author ON odd (author);
            CREATE VIRTUAL TABLE words USING fts5(title, content='posts', content_rowid='id');
            CREATE VIEW z AS SELECT id, title FROM posts WHERE views > 1;
            CREATE VIEW a AS SELECT title FROM z;
            CREATE TRIGGER posts_words AFTER INSERT ON posts BEGIN INSERT INTO words (rowid, title) VALUES (new.id, new.title); END;",
        );
        s.create_table("teams", |t| {
            t.references("captain").foreign_key("users").on_delete(OnDelete::Cascade).deferrable(Deferrable::Deferred);
        });
    });
    s.only(Dialect::Postgres, |s| {
        s.execute(
            "CREATE EXTENSION IF NOT EXISTS citext;
            CREATE TYPE mood AS ENUM ('good', 'it''s \"fine\"');
            CREATE DOMAIN shortcut AS varchar(9) DEFAULT 'x' CONSTRAINT lower CHECK (VALUE = lower(VALUE));
            CREATE TYPE place AS (x integer, \"the y\" numeric(9, 1));
            CREATE SEQUENCE numbers START WITH 1000;
            CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.updated_at := now(); RETURN NEW; END $$;
            CREATE TABLE authors (
                id uuid PRIMARY KEY DEFAULT gen_random_uuid(), key citext NOT NULL UNIQUE, \"full name\" varchar(20) COLLATE \"C\",
                mood mood NOT NULL DEFAULT 'good', tags text[] NOT NULL DEFAULT '{}', number bigint DEFAULT nextval('numbers'),
                other_number serial, seen timestamp(3), later timestamptz DEFAULT now() + interval '1 day', neg numeric(10, 2) DEFAULT -1.5,
                code char(3), cut shortcut NOT NULL, place place, kind text DEFAULT CASE WHEN true THEN 'a' ELSE NULL END,
                CONSTRAINT one_code UNIQUE (code) DEFERRABLE INITIALLY DEFERRED, CHECK (neg < 0 AND \"full name\" <> 'x)')
            );
            COMMENT ON TABLE authors IS 'it''s \"us\"';
            COMMENT ON COLUMN authors.key IS 'a \\ b';
            CREATE INDEX authors_kind ON authors USING btree (kind DESC NULLS LAST) INCLUDE (code) WHERE kind IS NOT NULL;
            CREATE INDEX authors_seen ON authors (seen) WITH (fillfactor = 70);
            CREATE TABLE numbered (
                id bigint GENERATED ALWAYS AS IDENTITY (START WITH 1000 INCREMENT BY 5) PRIMARY KEY, author uuid REFERENCES authors DEFERRABLE, during tstzrange,
                EXCLUDE USING gist (during WITH &&)
            );
            CREATE UNLOGGED TABLE scratch (x integer);
            CREATE FUNCTION title_of(p posts) RETURNS text LANGUAGE sql AS $$ SELECT p.title $$;
            CREATE VIEW z WITH (security_barrier = true) AS SELECT id, title FROM posts WHERE views > 1;
            CREATE VIEW a AS SELECT title FROM z;
            CREATE MATERIALIZED VIEW totals AS SELECT user_id, count(*) AS n FROM posts GROUP BY user_id;
            CREATE UNIQUE INDEX totals_user ON totals (user_id);
            CREATE TRIGGER touch_posts BEFORE UPDATE ON posts FOR EACH ROW EXECUTE FUNCTION touch();",
        );
        s.enable_extension("btree_gist");
        s.create_enum("Size", &["small", "very big"]);
        s.create_table("bookings", |t| {
            t.references("user").not_null().deferrable(Deferrable::Immediate);
            t.enumeration("size", "Size").not_null().default("very big");
            t.enumeration("sizes", "Size").array().not_null().default(json!([]));
            t.decimal("prices").precision(10, 2).array().default(json!([1.5, 2]));
            t.column("moods", "mood").array();
            t.column("during", "tstzrange").not_null();
            t.integer("room").not_null();
            t.integer("position");
            t.unique_constraint(&["room", "position"]).deferrable(Deferrable::Deferred);
            t.unique_constraint(&["position"]).nulls_not_distinct().deferrable(Deferrable::Immediate).name("one_position");
            t.exclusion_constraint("room WITH =, during WITH &&").filter("size = 'small'").deferrable(Deferrable::Deferred);
            t.exclusion_constraint("room WITH =").using("btree").name("one_room");
        });
        s.add_foreign_key("bookings", "numbered").column("room").validate(false);
        s.add_check_constraint("bookings", "room > 0").name("rooms").validate(false);
    });
    s.only(Dialect::MySql, |s| {
        s.execute(
            "CREATE TABLE authors (
                id char(36) PRIMARY KEY DEFAULT (uuid()), `key` varchar(20) COLLATE utf8mb4_bin UNIQUE, `full name` varchar(20) NOT NULL,
                latin varchar(9) CHARACTER SET latin1, seen datetime(6) DEFAULT CURRENT_TIMESTAMP(6) ON UPDATE CURRENT_TIMESTAMP(6),
                neg decimal(10, 2) DEFAULT -1.50, size int unsigned, body longtext, kind enum('a', 'b,c') DEFAULT 'a',
                twice int AS (neg * 2) VIRTUAL, up varchar(255) AS (concat(upper(latin), ' ', size)) STORED,
                KEY by_name (`full name`(10), size DESC), KEY (latin), FULLTEXT KEY words (body), CHECK (neg < 0 AND `key` <> 'x)')
            ) COMMENT = 'it\\'s \"us\"';
            CREATE TABLE hidden (
                id bigint AUTO_INCREMENT PRIMARY KEY, secret int INVISIBLE, author char(36), body text, FULLTEXT KEY ngrams (body) WITH PARSER ngram,
                CONSTRAINT written_by FOREIGN KEY (author) REFERENCES authors (id) ON DELETE SET NULL
            ) ENGINE = InnoDB ROW_FORMAT = COMPRESSED COMMENT 'x';
            CREATE FUNCTION twice(n int) RETURNS int DETERMINISTIC RETURN n * 2;
            CREATE VIEW z AS SELECT id, title FROM posts WHERE views > 1 WITH CHECK OPTION;
            CREATE SQL SECURITY INVOKER VIEW a AS SELECT title FROM z;
            CREATE TRIGGER touch BEFORE INSERT ON posts FOR EACH ROW BEGIN SET NEW.stars = 1; SET NEW.size = -2; END;",
        );
    });
}

/// What `db:schema:dump` writes for the tables above. The compiler sees that it is right.
fn written(dialect: Dialect) -> (&'static str, Change) {
    match dialect {
        Dialect::Sqlite => (include_str!("support/schema/sqlite.rs"), sqlite::define),
        Dialect::Postgres => (include_str!("support/schema/postgres.rs"), postgres::define),
        Dialect::MySql => (include_str!("support/schema/mysql.rs"), mysql::define),
    }
}

async fn dump(db: &Db, migrations: &[Box<dyn Migration>]) -> String {
    Migrator::new(db, migrations).dump_schema().await.unwrap()
}

/// Compare with one of the files, which is easier to change with the right text at hand.
fn assert_written(code: &str, dialect: Dialect) {
    let (expected, _) = written(dialect);
    let is_same = |(one, other): &(&str, &str)| one == other;
    if code != expected {
        let name = format!("{dialect:?}.rs").to_lowercase();
        let actual = Path::new(env!("CARGO_TARGET_TMPDIR")).join(&name);
        std::fs::write(&actual, code).unwrap();
        let same = code.lines().zip(expected.lines()).take_while(is_same).count();
        let (line, before) = (code.lines().nth(same), expected.lines().nth(same));
        panic!("line {} is {line:?} instead of {before:?}. If that's right: cp {} tests/support/schema/{name}", same + 1, actual.display());
    }
}

/// What the database says about its tables, one thing on each line.
async fn parts(db: &Db) -> Result<Vec<String>> {
    let mut parts = Vec::new();
    for table in db.tables().await? {
        parts.extend(db.columns(&table).await?.iter().map(|column| format!("{table}: {column:?}")));
        parts.extend(db.indexes(&table).await?.iter().map(|index| format!("{table}: {index:?}")));
        parts.extend(db.foreign_keys(&table).await?.iter().map(|key| format!("{table}: {key:?}")));
    }
    parts.sort();
    Ok(parts)
}

#[tokio::test]
async fn databases_become_code_and_code_becomes_databases() {
    let migrations = steps(&[tables, changes, others]);
    let db = support::database("schema_dump").await;
    let (_, define) = written(db.dialect());
    Migrator::new(&db, &migrations).migrate().await.unwrap();
    assert_written(&dump(&db, &migrations).await, db.dialect());

    let same = support::database("schema_load").await;
    let migrator = Migrator::new(&same, &migrations).with_schema(define);
    assert_eq!(migrator.load_schema().await.unwrap(), ["20260101000003 schema"]);
    assert_written(&dump(&same, &migrations).await, db.dialect());
    let (parts, same_parts) = (parts(&db).await.unwrap(), parts(&same).await.unwrap());
    // SQLite keeps the statement for this one, whose defaults aren't written as migrations do.
    let is_missing = |part: &&String| !same_parts.contains(part) && !(db.dialect() == Dialect::Sqlite && part.starts_with("authors: "));
    assert_eq!(parts.iter().filter(is_missing).collect::<Vec<_>>(), Vec::<&String>::new());
    assert_eq!(parts.len(), same_parts.len());
    let versions = migrator.applied_versions().await.unwrap();
    assert_eq!(versions.into_iter().collect::<Vec<_>>(), VERSIONS[..3]);
    assert!(migrator.pending().await.unwrap().is_empty());
}

fn ones(s: &mut Schema) {
    s.create_table("ones", |t| {
        t.string("name");
    });
}

fn twos(s: &mut Schema) {
    s.create_table("twos", |t| {
        t.references("one");
    });
}

fn sizes(s: &mut Schema) {
    s.add_column("ones", "size", ColumnType::Integer);
}

/// What the application adds to a table of the framework.
fn tenants(s: &mut Schema) {
    s.add_column("noolara_jobs", "tenant", ColumnType::String(Some(20))).not_null().default("x");
    s.add_reference("noolara_jobs", "one");
    s.add_index("noolara_jobs", &["tenant", "id"], true);
    s.add_check_constraint("noolara_jobs", "tenant <> 'y'").name("not_y");
}

/// What the first two lead to. One more table shows whether it was made from this.
fn two_steps(dialect: Dialect) -> impl FnOnce(&mut Schema) {
    move |s| {
        s.version(VERSIONS[1], dialect);
        ones(s);
        twos(s);
        s.create_table("from_schema", |_| {});
    }
}

async fn is_from_schema(db: &Db) -> bool {
    db.table_exists("from_schema").await.unwrap()
}

#[tokio::test]
async fn new_databases_begin_with_the_schema() {
    let db = support::database("schema_new").await;
    let migrations = steps(&[ones, twos, sizes]);
    let migrator = Migrator::new(&db, &migrations).with_schema(two_steps(db.dialect()));
    assert_eq!(migrator.migrate().await.unwrap(), ["20260101000002 schema", "20260101000003 Step"]);
    assert!(is_from_schema(&db).await);
    assert_eq!(migrator.current_version().await.unwrap().as_deref(), Some(VERSIONS[2]));
    assert!(migrator.status().await.unwrap().iter().all(|migration| migration.applied));
    assert!(migrator.migrate().await.unwrap().is_empty());
    // From here on they are migrations like any others.
    assert_eq!(migrator.rollback(2).await.unwrap(), ["20260101000003 Step", "20260101000002 Step"]);
    assert_eq!(migrator.migrate().await.unwrap(), ["20260101000002 Step", "20260101000003 Step"]);
}

#[tokio::test]
async fn tables_of_the_framework_come_with_the_framework() -> Result<()> {
    let application = |db: &Db| Application::with_config(Config::defaults(Environment::Test)).database(db.clone());
    let db = support::database("schema_framework").await;
    let app = application(&db).migrations(steps(&[ones, tenants])).build().await?;
    app.migrate().await?;
    let code = app.migrator()?.dump_schema().await?;
    let (_, body) = code.split_once("s.version(\"20260101000002\", ").expect(&code);
    let lines = [
        "\n    s.create_table(\"ones\", |t| {\n        t.string(\"name\");\n    });\n\n",
        "\n\n    s.add_column(\"noolara_jobs\", \"tenant\", ColumnType::String(Some(20))).not_null().default(\"x\");\n",
        "\n    s.add_column(\"noolara_jobs\", \"one_id\", ColumnType::BigInt);\n",
        "\n    s.add_index(\"noolara_jobs\", &[\"one_id\"], false);\n",
        "\n    s.add_index(\"noolara_jobs\", &[\"tenant\", \"id\"], true);\n",
        "\n    s.add_check_constraint(\"noolara_jobs\", \"",
        "\n    s.add_foreign_key(\"noolara_jobs\", \"ones\");\n}\n",
    ];
    for line in lines {
        assert!(body.contains(line), "{line} isn't in {body}");
    }
    assert_eq!(body.matches("    s.").count(), lines.len(), "{body}");

    let same = support::database("schema_framework_too").await;
    let schema = |s: &mut Schema| {
        s.version(VERSIONS[1], Dialect::Sqlite);
        ones(s);
        tenants(s);
    };
    let app = application(&same).schema(schema).build().await?;
    let done = app.migrate().await?;
    assert!(done.len() > 5 && done[0].starts_with("00000000000001 ") && done[done.len() - 1] == "20260101000002 schema", "{done:?}");
    assert_eq!(app.migrator()?.dump_schema().await?, code);
    assert!(app.migrate().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn databases_with_something_in_them_are_left_alone() {
    let db = support::database("schema_old").await;
    let migrations = steps(&[ones, twos, sizes]);
    let migrator = Migrator::new(&db, &migrations).with_schema(two_steps(db.dialect()));
    migrator.up(VERSIONS[0]).await.unwrap();
    let error = migrator.load_schema().await.unwrap_err().to_string();
    assert!(error.contains("the database isn't empty: there is the table `ones` already"), "{error}");
    assert_eq!(migrator.migrate().await.unwrap(), ["20260101000002 Step", "20260101000003 Step"]);
    assert!(!is_from_schema(&db).await);

    // Someone else has made these tables, or the database has forgotten its migrations.
    db.execute("DELETE FROM schema_migrations", &[]).await.unwrap();
    let error = migrator.migrate().await.unwrap_err().to_string();
    assert!(error.contains("20260101000001 Step: ") && error.contains("ones") && !is_from_schema(&db).await, "{error}");
    let without = Migrator::new(&db, &migrations).load_schema().await.unwrap_err().to_string();
    assert!(without.contains("there is no schema yet: db:migrate and db:schema:dump write it"), "{without}");
}

#[tokio::test]
async fn schemas_of_other_databases_and_without_migrations() {
    let db = support::database("schema_others").await;
    let other = if db.dialect() == Dialect::Sqlite { Dialect::Postgres } else { Dialect::Sqlite };
    let all = steps(&[ones, twos, sizes]);
    let migrator = Migrator::new(&db, &all).with_schema(two_steps(other));
    assert_eq!(migrator.migrate().await.unwrap().len(), 3, "there may be SQL in it, but migrations know what to do");
    assert!(!is_from_schema(&db).await);

    // The first two are gone, so the schema is all there is.
    let last = &all[2..];
    let migrator = Migrator::new(&db, last).with_schema(two_steps(other));
    assert!(migrator.migrate().await.unwrap().is_empty(), "this database has seen them");
    let db = support::database("schema_squashed").await;
    let migrator = Migrator::new(&db, last).with_schema(two_steps(other));
    assert_eq!(migrator.migrate().await.unwrap(), ["20260101000002 schema", "20260101000003 Step"]);
    assert!(is_from_schema(&db).await);
    let code = migrator.dump_schema().await.unwrap();
    assert!(code.contains("s.version(\"20260101000003\", ") && code.contains("from_schema"), "{code}");

    // This one has only seen the first, and nobody knows any more what comes next.
    let db = support::database("schema_too_old").await;
    Migrator::new(&db, &all).up(VERSIONS[0]).await.unwrap();
    let error = Migrator::new(&db, last).with_schema(two_steps(other)).migrate().await.unwrap_err().to_string();
    let hint = "the schema has version 20260101000002, but there is no such migration, and the last one that the database has seen is";
    assert!(error.contains(&format!("{hint} 20260101000001. ")), "{error}");
}

#[tokio::test]
async fn schemas_without_versions_or_with_gaps() {
    let db = support::database("schema_gaps").await;
    let migrations = steps(&[ones, twos, |s| s.create_table("threes", |_| {})]);
    let migrator = Migrator::new(&db, &migrations).with_schema(|s| s.version("0", Dialect::Sqlite));
    let code = migrator.dump_schema().await.unwrap();
    let end = format!("pub fn define(s: &mut Schema) {{\n    s.version(\"0\", Dialect::{:?});\n}}\n", db.dialect());
    assert!(code.ends_with(&end), "{code}");
    assert_eq!(migrator.up(VERSIONS[2]).await.unwrap(), ["20260101000003 Step"]);
    let error = migrator.dump_schema().await.unwrap_err().to_string();
    assert!(error.contains("migration 20260101000001 Step hasn't run, but later ones have"), "{error}");
    assert_eq!(migrator.migrate().await.unwrap().len(), 2);
    assert!(migrator.dump_schema().await.unwrap().contains("s.create_table(\"threes\", |_| {});"));
}
