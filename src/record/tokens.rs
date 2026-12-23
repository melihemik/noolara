//! Tokens that stand for a record: [`Record::signed_id`](super::Record::signed_id) and
//! [`HasSecurePassword::password_reset_token`](super::HasSecurePassword::password_reset_token).

use super::db::Db;
use super::key::saved_key;
use super::model::Model;
use super::persistence::Record;
use crate::app::App;
use crate::error::Result;
use crate::security::{MessageVerifier, secure_compare};
use crate::support::time::now;
use chrono::Duration;

/// Tokens of one model for one purpose. Others don't fit.
fn verifier<M: Model>(app: &App, purpose: &str) -> MessageVerifier {
    app.message_verifier("record").for_purpose(&format!("{}/{purpose}", M::model_name()))
}

/// What a token tells about the state that the record had, without telling the state.
fn digest_of(state: &str, verifier: &MessageVerifier) -> String {
    if state.is_empty() { String::new() } else { verifier.digest(state)[..16].to_string() }
}

pub(super) fn generate<M: Model>(record: &M, purpose: &str, state: &str, expires_in: Option<Duration>) -> Result<String> {
    saved_key(record.id_value(), M::model_name(), "sign")?;
    let verifier = verifier::<M>(&App::current()?, purpose);
    verifier.generate_expiring(&(record.id(), digest_of(state, &verifier)), expires_in.map(|time| now() + time))
}

/// The record that a token stands for, if the token is genuine, still valid, and the state of the
/// record is the same.
pub(super) async fn find<M: Model>(db: &Db, purpose: &str, token: &str, state_of: impl Fn(&M) -> String) -> Result<Option<M>> {
    let verifier = verifier::<M>(&App::of(db)?, purpose);
    let Some((id, state)) = verifier.verify_expiring::<(M::Key, String)>(token) else { return Ok(None) };
    let record = M::where_eq(M::primary_key(), id).first(db).await?;
    Ok(record.filter(|record| secure_compare(digest_of(&state_of(record), &verifier).as_bytes(), state.as_bytes())))
}
