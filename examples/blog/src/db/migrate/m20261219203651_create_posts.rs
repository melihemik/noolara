use noolara::prelude::*;

/// CreatePosts
pub struct Migration;

impl noolara::record::Migration for Migration {
    fn version(&self) -> &'static str {
        "20261219203651"
    }

    fn name(&self) -> &'static str {
        "CreatePosts"
    }

    fn change(&self, s: &mut Schema) {
        s.create_table("posts", |t| {
            t.string("title");
            t.text("body");
            t.boolean("published").not_null().default(false);
            t.timestamps();
        });
    }
}
