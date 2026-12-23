use noolara::prelude::*;

pub struct CreateUsers;

impl Migration for CreateUsers {
    fn change(&self, s: &mut Schema) {
        s.create_table("users", |t| {
            t.string("name").limit(60).not_null();
            t.string("email_address").not_null().unique();
            t.string("password_digest").not_null();
            t.timestamps();
        });
    }
}
