//! Changes to the tables, the oldest first. `cargo run -- generate migration` adds more.

mod m20261223120000_create_users;
mod m20261223120001_create_sessions;
mod m20261223120002_create_posts;
mod m20261223120003_create_comments;
mod m20261223120004_create_tags;
mod m20261223120005_create_join_table_posts_tags;

use noolara::prelude::*;

pub fn all() -> Vec<Box<dyn Migration>> {
    vec![
        Box::new(m20261223120000_create_users::CreateUsers),
        Box::new(m20261223120001_create_sessions::CreateSessions),
        Box::new(m20261223120002_create_posts::CreatePosts),
        Box::new(m20261223120003_create_comments::CreateComments),
        Box::new(m20261223120004_create_tags::CreateTags),
        Box::new(m20261223120005_create_join_table_posts_tags::CreateJoinTablePostsTags),
        // noolara:migrations
    ]
}
