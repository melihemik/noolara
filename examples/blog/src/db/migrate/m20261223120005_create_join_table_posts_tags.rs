use noolara::prelude::*;

pub struct CreateJoinTablePostsTags;

impl Migration for CreateJoinTablePostsTags {
    fn change(&self, s: &mut Schema) {
        s.create_join_table("posts", "tags");
    }
}
