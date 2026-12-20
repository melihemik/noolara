use noolara::prelude::*;

/// Register ActionCable channels.
pub fn register(app: Application) -> Application {
    app.channel::<chat_channel::ChatChannel>()
    // noolara:channels
}
pub mod chat_channel;
