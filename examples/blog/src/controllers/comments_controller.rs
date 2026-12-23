use super::authentication::current_user;
use crate::models::{Comment, Post};
use noolara::prelude::*;

/// Comments have no pages of their own: they come and go on the page of their post.
pub struct CommentsController;

impl Controller for CommentsController {}

impl Resource for CommentsController {
    /// POST /posts/1-hello-world/comments
    async fn create(c: Context) -> Result<Response> {
        let user = current_user(&c)?;
        let post = Post::visible_to(Some(&user)).find(c.db()?, c.id_of("post_id")?).await?;
        let mut comment = Comment::new_from(&c.params().expect("comment", &["body"])?)?;
        (comment.post, comment.user) = (post.clone().into(), user.into());
        match comment.save(c.db()?).await {
            Ok(()) => c
                .respond_to()
                .turbo_stream(|| c.render("create", context! { post, comment }))
                .html(|| Ok(c.redirect_to(format!("{}#{}", c.path_to(&post)?, comment.dom_id()))))
                .finish(),
            Err(Error::RecordInvalid(errors)) => c.render_status(422, "form", context! { post, comment, errors }),
            Err(e) => Err(e),
        }
    }

    /// DELETE /posts/1-hello-world/comments/2
    async fn destroy(c: Context) -> Result<Response> {
        let comment = Comment::query().includes("post").find(c.db()?, c.id()?).await?;
        if !comment.is_deletable_by(&current_user(&c)?)? {
            return Err(Error::Forbidden);
        }
        comment.destroy(c.db()?).await?;
        c.respond_to()
            .turbo_stream(|| Ok(TurboStream::new().remove(&comment.dom_id()).into_response()))
            .html(|| Ok(c.redirect_to(c.path_to(comment.post.required()?)?)))
            .finish()
    }
}
