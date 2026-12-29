//! The tables as they are after the last migration, written by `db:migrate`. Change them with a
//! migration, not here.
//!
//! New databases are made from this file, for tests too: that's faster than all migrations.

use noolara::prelude::*;
use noolara::record::{Dialect, OnDelete};

#[rustfmt::skip]
pub fn define(s: &mut Schema) {
    s.version("20260101000003", Dialect::MySql);

    s.execute(r"CREATE FUNCTION `twice`(n int) RETURNS int
    DETERMINISTIC
RETURN n * 2");

    s.create_table("authors", |t| {
        t.id(ColumnType::Uuid).default_sql("uuid()");
        t.comment(r#"it's "us""#);
        t.string("key").limit(20).collation("utf8mb4_bin");
        t.string("full name").limit(20).not_null();
        t.string("latin").limit(9).collation("latin1_swedish_ci");
        t.datetime("seen").default_sql("CURRENT_TIMESTAMP(6) ON UPDATE CURRENT_TIMESTAMP(6)");
        t.decimal("neg").precision(10, 2).default(-1.5);
        t.column("size", "int unsigned");
        t.text("body");
        t.column("kind", "enum('a','b,c')").default("a");
        t.integer("twice").virtual_as("`neg` * 2");
        t.string("up").generated_as("concat(upper(`latin`),_latin1' ',`size`)");
        t.index(&["full name(10)", "size DESC"], false).name("by_name");
        t.index(&["key"], true).name("key");
        t.index(&["latin"], false).name("latin");
        t.index(&["body"], false).using("fulltext").name("words");
        t.check_constraint("(`neg` < 0) and (`key` <> _utf8mb4'x)')").name("authors_chk_1");
    });

    s.create_table("countries", |t| {
        t.primary_key("code", ColumnType::String(Some(2)));
        t.string("name").not_null().comment(r#"in "English""#);
        t.datetime("created_at");
    });

    s.execute(r"CREATE TABLE `hidden` (
  `id` bigint NOT NULL AUTO_INCREMENT,
  `secret` int DEFAULT NULL /*!80023 INVISIBLE */,
  `author` char(36) DEFAULT NULL,
  `body` text,
  PRIMARY KEY (`id`),
  KEY `written_by` (`author`),
  FULLTEXT KEY `ngrams` (`body`) /*!50100 WITH PARSER `ngram` */
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci ROW_FORMAT=COMPRESSED");
    s.change_table_comment("hidden", None, Some("x"));

    s.create_table("lines", |t| {
        t.primary_key_on(&["shop_id", "number"]);
        t.bigint("shop_id").not_null();
        t.integer("number").not_null();
        t.integer("country");
        t.index(&["country"], false).name("fk_lines_country");
    });

    s.create_table("parcels", |t| {
        t.bigint("shop_id").not_null();
        t.integer("line_number");
        t.integer("next_number");
        t.index(&["shop_id", "line_number"], false).name("fk_parcels_shop_id_line_number");
        t.index(&["shop_id", "next_number"], false).name("next_line");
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
        t.time("at").default("10:30:00.000000");
        t.datetime("seen_at").default_sql("now()");
        t.bigint("user_id").not_null();
        t.bigint("editor_id");
        t.string("subject_type");
        t.bigint("subject_id");
        t.string("shout").generated_as("upper(`title`)");
        t.json("labels").not_null().default(json!([]));
        t.timestamps();
        t.index(&["editor_id"], false);
        t.index(&["user_id"], false);
        t.index(&["views", "created_at DESC"], false);
        t.index(&["token"], true).name("one_token");
        t.check_constraint("`price` < 1000").name("cheap");
        t.check_constraint("`views` >= 0").name("chk_5d73f31335");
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
        t.index(&["country_code"], false).name("from_country");
        t.index(&["user_id"], false);
        t.index(&["user_id", "key"], true).name("unique_sessions_on_user_id_and_key");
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

    s.add_foreign_key("hidden", "authors").column("author").on_delete(OnDelete::Nullify).name("written_by");
    s.add_foreign_key("lines", "small").column("country");
    s.add_foreign_key("parcels", "lines").column("shop_id, line_number").primary_key("shop_id, number").on_delete(OnDelete::Cascade);
    s.add_foreign_key("parcels", "lines").column("shop_id, next_number").primary_key("shop_id, number").name("next_line");
    s.add_foreign_key("posts", "users").column("editor_id").on_delete(OnDelete::Nullify).on_update(OnDelete::Cascade);
    s.add_foreign_key("posts", "users").on_delete(OnDelete::Cascade);
    s.add_foreign_key("sessions", "countries").column("country_code").primary_key("code").name("from_country");
    s.add_foreign_key("sessions", "users");
    s.execute("CREATE VIEW `z` AS select `posts`.`id` AS `id`,`posts`.`title` AS `title` from `posts` where (`posts`.`views` > 1) WITH CASCADED CHECK OPTION");
    s.execute("CREATE SQL SECURITY INVOKER VIEW `a` AS select `z`.`title` AS `title` from `z`");
    s.execute("CREATE TRIGGER `touch` BEFORE INSERT ON `posts` FOR EACH ROW BEGIN SET NEW.stars = 1; SET NEW.size = -2; END");
}
