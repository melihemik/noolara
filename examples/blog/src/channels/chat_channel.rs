use noolara::prelude::*;

pub struct ChatChannel;

impl Channel for ChatChannel {
    async fn subscribed(sub: &mut Subscription) -> noolara::Result<()> {
        sub.stream_from("chat");
        Ok(())
    }

    async fn receive(sub: &Subscription, data: serde_json::Value) -> noolara::Result<()> {
        sub.app().cable().broadcast("chat", &data);
        Ok(())
    }
}
