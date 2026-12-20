use crate::models::Post;
use noolara::prelude::*;

pub struct PostsController;

impl Controller for PostsController {
    /// Anyone can read; writing requires a signed-in user.
    async fn before_action(c: &mut Context) -> noolara::Result<()> {
        crate::controllers::authentication::current_user(c).await?;
        if c.action_in(&["new", "create", "edit", "update", "destroy"]) {
            crate::controllers::authentication::require_authentication(c).await?;
        }
        Ok(())
    }
}

/// Only allow a list of trusted parameters through.
fn post_params(c: &Context) -> noolara::Result<Params> {
    c.params().expect("post", &["title", "body", "published"])
}

impl Resource for PostsController {
    /// GET /posts
    async fn index(c: Context) -> noolara::Result<Response> {
        let posts = Post::query().order_desc("id").load(c.db()?).await?;
        c.respond_to().html(|| c.render("posts/index", context! { posts => &posts })).json(|| c.json(&posts)).finish()
    }

    /// GET /posts/:id
    async fn show(c: Context) -> noolara::Result<Response> {
        let post = Post::find(c.db()?, c.id()?).await?;
        let comments = post.comments().load(c.db()?).await?;
        c.respond_to().html(|| c.render("posts/show", context! { post => &post, comments => &comments })).json(|| c.json(&post)).finish()
    }

    /// GET /posts/new
    async fn new(c: Context) -> noolara::Result<Response> {
        c.render("posts/new", context! { post => Post::default() })
    }

    /// GET /posts/:id/edit
    async fn edit(c: Context) -> noolara::Result<Response> {
        let post = Post::find(c.db()?, c.id()?).await?;
        c.render("posts/edit", context! { post })
    }

    /// POST /posts
    async fn create(c: Context) -> noolara::Result<Response> {
        let mut post = Post::new_from(&post_params(&c)?)?;
        match post.save(c.db()?).await {
            Ok(()) => {
                let id = post.to_param();
                c.respond_to()
                    .html(|| Ok(c.redirect_to(c.path_for("post", &[&id])?).notice("Post was successfully created.")))
                    .json(|| Ok(c.json(&post)?.with_status(201)))
                    .finish()
            }
            Err(Error::RecordInvalid(errors)) => c
                .respond_to()
                .html(|| c.render_status(422, "posts/new", context! { post => &post, errors => errors.to_json() }))
                .json(|| Ok(c.json(&errors)?.with_status(422)))
                .finish(),
            Err(e) => Err(e),
        }
    }

    /// PATCH/PUT /posts/:id
    async fn update(c: Context) -> noolara::Result<Response> {
        let db = c.db()?;
        let mut post = Post::find(db, c.id()?).await?;
        match post.update(db, &post_params(&c)?).await {
            Ok(()) => {
                let id = post.to_param();
                c.respond_to()
                    .html(|| Ok(c.redirect_to(c.path_for("post", &[&id])?).notice("Post was successfully updated.")))
                    .json(|| c.json(&post))
                    .finish()
            }
            Err(Error::RecordInvalid(errors)) => c
                .respond_to()
                .html(|| c.render_status(422, "posts/edit", context! { post => &post, errors => errors.to_json() }))
                .json(|| Ok(c.json(&errors)?.with_status(422)))
                .finish(),
            Err(e) => Err(e),
        }
    }

    /// DELETE /posts/:id
    async fn destroy(c: Context) -> noolara::Result<Response> {
        let db = c.db()?;
        let post = Post::find(db, c.id()?).await?;
        post.destroy(db).await?;
        c.respond_to()
            .html(|| Ok(c.redirect_to(c.path_for("posts", &[])?).notice("Post was successfully destroyed.")))
            .json(|| Ok(Response::no_content()))
            .finish()
    }
}
