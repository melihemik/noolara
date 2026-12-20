//! Optional MongoDB support (feature `mongodb`), configured by `[mongodb]` in
//! `config/settings.toml`.

use crate::config::Config;
use crate::error::{Error, Result};

pub use mongodb;

/// Connect using the `[mongodb]` section (`uri`, `db`).
pub async fn connect(config: &Config) -> Result<mongodb::Database> {
    let m = config.mongodb.as_ref().ok_or_else(|| Error::Config("missing [mongodb] configuration".into()))?;
    let client = mongodb::Client::with_uri_str(&m.uri).await.map_err(|e| Error::msg(format!("MongoDB: {e}")))?;
    Ok(client.database(&m.db))
}

/// Run `{ ping: 1 }` and return the server's answer.
pub async fn ping(db: &mongodb::Database) -> Result<serde_json::Value> {
    let doc = db.run_command(mongodb::bson::doc! { "ping": 1 }).await.map_err(|e| Error::msg(format!("MongoDB ping failed: {e}")))?;
    serde_json::to_value(&doc).map_err(Error::from)
}
