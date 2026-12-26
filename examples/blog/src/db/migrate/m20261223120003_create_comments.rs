use noolara::prelude::*;

pub struct CreateComments;

impl Migration for CreateComments {
    fn change(&self, s: &mut Schema) {
        s.create_table("comments", |t| {
            t.references("post").not_null().foreign_key("posts");
            t.references("user").not_null().foreign_key("users");
            t.text("body").not_null();
            t.string("reply_token").not_null().unique();
            t.timestamps();
        });
    }
}
