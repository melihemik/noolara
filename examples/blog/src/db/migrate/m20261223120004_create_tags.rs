use noolara::prelude::*;

pub struct CreateTags;

impl Migration for CreateTags {
    fn change(&self, s: &mut Schema) {
        s.create_table("tags", |t| {
            t.string("name").limit(40).not_null().unique();
            t.timestamps();
        });
    }
}
