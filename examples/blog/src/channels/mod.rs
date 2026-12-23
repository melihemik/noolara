//! Live updates over WebSockets. `cargo run -- generate channel` adds more.

mod connection;
mod readers_channel;

pub use connection::Connection;
pub use readers_channel::ReadersChannel;

use noolara::prelude::*;

/// All channels that pages can subscribe to.
pub fn register(app: Application) -> Application {
    app.cable_connection::<Connection>().channel::<ReadersChannel>()
    // noolara:channels
}
