use crate::models::Comment;
use noolara::prelude::*;

pub struct CommentsController;

impl Controller for CommentsController {}

/// Only allow a list of trusted parameters through.
fn comment_params(c: &Context) -> noolara::Result<Params> {
    c.params().expect("comment", &["post_id", "author", "body"])
}

impl Resource for CommentsController {
    /// GET /comments
    async fn index(c: Context) -> noolara::Result<Response> {
        let comments = Comment::query().order_desc("id").all(c.db()?).await?;
        c.respond_to().html(|| c.render("comments/index", context! { comments => &comments })).json(|| c.json(&comments)).finish()
    }

    /// GET /comments/:id
    async fn show(c: Context) -> noolara::Result<Response> {
        let comment = Comment::find(c.db()?, c.id()?).await?;
        c.respond_to().html(|| c.render("comments/show", context! { comment => &comment })).json(|| c.json(&comment)).finish()
    }

    /// GET /comments/new
    async fn new(c: Context) -> noolara::Result<Response> {
        // `/comments/new?post_id=1` pre-fills the post.
        let comment = Comment { post_id: c.param_as("post_id").unwrap_or_default(), ..Default::default() };
        c.render("comments/new", context! { comment })
    }

    /// GET /comments/:id/edit
    async fn edit(c: Context) -> noolara::Result<Response> {
        let comment = Comment::find(c.db()?, c.id()?).await?;
        c.render("comments/edit", context! { comment })
    }

    /// POST /comments
    async fn create(c: Context) -> noolara::Result<Response> {
        let mut comment = Comment::new_from(&comment_params(&c)?)?;
        match comment.save(c.db()?).await {
            Ok(()) => {
                let id = comment.to_param();
                c.respond_to()
                    .html(|| Ok(c.redirect_to(c.path_for("comment", &[&id])?).notice("Comment was successfully created.")))
                    .json(|| Ok(c.json(&comment)?.with_status(201)))
                    .finish()
            }
            Err(Error::RecordInvalid(errors)) => c
                .respond_to()
                .html(|| c.render_status(422, "comments/new", context! { comment => &comment, errors => errors.to_json() }))
                .json(|| Ok(c.json(&errors)?.with_status(422)))
                .finish(),
            Err(e) => Err(e),
        }
    }

    /// PATCH/PUT /comments/:id
    async fn update(c: Context) -> noolara::Result<Response> {
        let db = c.db()?;
        let mut comment = Comment::find(db, c.id()?).await?;
        match comment.update(db, &comment_params(&c)?).await {
            Ok(()) => {
                let id = comment.to_param();
                c.respond_to()
                    .html(|| Ok(c.redirect_to(c.path_for("comment", &[&id])?).notice("Comment was successfully updated.")))
                    .json(|| c.json(&comment))
                    .finish()
            }
            Err(Error::RecordInvalid(errors)) => c
                .respond_to()
                .html(|| c.render_status(422, "comments/edit", context! { comment => &comment, errors => errors.to_json() }))
                .json(|| Ok(c.json(&errors)?.with_status(422)))
                .finish(),
            Err(e) => Err(e),
        }
    }

    /// DELETE /comments/:id
    async fn destroy(c: Context) -> noolara::Result<Response> {
        let db = c.db()?;
        let comment = Comment::find(db, c.id()?).await?;
        comment.destroy(db).await?;
        c.respond_to()
            .html(|| Ok(c.redirect_to(c.path_for("comments", &[])?).notice("Comment was successfully destroyed.")))
            .json(|| Ok(Response::no_content()))
            .finish()
    }
}
