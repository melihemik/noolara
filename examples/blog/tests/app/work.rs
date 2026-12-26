//! What isn't done by an action: jobs, channels and commands.

use crate::support::{signed_in, visitor};
use blog::jobs::{AnnouncePostJob, ForgetSessionsJob};
use blog::models::{Post, Session};
use blog::tasks;
use noolara::prelude::*;

#[tokio::test]
async fn posts_are_announced_when_they_are_due() {
    let client = visitor().await;
    let (app, db) = (client.app(), client.db());
    let mut post: Post = client.fixture("draft").await;
    let tomorrow = 1.day().from_now();
    post.published_at = Some(tomorrow);
    post.save(db).await.unwrap();
    let job = app.jobs().enqueued().remove(0);
    assert_eq!((&*job.name, job.run_at), ("AnnouncePostJob", Some(tomorrow)));

    let post_id = post.id.unwrap();
    let job = || AnnouncePostJob { post_id };
    job().perform(app.clone()).await.unwrap();
    assert!(app.cable().broadcasts(("posts", "tr")).is_empty(), "it isn't due yet");
    client.travel_to(tomorrow);
    job().perform(app.clone()).await.unwrap();
    let html = |locale| app.cable().broadcasts(("posts", locale))[0].to_string();
    assert!(html("en").contains("Not finished yet") && html("en").contains("no comments"));
    assert!(html("tr").contains("yorum yok"));
}

#[tokio::test]
async fn old_sessions_are_forgotten() {
    let client = signed_in("ada").await;
    ForgetSessionsJob { days: 90 }.perform(client.app().clone()).await.unwrap();
    client.get("/posts/new").await.assert_ok();
    Session::query().update_all(client.db(), &[("updated_at", 91.days().ago().into())]).await.unwrap();
    ForgetSessionsJob { days: 90 }.perform(client.app().clone()).await.unwrap();
    client.get("/posts/new").await.assert_redirected_to("/session/new");
}

#[tokio::test]
async fn readers_are_counted() {
    let client = signed_in("ada").await;
    let (post, draft): (Post, Post) = (client.fixture("engine").await, client.fixture("draft").await);
    let cable = client.cable().await;
    let first = cable.subscribe("ReadersChannel", json!({ "id": post.id })).await;
    assert_eq!(first.receive().await, json!({ "readers": 1 }));

    let other_cable = client.new_session().cable().await;
    assert!(other_cable.try_subscribe("ReadersChannel", json!({ "id": draft.id })).await.is_none(), "only Ada sees this one");
    let second = other_cable.subscribe("ReadersChannel", json!({ "id": post.id })).await;
    assert_eq!((first.receive().await, second.receive().await), (json!({ "readers": 2 }), json!({ "readers": 2 })));
    second.unsubscribe().await;
    assert_eq!(first.receive().await, json!({ "readers": 1 }));
}

#[tokio::test]
async fn importing_files() {
    let client = visitor().await;
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    let files = [("one.txt", "One title\n\nAnd its text.\n"), ("two.txt", "Nothing but a title")];
    let mut args = vec!["grace@example.com".to_string()];
    for (name, text) in files {
        std::fs::write(dir.join(name), text).unwrap();
        args.push(dir.join(name).display().to_string());
    }
    // The second one has no text, so there are none.
    let count = Post::count(client.db()).await.unwrap();
    let error = tasks::posts::import(client.app().clone(), args.clone()).await.unwrap_err();
    assert!(error.to_string().contains("Text can't be blank"), "{error}");
    assert_eq!(Post::count(client.db()).await.unwrap(), count);

    args.pop();
    tasks::posts::import(client.app().clone(), args).await.unwrap();
    let post = Post::query().includes("body").last(client.db()).await.unwrap().unwrap();
    assert_eq!((&*post.title, post.body.get().unwrap().source(), post.published_at), ("One title", "<div>And its text.</div>", None));
}
