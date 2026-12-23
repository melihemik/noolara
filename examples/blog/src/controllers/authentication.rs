//! Who is signed in. `ApplicationController` asks for it before every action.

use crate::models::{Session, User};
use noolara::prelude::*;

/// What everyone may see: all actions of a controller, or one of them.
const PUBLIC: &[&str] = &["passwords", "posts#index", "posts#show", "registrations", "sessions"];

const COOKIE: &str = "session_id";

/// Find out who it is, and ask those who aren't signed in to do so.
pub async fn authenticate(c: &Context) -> Result<()> {
    let action = format!("{}#{}", c.controller_name(), c.action_name());
    let is_public = PUBLIC.iter().any(|public| *public == c.controller_name() || *public == action);
    if resume_session(c).await?.is_some() || is_public {
        return Ok(());
    }
    if c.wants_json() {
        return Err(Error::Unauthorized);
    }
    if c.request().is_get() {
        c.session_set("return_to", c.request().fullpath());
    }
    Err(Error::halt(c.redirect_to(c.path_for("new_session", &[])?).alert(c.t("sessions.required"))))
}

/// The user who is signed in, or an error if nobody is.
pub fn current_user(c: &Context) -> Result<User> {
    c.local::<User>().ok_or(Error::Unauthorized)
}

/// The session that the browser has the cookie for.
pub async fn resume_session(c: &Context) -> Result<Option<Session>> {
    let Some(id) = c.signed_cookie::<i64>(COOKIE) else { return Ok(None) };
    let session = Session::query().where_eq("id", id).includes("user").first(c.db()?).await?;
    if let Some(session) = &session {
        let user = session.user.required()?;
        c.assign("current_user", user);
        c.set_local(user.clone());
        c.set_local(session.clone());
    }
    Ok(session)
}

/// Sign someone in, for as long as the browser keeps the cookie.
pub async fn start_session(c: &Context, user: &User) -> Result<()> {
    let session = Session {
        user_id: user.id.required()?,
        ip_address: c.remote_ip().into(),
        user_agent: c.header("user-agent").unwrap_or_default().into(),
        ..Default::default()
    };
    let session = Session::create(c.db()?, session).await?;
    c.set_signed_cookie(COOKIE, &session.id, CookieOptions::new().permanent())
}

/// Sign them out again, but only here.
pub async fn end_session(c: &Context) -> Result<()> {
    if let Some(session) = resume_session(c).await? {
        session.destroy(c.db()?).await?;
    }
    c.delete_cookie(COOKIE);
    c.reset_session();
    Ok(())
}

/// The page that someone wanted to see before they had to sign in.
pub fn return_to(c: &Context) -> String {
    let path = c.session_get("return_to").unwrap_or_else(|| "/".to_string());
    c.session_remove("return_to");
    path
}
