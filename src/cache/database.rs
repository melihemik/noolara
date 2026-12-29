//! Entries in a table (`Solid Cache`).

use super::{CacheStore, Cleaning, Count};
use crate::error::Result;
use crate::record::insert::upsert_rows;
use crate::record::{ColumnType, Db, Dialect, Migration, Query, Schema, ToValue, Value};
use crate::security::sha256_hex;
use crate::support::time::now;
use chrono::{DateTime, Duration, Utc};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

const ENTRIES: &str = "noolara_cache_entries";
const SESSIONS: &str = "noolara_sessions";

/// How many keys a statement is about at most.
const BATCH: usize = 1000;
/// How much one statement writes at most, unless a single value is larger. Databases have limits.
const STATEMENT_BYTES: usize = 4 * 1024 * 1024;
/// What a row takes besides its value, roughly.
const OVERHEAD: usize = 150;

/// Keeps entries in the table `noolara_cache_entries`, where all servers of an app find them
/// (`Solid Cache`).
#[derive(Clone)]
pub struct DatabaseStore {
    db: Db,
    table: &'static str,
    max_bytes: Option<u64>,
    cleaning: Arc<Cleaning>,
}

impl DatabaseStore {
    pub fn new(db: &Db, max_bytes: u64) -> Self {
        Self::with_table(db, ENTRIES, Some(max_bytes))
    }

    /// Sessions have a table of their own, because they have to stay when there is no more room.
    pub(crate) fn sessions(db: &Db) -> Self {
        Self::with_table(db, SESSIONS, None)
    }

    fn with_table(db: &Db, table: &'static str, max_bytes: Option<u64>) -> Self {
        let cleaning = Cleaning::new(std::time::Duration::from_secs(60), max_bytes.map_or(u64::MAX, |max| max / 8));
        // The log would show values that may be private, and replicas don't know the newest ones.
        DatabaseStore { db: db.unnoticed().quiet(), table, max_bytes, cleaning: Arc::new(cleaning) }
    }

    fn entries(&self) -> Query<()> {
        Query::table(self.table)
    }

    fn valid(&self, ids: &[String]) -> Query<()> {
        self.entries().where_in("key_hash", ids).filter("expires_at IS NULL OR expires_at > ?", [now()])
    }

    /// The database for statements that may fail. In PostgreSQL a transaction ends with the first
    /// one that does, and with it more than the cache.
    async fn safely<T, F>(&self, work: impl FnOnce(Db) -> F) -> Result<T>
    where
        F: Future<Output = Result<T>>,
    {
        if self.db.dialect() == Dialect::Postgres && self.db.in_transaction() {
            return Box::pin(self.db.transaction(work)).await;
        }
        work(self.db.clone()).await
    }

    /// Delete what has expired, and the oldest entries if there are too many. The store does this
    /// itself every now and then.
    pub async fn cleanup(&self) -> Result<u64> {
        let mut deleted = 0;
        loop {
            // A few at a time, so that nobody has to wait for long.
            let expired = self.entries().where_lte("expires_at", now());
            let ids: Vec<String> = expired.clone().limit(BATCH as i64).pluck(&self.db, "key_hash").await?;
            let is_last = ids.len() < BATCH;
            deleted += expired.where_in("key_hash", ids).delete_all(&self.db).await?;
            if is_last {
                return Ok(deleted + self.make_room().await?);
            }
        }
    }

    async fn make_room(&self) -> Result<u64> {
        let Some(max) = self.max_bytes else { return Ok(0) };
        let size = self.entries().sum::<i64>(&self.db, "byte_size").await?.max(0) as u64;
        if size <= max {
            return Ok(0);
        }
        // A bit more than necessary, so that it takes a while until there are too many again.
        let mut surplus = size - max / 8 * 7;
        let mut deleted = 0;
        while surplus > 0 {
            let oldest = self.entries().order("created_at").limit(BATCH as i64);
            let oldest: Vec<(String, DateTime<Utc>, i64)> = oldest.pluck(&self.db, "key_hash, created_at, byte_size").await?;
            let (mut ids, mut until) = (Vec::new(), None);
            for (id, created_at, size) in oldest {
                if surplus == 0 {
                    break;
                }
                ids.push(id);
                until = Some(created_at);
                surplus = surplus.saturating_sub(size.max(0) as u64);
            }
            let Some(until) = until else { break };
            // One that was written again in the meantime isn't old any more.
            deleted += self.entries().where_in("key_hash", ids).where_lte("created_at", until).delete_all(&self.db).await?;
        }
        Ok(deleted)
    }

    fn written(&self, bytes: usize) {
        if !self.cleaning.is_due(bytes as u64) {
            return;
        }
        let store = self.clone();
        tokio::spawn(async move {
            if let Err(error) = store.cleanup().await {
                log::warn!("[Cache] old rows of {} can't be deleted: {error}", store.table);
            }
        });
    }
}

impl CacheStore for DatabaseStore {
    async fn read(&self, keys: &[String]) -> Result<Vec<Option<String>>> {
        let ids: Vec<String> = keys.iter().map(sha256_hex).collect();
        let mut found: HashMap<String, String> = HashMap::new();
        for ids in ids.chunks(BATCH) {
            let rows: Vec<(String, String)> = self.safely(|db| async move { self.valid(ids).pluck(&db, "key_hash, value").await }).await?;
            found.extend(rows);
        }
        // Nobody forbids asking for the same key twice.
        Ok(if ids.len() == 1 { vec![found.remove(&ids[0])] } else { ids.iter().map(|id| found.get(id).cloned()).collect() })
    }

