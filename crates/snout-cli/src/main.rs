#[cfg(not(target_arch = "wasm32"))]
#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    snout_cli::args::run().await
}

#[cfg(target_arch = "wasm32")]
fn main() {}
