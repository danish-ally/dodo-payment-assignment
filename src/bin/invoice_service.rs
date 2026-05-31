#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dodo_payment_assignment::serve().await
}
