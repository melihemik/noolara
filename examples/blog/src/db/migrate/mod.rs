mod m20261219203651_create_posts;
mod m20261219203652_create_comments;
mod m20261219203653_create_users;
// noolara:modules

/// All migrations, oldest first (`generate migration` keeps this list up to date).
pub fn all() -> Vec<Box<dyn noolara::record::Migration>> {
    vec![
        Box::new(m20261219203651_create_posts::Migration),
        Box::new(m20261219203652_create_comments::Migration),
        Box::new(m20261219203653_create_users::Migration),
        // noolara:migrations
    ]
}
