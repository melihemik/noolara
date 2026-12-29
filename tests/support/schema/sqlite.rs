//! The tables as they are after the last migration, written by `db:migrate`. Change them with a
//! migration, not here.
//!
//! New databases are made from this file, for tests too: that's faster than all migrations.

use noolara::prelude::*;
use noolara::record::{Deferrable, Dialect, OnDelete};

#[rustfmt::skip]
pub fn define(s: &mut Schema) {
    s.version("20260101000003", Dialect::Sqlite);

    s.create_table("authors", |t| {
        t.primary_key_on(&["id"]);
        t.integer("id");
        t.text("full name").not_null();
        t.string("key").limit(20).collation("NOCASE");
        t.date("born");
        t.column("boss", "");
        t.integer("order").default_sql("1 + 2");
        t.boolean("flag").default(true);
        t.column("note", "").default("n/a");
        t.text("initial").virtual_as(r#"substr("full name", 1, 1)"#);
        t.index(&["key DESC", r#"lower("full name")"#], true).filter("key IS NOT NULL").name("by key");
        t.index(&["full name"], true);
        t.index(&["key"], true);
        t.check_constraint("born > '1900-01-01'").name("modern");
        t.check_constraint("length(key) > 2");
    });

    s.create_table("countries", |t| {
        t.primary_key("code", ColumnType::String(Some(2)));
        t.string("name").not_null();
        t.datetime("created_at");
    });

    s.create_table("lines", |t| {
        t.primary_key_on(&["shop_id", "number"]);
        t.bigint("shop_id").not_null();
        t.integer("number").not_null();
        t.integer("country");
    });

    s.execute(r"CREATE TABLE odd (
                id INTEGER PRIMARY KEY AUTOINCREMENT, x TEXT UNIQUE ON CONFLICT REPLACE,
                author INTEGER REFERENCES authors (id) DEFERRABLE INITIALLY DEFERRED
            )");
    s.add_index("odd", &["author"], false).name("odd_author");

    s.create_table("pairs", |t| {
        t.primary_key_on(&["a", "b"]);
        t.options("WITHOUT ROWID");
        t.column("a", "INT");
        t.column("b", "INT");
    });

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
        t.json("settings").not_null().default(json!({"tags":["a",1],"deep":{"x":null}}));
        t.binary("data");
        t.uuid("token");
        t.date("day").default("2026-01-31");
        t.time("at").default("10:30:00");
        t.datetime("seen_at").default_sql("CURRENT_TIMESTAMP");
        t.bigint("user_id").not_null();
        t.bigint("editor_id");
        t.string("subject_type");
        t.bigint("subject_id");
        t.string("shout").generated_as("upper(title)");
        t.json("labels").not_null().default(json!([]));
        t.timestamps();
        t.index(&["editor_id"], false);
        t.index(&["user_id"], false);
        t.index(&["views", "created_at DESC"], false);
        t.index(&["token"], true).name("one_token");
        t.check_constraint("views >= 0");
        t.check_constraint("price < 1000").name("cheap");
    });

    s.create_table("posts_tags", |t| {
        t.without_id();
        t.bigint("post_id").not_null();
        t.bigint("tag_id").not_null();
        t.index(&["post_id", "tag_id"], true);
        t.index(&["tag_id"], false);
    });

    s.create_table("sessions", |t| {
        t.id(ColumnType::Uuid);
        t.string("key").not_null();
        t.string("country_code").limit(2);
        t.bigint("user_id");
        t.index(&["user_id"], false);
        t.index(&["user_id", "key"], true).name("unique_sessions_on_user_id_and_key");
    });

    s.create_table("small", |_| {});

    s.create_table("teams", |t| {
        t.bigint("captain_id");
        t.index(&["captain_id"], false);
    });

    s.create_table("users", |t| {
        t.string("email").not_null();
        t.string("full_name").default(r#"it's \ "new""#);
        t.index(&["email"], true);
    });

    s.execute("CREATE VIRTUAL TABLE words USING fts5(title, content='posts', content_rowid='id')");
    s.add_foreign_key("authors", "authors").column("boss");
    s.add_foreign_key("lines", "small").column("country");
    s.add_foreign_key("parcels", "lines").column("shop_id, line_number").primary_key("shop_id, number").on_delete(OnDelete::Cascade);
    s.add_foreign_key("parcels", "lines").column("shop_id, next_number").primary_key("shop_id, number").name("next_line");
    s.add_foreign_key("posts", "users").column("editor_id").on_delete(OnDelete::Nullify).on_update(OnDelete::Cascade);
    s.add_foreign_key("posts", "users").on_delete(OnDelete::Cascade);
    s.add_foreign_key("sessions", "countries").column("country_code").primary_key("code").name("from_country");
    s.add_foreign_key("sessions", "users");
    s.add_foreign_key("teams", "users").column("captain_id").on_delete(OnDelete::Cascade).deferrable(Deferrable::Deferred);
    s.execute("CREATE VIEW z AS SELECT id, title FROM posts WHERE views > 1");
    s.execute("CREATE VIEW a AS SELECT title FROM z");
    s.execute("CREATE TRIGGER posts_words AFTER INSERT ON posts BEGIN INSERT INTO words (rowid, title) VALUES (new.id, new.title); END");
}
