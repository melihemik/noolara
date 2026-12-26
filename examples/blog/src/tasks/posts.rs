use crate::models::{Post, User};
use noolara::prelude::*;

/// The first line of a file is the title, and the rest is the text.
pub async fn import(app: App, args: Vec<String>) -> Result<()> {
    let Some((email, files)) = args.split_first() else {
        return Err(Error::msg("whose posts are they? posts:import EMAIL FILE ..."));
    };
    let user = User::query().where_eq("email_address", email).first_or_err(app.db()?).await?;
    // Either all of them, or none.
    app.db()?
        .transaction(async |db| {
            for file in files {
                let text = tokio::fs::read_to_string(file).await?;
                let (title, body) = text.trim().split_once('\n').unwrap_or((&text, ""));
                let body = RichText::from_plain_text(body.trim());
                let mut post = Post { title: title.into(), body: body.into(), ..Default::default() };
                post.user = user.clone().into();
                post.save(&db).await?;
                println!("{file} is /posts/{}", post.to_param());
            }
            Ok(())
        })
        .await
}
