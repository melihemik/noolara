use crate::models::Post;
use noolara::prelude::*;

/// `cargo run -- db:seed`
pub async fn run(app: App) -> noolara::Result<()> {
    let db = app.db().ok_or_else(|| Error::msg("no database"))?;
    if Post::count(db).await? == 0 {
        Post::create(
            db,
            Post {
                title: "Hello, noolara!".into(),
                body: "This post was created by db/seeds.".into(),
                published: true,
                ..Default::default()
            },
        )
        .await?;
    }
    Ok(())
}
