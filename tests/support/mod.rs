//! Shared by the integration tests.
#![allow(dead_code)]

use noolara::record::Db;
use noolara::record::db::{Dialect, PoolOptions};

fn server() -> Option<String> {
    std::env::var("TEST_DATABASE_URL").ok().filter(|url| !url.is_empty())
}

pub fn is_server() -> bool {
    server().is_some()
}

/// A fresh, empty database for one test: in-memory SQLite, or a database named after the test on
/// the server in `TEST_DATABASE_URL` (`postgres://user@host/` or `mysql://user:pass@host/`).
pub async fn database(test: &str) -> Db {
    let Some(server) = server() else {
        return Db::memory().await.expect("in-memory database");
    };
    let server = server.trim_end_matches('/');
    let name = format!("noolara_test_{test}");
    let admin = match Dialect::from_url(server).expect("supported TEST_DATABASE_URL") {
        Dialect::Postgres => Db::connect(&format!("{server}/postgres")).await,
        _ => Db::connect(server).await,
    }
    .expect("database server is reachable");
    let quoted = admin.dialect().quote(&name);
    let force = if admin.dialect() == Dialect::Postgres { " WITH (FORCE)" } else { "" };
    admin.execute(&format!("DROP DATABASE IF EXISTS {quoted}{force}"), &[]).await.expect("drop the old test database");
    admin.execute(&format!("CREATE DATABASE {quoted}"), &[]).await.expect("create the test database");
    admin.close().await;
    let options = PoolOptions { max_connections: 4, ..Default::default() };
    Db::connect_with(&format!("{server}/{name}"), options).await.expect("connect to the test database")
}
