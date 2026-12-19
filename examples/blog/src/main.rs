#[tokio::main]
async fn main() -> noolara::Result<()> {
    blog::application()?.run().await
}
