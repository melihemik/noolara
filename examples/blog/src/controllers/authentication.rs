//! Authentication helpers (`include Authentication`).

use crate::models::User;
use noolara::prelude::*;

/// The signed-in user, if any (cached for the request).
pub async fn current_user(c: &Context) -> noolara::Result<Option<User>> {
    if let Some(user) = c.local::<User>() {
        return Ok(Some(user));
    }
    let Some(id) = c.session_get::<i64>("user_id") else { return Ok(None) };
    match User::query().where_eq("id", id).first(c.db()?).await? {
        Some(user) => {
            c.set_local(user.clone());
            c.assign("current_user", &user);
            Ok(Some(user))
        }
        None => Ok(None),
    }
}

/// Use in `before_action`: redirect to the sign-in page unless signed in.
pub async fn require_authentication(c: &Context) -> noolara::Result<User> {
    match current_user(c).await? {
        Some(user) => Ok(user),
        None => {
            c.session_set("return_to_after_authenticating", c.request().fullpath());
            Err(Error::halt(Response::redirect("/session/new").alert("Please sign in.")))
        }
    }
}

pub fn start_session(c: &Context, user: &User) {
    c.reset_session();
    c.session_set("user_id", user.id);
}

pub fn terminate_session(c: &Context) {
    c.reset_session();
}

/// Where to go after signing in.
pub fn after_authentication_url(c: &Context) -> String {
    let url = c.session_remove("return_to_after_authenticating").and_then(|v| v.as_str().map(String::from));
    url.filter(|u| u.starts_with('/') && !u.starts_with("//")).unwrap_or_else(|| "/".into())
}
