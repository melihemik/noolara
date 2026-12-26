//! Names for records of any model: [`GlobalId`].

use super::db::Db;
use super::key::saved_key;
use super::model::Model;
use super::persistence::Record;
use crate::app::App;
use crate::error::{Error, Result};
use crate::http::url::{decode, encode_segment};
use crate::security::MessageVerifier;
use crate::support::parameterize;
use crate::support::time::now;
use chrono::Duration;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt::{Display, Formatter};
use std::str::FromStr;

/// Names a record, whatever model it is of: `gid://blog/User/1` (`GlobalID`).
///
/// ```no_run
/// use noolara::prelude::*;
/// use noolara::record::GlobalId;
///
/// # #[derive(Model, Clone, Debug, Default)] struct User { id: Id, name: String }
/// # impl Model for User {}
/// # #[derive(Model, Clone, Debug, Default)] struct Team { id: Id, name: String }
/// # impl Model for Team {}
/// /// For a job about something that belongs to a person or a team, for example.
/// async fn name_of(db: &Db, owner: &GlobalId) -> Result<Option<String>> {
///     Ok(match owner.model() {
///         "User" => owner.find::<User>(db).await?.map(|user| user.name),
///         "Team" => owner.find::<Team>(db).await?.map(|team| team.name),
///         _ => None,
///     })
/// }
///
/// # async fn f(db: &Db, user: User) -> Result<()> {
/// let owner = user.to_global_id()?;
/// assert_eq!(owner.to_string(), "gid://blog/User/1");
/// assert_eq!(name_of(db, &owner).await?, Some(user.name));
/// # Ok(()) }
/// ```
///
/// As JSON it's a string, so it can be a field of a job. Everybody can write such a name. One that
/// comes back from a browser has to be [signed](Self::sign).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GlobalId {
    app: String,
    model: String,
    id: String,
}

/// Global ids for one purpose. Others don't fit.
fn verifier(app: &App, purpose: &str) -> MessageVerifier {
    app.message_verifier("global id").for_purpose(purpose)
}

impl GlobalId {
    pub(crate) fn of<M: Model>(app: &App, record: &M) -> Result<GlobalId> {
        let id = saved_key(record.id_value(), M::model_name(), "name")?;
        Ok(Self::new(app, M::model_name(), &id.to_string()))
    }

    pub(crate) fn new(app: &App, model: &str, id: &str) -> GlobalId {
        let name = parameterize(&app.config().app_name);
        GlobalId { app: if name.is_empty() { "app".into() } else { name }, model: model.into(), id: id.into() }
    }

    /// The app that the record belongs to: `blog`
    pub fn app(&self) -> &str {
        &self.app
    }

    /// The [name of the model](super::ModelSchema::model_name): `User`
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The key of the record, as text.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The record, if it's one of this model and still there.
    pub async fn find<M: Model>(&self, db: &Db) -> Result<Option<M>> {
        if self.model != M::model_name() {
            return Ok(None);
        }
        M::where_eq(M::primary_key(), self.id.as_str()).first(db).await
    }

    /// A token that stands for it and can't be made up, for links and forms (`to_signed_global_id`).
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # use noolara::record::GlobalId;
    /// # #[derive(Model, Clone, Debug, Default)] struct User { id: Id }
    /// # impl Model for User {}
    /// # async fn f(db: &Db, user: User) -> Result<()> {
    /// let token = user.to_global_id()?.sign("share", 7.days())?;
    /// // ... and when it comes back:
    /// if let Some(shared) = GlobalId::verify("share", &token)? {
    ///     let user = shared.find::<User>(db).await?;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// It's only good for one purpose, until `expires_in` is over (`None`: forever). Needs an app,
    /// see [`App::current`]. If it's always the same model, there is also [`Record::signed_id`].
    pub fn sign(&self, purpose: &str, expires_in: impl Into<Option<Duration>>) -> Result<String> {
        self.sign_with(&App::current()?, purpose, expires_in.into())
    }

    pub(crate) fn sign_with(&self, app: &App, purpose: &str, expires_in: Option<Duration>) -> Result<String> {
        verifier(app, purpose).generate_expiring(self, expires_in.map(|time| now() + time))
    }

    /// What a [signed](Self::sign) token stands for, if it's genuine and (still) valid.
    pub fn verify(purpose: &str, token: &str) -> Result<Option<GlobalId>> {
        Ok(Self::verify_with(&App::current()?, purpose, token))
    }

    pub(crate) fn verify_with(app: &App, purpose: &str, token: &str) -> Option<GlobalId> {
        verifier(app, purpose).verify_expiring(token)
    }
}

impl Display for GlobalId {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "gid://{}/{}/{}", self.app, self.model, encode_segment(&self.id))
    }
}

impl FromStr for GlobalId {
    type Err = Error;

    fn from_str(text: &str) -> Result<GlobalId> {
        let parts = text.strip_prefix("gid://").map(|rest| rest.split('/').collect::<Vec<_>>());
        match parts.as_deref() {
            Some([app, model, id]) if [app, model, id].iter().all(|part| !part.is_empty()) => {
                Ok(GlobalId { app: app.to_string(), model: model.to_string(), id: decode(id).into_owned() })
            }
            _ => Err(Error::msg(format!("{text:?} is no global id, which looks like gid://app/Model/1"))),
        }
    }
}

impl Serialize for GlobalId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for GlobalId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_text() {
        let id: GlobalId = "gid://blog/Admin::User/1".parse().unwrap();
        assert_eq!((id.app(), id.model(), id.id()), ("blog", "Admin::User", "1"));
        assert_eq!(id.to_string(), "gid://blog/Admin::User/1");
        let odd = GlobalId { app: "a".into(), model: "Page".into(), id: "çay/ü?".into() };
        assert_eq!(odd.to_string(), "gid://a/Page/%C3%A7ay%2F%C3%BC%3F");
        assert_eq!(serde_json::from_value::<GlobalId>(serde_json::to_value(&odd).unwrap()).unwrap(), odd);
        for wrong in ["", "gid://blog/User", "gid://blog/User/", "gid://blog/User/1/2", "http://blog/User/1", "User/1"] {
            assert!(wrong.parse::<GlobalId>().unwrap_err().to_string().contains("is no global id"), "{wrong}");
        }
    }
}
