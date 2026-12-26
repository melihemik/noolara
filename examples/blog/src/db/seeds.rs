use crate::models::{Comment, Post, User};
use noolara::prelude::*;

/// What `cargo run -- db:seed` puts into the database: two people to sign in as, with the password
/// "password", and something to read.
pub async fn run(app: App) -> Result<()> {
    let db = app.db()?;
    if User::query().exists(db).await? {
        return Ok(());
    }
    let ada = user(db, "Ada").await?;
    let grace = user(db, "Grace").await?;

    let posts = [
        (&ada, "Hello, noolara!", HELLO, 9, "noolara, rust", "cover-1.webp"),
        (&grace, "Nanoseconds are eleven inches long", NANOSECONDS, 5, "hardware", "cover-2.webp"),
        (&ada, "Notes on the Analytical Engine", ENGINE, 2, "hardware, history", "cover-3.webp"),
    ];
    for (user, title, body, days, tags, cover) in posts {
        let mut post = Post {
            user: user.clone().into(),
            title: title.into(),
            body: body.into(),
            published_at: Some(days.days().ago()),
            tag_names: Some(tags.into()),
            ..Default::default()
        };
        post.cover.attach(Attachable::from_path(app.config().root.join("app/assets/images").join(cover)).await?);
        post.save(db).await?;
        let other = if user.id == ada.id { &grace } else { &ada };
        let comment = Comment {
            user: other.clone().into(),
            post: post.into(),
            body: "Thank you, I have learned something.".into(),
            ..Default::default()
        };
        Comment::create(db, comment).await?;
    }
    Post::create(db, Post { user: ada.into(), title: "Not finished yet".into(), body: "Only Ada sees this.".into(), ..Default::default() })
        .await?;
    Ok(())
}

async fn user(db: &Db, name: &str) -> Result<User> {
    let user = User {
        name: name.into(),
        email_address: format!("{}@example.com", name.to_lowercase()),
        password: Some("password".into()),
        ..Default::default()
    };
    User::create(db, user).await
}

const HELLO: &str = "\
<div>This page is <strong>app/views/posts/show.html</strong>, and what it says comes from <strong>src/db/seeds.rs</strong>.</div>
<h1>To begin with</h1>
<ol>
<li>Open it in two windows, and sign in as <strong>ada@example.com</strong> in one of them and as \
<strong>grace@example.com</strong> in the other. The password is <strong>password</strong>.</li>
<li>Write a comment: it appears in both.</li>
<li>Ada can edit this text, and drag a picture into it.</li>
</ol>
<div>What happens in the background is in the log, such as the mail that the author of a post gets about a comment. \
In development, <a href=\"/noolara/mailers\">this page</a> shows what the mails look like.</div>";

const NANOSECONDS: &str = "\
<div>That is how far light gets in a billionth of a second, which is why computers have to be small if they are to be fast.<br><br>\
I have a wire of this length on my desk. A microsecond is a coil of almost a thousand feet, and programmers should \
wear one around their neck, so that they know what they <em>throw away</em>.</div>";

const ENGINE: &str = "\
<blockquote>It weaves algebraical patterns just as the loom weaves flowers and leaves.</blockquote>
<div>It can do whatever we know how to order it to perform, and it might act upon other things besides numbers: \
if somebody taught it how sounds relate to each other, it could compose pieces of music.</div>";
