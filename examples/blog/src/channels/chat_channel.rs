use noolara::prelude::*;

#[derive(Default)]
pub struct ChatChannel;

impl Channel for ChatChannel {
    async fn subscribed(&mut self, sub: &Subscription) -> noolara::Result<()> {
        sub.stream_from("chat");
        Ok(())
    }

    async fn perform(&mut self, sub: &Subscription, _action: &str, data: Params) -> noolara::Result<()> {
        sub.app().cable().broadcast("chat", &data.to_value()).await
    }
}
