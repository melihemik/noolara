use noolara::prelude::*;

pub struct CreatePosts;

impl Migration for CreatePosts {
    fn change(&self, s: &mut Schema) {
        s.create_table("posts", |t| {
            t.references("user").not_null().foreign_key("users");
            t.string("title").limit(120).not_null();
            t.text("words").not_null();
            t.datetime("published_at").index();
            t.integer("comments_count").not_null().default(0);
            t.timestamps();
        });
    }
}
