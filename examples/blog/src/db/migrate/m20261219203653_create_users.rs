use noolara::prelude::*;

/// CreateUsers
pub struct Migration;

impl noolara::record::Migration for Migration {
    fn version(&self) -> &'static str {
        "20261219203653"
    }

    fn name(&self) -> &'static str {
        "CreateUsers"
    }

    fn change(&self, s: &mut Schema) {
        s.create_table("users", |t| {
            t.string("email_address").not_null().unique();
            t.string("password_digest").not_null();
            t.timestamps();
        });
    }
}
