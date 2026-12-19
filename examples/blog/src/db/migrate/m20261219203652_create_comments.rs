use noolara::prelude::*;

/// CreateComments
pub struct Migration;

impl noolara::record::Migration for Migration {
    fn version(&self) -> &'static str {
        "20261219203652"
    }

    fn name(&self) -> &'static str {
        "CreateComments"
    }

    fn change(&self, s: &mut Schema) {
        s.create_table("comments", |t| {
            t.references("post").not_null().foreign_key("posts");
            t.string("author");
            t.text("body");
            t.timestamps();
        });
    }
}
