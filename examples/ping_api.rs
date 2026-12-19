//! The original noolara ping service, rebuilt on the framework:
//! `/api/ping`, `/api/mongo-ping`, `/ra` and the `/test-web/` tester page.
//!
//! ```sh
//! cargo run --example ping_api                       # http://127.0.0.1:8080/test-web/
//! cargo run --example ping_api --features mongodb    # with a real MongoDB ping
//! ```

use noolara::prelude::*;
use std::path::Path;

#[derive(Serialize)]
struct PingResponse {
    status: &'static str,
}

async fn ping(c: Context) -> noolara::Result<Response> {
    c.json(&PingResponse { status: "ok" })
}

async fn ra(c: Context) -> noolara::Result<Response> {
    c.json(&PingResponse { status: "ra is watching" })
}

#[cfg(feature = "mongodb")]
async fn mongo_ping(c: Context) -> noolara::Result<Response> {
    let db = noolara::mongo::connect(c.config()).await?;
    match noolara::mongo::ping(&db).await {
        Ok(_) => c.json(&PingResponse { status: "mongo_ok" }),
        Err(e) if c.config().security.expose_detailed_errors => Ok(Response::text(format!("mongo_error: {e}")).with_status(500)),
        Err(_) => Ok(Response::text("mongo_error").with_status(500)),
    }
}

#[cfg(not(feature = "mongodb"))]
async fn mongo_ping(_c: Context) -> noolara::Result<Response> {
    Ok(Response::text("mongo_error: build with --features mongodb").with_status(501))
}

pub fn application(root: &Path, env: Environment) -> noolara::Result<Application> {
    let config = Config::load_from(root, env)?;
    Ok(Application::with_config(config).routes(|r| {
        r.scope("/api", |r| {
            r.get("/ping", ping).name("ping");
            r.get("/mongo-ping", mongo_ping).name("mongo_ping");
        });
        r.get("/ra", ra).name("ra");
        r.health_check("/up");
    }))
}

#[tokio::main]
async fn main() -> noolara::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/ping_api");
    application(&root, Environment::current())?.run().await
}
