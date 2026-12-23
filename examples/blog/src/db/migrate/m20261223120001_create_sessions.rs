use noolara::prelude::*;

pub struct CreateSessions;

impl Migration for CreateSessions {
    fn change(&self, s: &mut Schema) {
        s.create_table("sessions", |t| {
            t.references("user").not_null();
            t.string("ip_address");
            t.text("user_agent");
            t.timestamps();
        });
    }
}