    async fn write(&self, entries: Vec<(String, String)>, expires_in: Option<Duration>) -> Result<()> {
        let now = now();
        let expires_at = expires_in.map(|time| now + time);
        // In the same order everywhere, so that nobody waits for each other.
        let entries: BTreeMap<String, String> = entries.into_iter().map(|(key, value)| (sha256_hex(key), value)).collect();
        let max = self.max_bytes.unwrap_or(u64::MAX);
        let (too_large, entries): (Vec<_>, Vec<_>) = entries.into_iter().partition(|(_, value)| value.len() as u64 > max);
        if !too_large.is_empty() {
            let ids: Vec<String> = too_large.into_iter().map(|(id, _)| id).collect();
            self.safely(|db| async move { self.valid(&ids).delete_all(&db).await }).await?;
        }

        let (mut statements, mut size, mut total) = (vec![Vec::new()], 0, 0);
        for (id, value) in entries {
            let bytes = value.len() + OVERHEAD;
            if size > 0 && size + bytes > STATEMENT_BYTES {
                statements.push(Vec::new());
                size = 0;
            }
            (size, total) = (size + bytes, total + bytes);
            let row = vec![id.into(), value.into(), (bytes as i64).into(), expires_at.to_value(), now.to_value()];
            statements.last_mut().expect("there is always one").push(row);
        }
        for rows in statements {
            let columns = ["key_hash", "value", "byte_size", "expires_at", "created_at"];
            self.safely(|db| async move { upsert_rows(&db, self.table, "key_hash", &columns, &rows).await }).await?;
        }
        self.written(total);
        Ok(())
    }

    async fn delete(&self, keys: &[String]) -> Result<u64> {
        let ids: Vec<String> = keys.iter().map(sha256_hex).collect();
        let mut deleted = 0;
        for ids in ids.chunks(BATCH) {
            deleted += self.safely(|db| async move { self.valid(ids).delete_all(&db).await }).await?;
        }
        Ok(deleted)
    }

    async fn increment(&self, key: &str, by: i64, expires_in: Option<Duration>) -> Result<Count> {
        let (id, now) = (sha256_hex(key), now());
        let expires_at = expires_in.map(|time| now + time).to_value();
        let params: Vec<Value> = vec![
            id.clone().into(),
            by.to_string().into(),
            (OVERHEAD as i64).into(),
            expires_at,
            now.to_value(),
            now.to_value(),
            by.into(),
            now.to_value(),
            now.to_value(),
        ];
        let table = self.table;
        let insert = format!("INSERT INTO {table} (key_hash, value, byte_size, expires_at, created_at) VALUES (?, ?, ?, ?, ?)");
        const NUMBER: &str = "'^(-|)[0-9]{1,18}$'";
        let row: (String, Option<DateTime<Utc>>) = match self.db.dialect() {
            Dialect::MySql => {
                // Every assignment sees the ones before it.
                let update = format!(
                    "{insert} ON DUPLICATE KEY UPDATE value = IF(expires_at <= ?, VALUES(value), \
                     IF(value REGEXP {NUMBER}, CAST(value AS SIGNED), 0) + ?), \
                     created_at = IF(expires_at <= ?, VALUES(created_at), created_at), \
                     expires_at = IF(expires_at <= ?, VALUES(expires_at), expires_at)"
                );
                // Nobody else can change the row before the end of the transaction.
                let (update, params, id) = (&update, &params, id.as_str());
                let work = move |tx: Db| async move {
                    tx.execute(update, params).await?;
                    Query::<()>::table(table).where_eq("key_hash", id).pick(&tx, "value, expires_at").await
                };
                self.db.try_again(|| self.db.join_transaction(work)).await?
            }
            dialect => {
                let is_number = if dialect == Dialect::Postgres { format!("{table}.value ~ {NUMBER}") } else { "1=1".to_string() };
                let update = format!(
                    "{insert} ON CONFLICT (key_hash) DO UPDATE SET \
                     value = CASE WHEN {table}.expires_at <= ? THEN excluded.value \
                     ELSE CAST(CASE WHEN {is_number} THEN CAST({table}.value AS BIGINT) ELSE 0 END + ? AS TEXT) END, \
                     created_at = CASE WHEN {table}.expires_at <= ? THEN excluded.created_at ELSE {table}.created_at END, \
                     expires_at = CASE WHEN {table}.expires_at <= ? THEN excluded.expires_at ELSE {table}.expires_at END \
                     RETURNING value, expires_at"
                );
                let work =
                    |db: Db| async move { db.fetch_optional(&update, &params).await?.map(crate::record::FromRow::from_row).transpose() };
                self.safely(work).await?
            }
        }
        .ok_or_else(|| crate::Error::msg("the database didn't return the new number"))?;
        self.written(OVERHEAD);
        Ok(Count { value: row.0.parse().unwrap_or(by), expires_in: row.1.map(|time| time - now) })
    }

    async fn clear(&self) -> Result<()> {
        self.safely(|db| async move { self.entries().delete_all(&db).await }).await.map(|_| ())
    }
}

struct CreateNoolaraCacheEntriesAndSessions;

impl Migration for CreateNoolaraCacheEntriesAndSessions {
    fn version(&self) -> &'static str {
        "00000000000006"
    }
    fn name(&self) -> &'static str {
        "CreateNoolaraCacheEntriesAndSessions"
    }
    fn change(&self, s: &mut Schema) {
        for table in [ENTRIES, SESSIONS] {
            s.create_table(table, |t| {
                t.primary_key("key_hash", ColumnType::String(Some(64)));
                t.text("value").not_null();
                t.bigint("byte_size").not_null();
                t.datetime("expires_at").index();
                t.datetime("created_at").not_null();
                t.index(&["created_at", "byte_size"], false);
            });
        }
    }
}

pub(crate) fn migrations() -> &'static [&'static dyn Migration] {
    &[&CreateNoolaraCacheEntriesAndSessions]
}
