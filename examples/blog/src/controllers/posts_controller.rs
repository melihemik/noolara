use super::authentication::current_user;
use crate::models::{Post, Tag, User};
use noolara::prelude::*;

pub struct PostsController;

impl Controller for PostsController {}

impl Resource for PostsController {
    /// GET /posts, also as JSON and as a feed: /posts.json and /posts.atom
    async fn index(c: Context) -> Result<Response> {
        let (q, tag) = (c.param("q").filter(|q| q.is_present()), c.param("tag"));
        let posts = Post::visible_to(c.local::<User>().as_ref())
            .scope_some(q.as_ref(), |posts, q| posts.merge(Post::containing(q)))
            .scope_some(tag.as_ref(), |posts, tag| posts.merge(Post::tagged(tag)))
            .includes("user, tags, cover, body")
            .order_by(Order::desc("published_at").nulls_first())
            .paginate(c.db()?, c.param_as("page").unwrap_or(1), 5)
            .await?;
        let tags = Tag::popular(c.db()?, 20).await?;
        c.respond_to()
            .html(|| c.render("index", context! { posts, tags, q, tag }))
            .json(|| c.json(&posts.items.iter().map(Post::to_json).collect::<Result<Vec<_>>>()?))
            .format(Format::Other("atom".into()), || c.render("index", context! { posts => &posts.items }))
            .finish()
    }

    /// GET /posts/1-hello-world
    async fn show(c: Context) -> Result<Response> {
        let posts = Post::visible_to(c.local::<User>().as_ref());
        let post = posts.includes("user, tags, cover, body, comments.user").find(c.db()?, c.id()?).await?;
        c.respond_to().html(|| c.render("show", context! { post })).json(|| c.json(&post.to_json()?)).finish()
    }

    /// GET /posts/new
    async fn new(c: Context) -> Result<Response> {
        c.render("new", context! { post => Post::default() })
    }

    /// GET /posts/1-hello-world/edit
    async fn edit(c: Context) -> Result<Response> {
        let mut post = own_post(&c).await?;
        post.tag_names = Some(post.tags.get()?.iter().map(|tag| tag.name.as_str()).collect::<Vec<_>>().join(", "));
        c.render("edit", context! { post })
    }

    /// POST /posts
    async fn create(c: Context) -> Result<Response> {
        let mut post = Post::new_from(&post_params(&c)?)?;
        post.user = current_user(&c)?.into();
        match post.save(c.db()?).await {
            Ok(()) => Ok(c.redirect_to(c.path_to(&post)?).notice(c.t(".done"))),
            Err(Error::RecordInvalid(errors)) => c.render_status(422, "new", context! { post, errors }),
            Err(e) => Err(e),
        }
    }

    /// PATCH /posts/1-hello-world
    async fn update(c: Context) -> Result<Response> {
        let mut post = own_post(&c).await?;
        match post.update(c.db()?, &post_params(&c)?).await {
            Ok(()) => Ok(c.redirect_to(c.path_to(&post)?).notice(c.t(".done"))),
            Err(Error::RecordInvalid(errors)) => c.render_status(422, "edit", context! { post, errors }),
            Err(e) => Err(e),
        }
    }

    /// DELETE /posts/1-hello-world
    async fn destroy(c: Context) -> Result<Response> {
        own_post(&c).await?.destroy(c.db()?).await?;
        Ok(c.redirect_to(c.path_for("posts", &[])?).notice(c.t(".done")))
    }
}

/// Only its author can change a post. For everybody else it isn't there: that's a 404.
async fn own_post(c: &Context) -> Result<Post> {
    current_user(c)?.posts().includes("tags, cover, body").find(c.db()?, c.id()?).await
}

/// What people may fill in.
fn post_params(c: &Context) -> Result<Params> {
    c.params().expect("post", &["title", "body", "tag_names", "published_at", "cover"])
}
