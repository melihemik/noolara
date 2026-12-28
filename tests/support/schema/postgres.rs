//! The tables as they are after the last migration, written by `db:migrate`. Change them with a
//! migration, not here.
//!
//! New databases are made from this file, for tests too: that's faster than all migrations.

use noolara::prelude::*;
use noolara::record::{Dialect, OnDelete};

#[rustfmt::skip]
pub fn define(s: &mut Schema) {
    s.version("20260101000003", Dialect::Postgres);

    s.execute("CREATE EXTENSION IF NOT EXISTS citext");
    s.execute(r#"CREATE TYPE mood AS ENUM ('good', 'it''s "fine"')"#);
    s.execute("CREATE DOMAIN shortcut AS character varying(9) DEFAULT 'x'::character varying CONSTRAINT lower CHECK (((VALUE)::text = lower((VALUE)::text)))");
    s.execute(r#"CREATE TYPE place AS (x integer, "the y" numeric(9,1))"#);
    s.execute("CREATE SEQUENCE numbers AS bigint START WITH 1000 INCREMENT BY 1");
    s.execute(r"CREATE OR REPLACE FUNCTION touch()
 RETURNS trigger
 LANGUAGE plpgsql
AS $function$ BEGIN NEW.updated_at := now(); RETURN NEW; END $function$");

    s.create_table("authors", |t| {
        t.id(ColumnType::Uuid).default_sql("gen_random_uuid()");
        t.comment(r#"it's "us""#);
        t.column("key", ColumnType::Custom("citext".into())).not_null().comment(r"a \ b");
        t.string("full name").limit(20).collation("C");
        t.column("mood", ColumnType::Custom("mood".into())).not_null().default("good");
        t.column("tags", ColumnType::Custom("text[]".into())).not_null().default("{}");
        t.bigint("number").default_sql("nextval('numbers'::regclass)");
        t.column("other_number", ColumnType::Custom("serial".into())).not_null();
        t.column("seen", ColumnType::Custom("timestamp(3) without time zone".into()));
        t.datetime("later").default_sql("now() + '1 day'::interval");
        t.decimal("neg").precision(10, 2).default(-1.5);
        t.column("code", ColumnType::Custom("character(3)".into()));
        t.column("cut", ColumnType::Custom("shortcut".into())).not_null();
        t.column("place", ColumnType::Custom("place".into()));
        t.text("kind").default_sql(r"CASE
    WHEN true THEN 'a'::text
    ELSE NULL::text
END");
        t.index(&["kind DESC NULLS LAST"], false).filter("kind IS NOT NULL").include(&["code"]).name("authors_kind");
        t.check_constraint(r#"(neg < (0)::numeric) AND (("full name")::text <> 'x)'::text)"#).name("authors_check");
    });

    s.execute(r#"ALTER TABLE "authors" ADD CONSTRAINT authors_key_key UNIQUE (key)"#);
    s.execute(r#"ALTER TABLE "authors" ADD CONSTRAINT one_code UNIQUE (code) DEFERRABLE INITIALLY DEFERRED"#);
    s.execute("CREATE INDEX authors_seen ON authors USING btree (seen) WITH (fillfactor='70')");

    s.create_table("countries", |t| {
        t.primary_key("code", ColumnType::String(Some(2)));
        t.string("name").not_null().comment(r#"in "English""#);
        t.datetime("created_at");
    });

    s.create_table("lines", |t| {
        t.primary_key_on(&["shop_id", "number"]);
        t.bigint("shop_id").not_null();
        t.integer("number").not_null();
        t.integer("country");
    });

    s.execute(r#"CREATE TABLE numbered (
  "id" bigint GENERATED ALWAYS AS IDENTITY NOT NULL,
  "author" uuid,
  "during" tstzrange,
  CONSTRAINT numbered_pkey PRIMARY KEY (id),
  CONSTRAINT numbered_during_excl EXCLUDE USING gist (during WITH &&)
)"#);

    s.create_table("parcels", |t| {
        t.bigint("shop_id").not_null();
        t.integer("line_number");
        t.integer("next_number");
    });

    s.create_table("posts", |t| {
        t.string("title").limit(120).not_null();
        t.text("body").not_null().default("");
        t.decimal("price").precision(10, 2).not_null().default(0);
        t.decimal("rate").default(-1.5);
        t.float("score").default(0.25);
        t.integer("views").not_null().default(0);
        t.bigint("size").default(5000000000_i64);
        t.integer("stars");
        t.boolean("published").not_null().default(false);
        t.json("settings").not_null().default(json!({"deep":{"x":null},"tags":["a",1]}));
        t.binary("data");
        t.uuid("token");
        t.date("day").default("2026-01-31");
        t.time("at").default("10:30:00");
        t.datetime("seen_at").default_sql("CURRENT_TIMESTAMP");
        t.bigint("user_id").not_null();
        t.bigint("editor_id");
        t.string("subject_type");
        t.bigint("subject_id");
        t.string("shout").generated_as("upper((title)::text)");
        t.timestamps();
        t.index(&["editor_id"], false);
        t.index(&["user_id"], false);
        t.index(&["views", "created_at DESC"], false);
        t.index(&["token"], true).name("one_token");
        t.check_constraint("price < (1000)::numeric").name("cheap");
        t.check_constraint("views >= 0");
    });

    s.create_table("posts_tags", |t| {
        t.without_id();
        t.bigint("post_id").not_null();
        t.bigint("tag_id").not_null();
        t.index(&["post_id", "tag_id"], true);
        t.index(&["tag_id"], false);
    });

    s.execute(r#"CREATE UNLOGGED TABLE scratch (
  "x" integer
)"#);

    s.create_table("sessions", |t| {
        t.id(ColumnType::Uuid);
        t.string("key").not_null();
        t.string("country_code").limit(2);
        t.bigint("user_id");
        t.index(&["user_id"], false);
    });

    s.create_table("small", |t| {
        t.id(ColumnType::Integer);
    });

    s.create_table("users", |t| {
        t.comment("Who writes");
        t.string("email").not_null();
        t.string("full_name").default(r#"it's \ "new""#);
        t.index(&["email"], true);
    });

    s.add_foreign_key("lines", "small").column("country");
    s.add_foreign_key("parcels", "lines").column("shop_id, line_number").primary_key("shop_id, number").on_delete(OnDelete::Cascade);
    s.add_foreign_key("parcels", "lines").column("shop_id, next_number").primary_key("shop_id, number").name("next_line");
    s.add_foreign_key("posts", "users").column("editor_id").on_delete(OnDelete::Nullify).on_update(OnDelete::Cascade);
    s.add_foreign_key("posts", "users").on_delete(OnDelete::Cascade);
    s.add_foreign_key("sessions", "countries").column("country_code").primary_key("code").name("from_country");
    s.add_foreign_key("sessions", "users");
    s.execute(r#"ALTER TABLE "numbered" ADD CONSTRAINT numbered_author_fkey FOREIGN KEY (author) REFERENCES authors(id) DEFERRABLE"#);
    s.execute(r"CREATE OR REPLACE FUNCTION title_of(p posts)
 RETURNS text
 LANGUAGE sql
AS $function$ SELECT p.title $function$");
    s.execute(r"CREATE VIEW z WITH (security_barrier=true) AS SELECT id,
    title
   FROM posts
  WHERE (views > 1)");
    s.execute(r"CREATE VIEW a AS SELECT title
   FROM z");
    s.execute(r"CREATE MATERIALIZED VIEW totals AS SELECT user_id,
    count(*) AS n
   FROM posts
  GROUP BY user_id");
    s.execute("CREATE UNIQUE INDEX totals_user ON totals USING btree (user_id)");
    s.execute("CREATE TRIGGER touch_posts BEFORE UPDATE ON posts FOR EACH ROW EXECUTE FUNCTION touch()");
    s.execute("ALTER SEQUENCE numbered_id_seq START WITH 1000 INCREMENT BY 5 RESTART");
}
