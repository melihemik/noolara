//! The tables as they are after the last migration, written by `db:migrate`. Change them with a
//! migration, not here.
//!
//! New databases are made from this file, for tests too: that's faster than all migrations.

use noolara::prelude::*;
use noolara::record::Dialect;

#[rustfmt::skip]
pub fn define(s: &mut Schema) {
    s.version("20261223120005", Dialect::Sqlite);

    s.create_table("comments", |t| {
        t.bigint("post_id").not_null();
        t.bigint("user_id").not_null();
        t.text("body").not_null();
        t.string("reply_token").not_null();
        t.timestamps();
        t.index(&["post_id"], false);
        t.index(&["reply_token"], true);
        t.index(&["user_id"], false);
    });

    s.create_table("posts", |t| {
        t.bigint("user_id").not_null();
        t.string("title").limit(120).not_null();
        t.text("words").not_null();
        t.datetime("published_at");
        t.integer("comments_count").not_null().default(0);
        t.timestamps();
        t.index(&["published_at"], false);
        t.index(&["user_id"], false);
    });

    s.create_table("posts_tags", |t| {
        t.without_id();
        t.bigint("post_id").not_null();
        t.bigint("tag_id").not_null();
        t.index(&["post_id", "tag_id"], true);
        t.index(&["tag_id"], false);
    });

    s.create_table("sessions", |t| {
        t.bigint("user_id").not_null();
        t.string("ip_address");
        t.text("user_agent");
        t.timestamps();
        t.index(&["user_id"], false);
    });

    s.create_table("tags", |t| {
        t.string("name").limit(40).not_null();
        t.timestamps();
        t.index(&["name"], true);
    });

    s.create_table("users", |t| {
        t.string("name").limit(60).not_null();
        t.string("email_address").not_null();
        t.string("password_digest").not_null();
        t.timestamps();
        t.index(&["email_address"], true);
    });

    s.add_foreign_key("comments", "posts");
    s.add_foreign_key("comments", "users");
    s.add_foreign_key("posts", "users");
    s.add_foreign_key("sessions", "users");
}
