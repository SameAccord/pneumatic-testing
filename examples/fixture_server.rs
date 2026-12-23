//! Serve the local fixture app (a Blazor-like login + record search page) for the benchmarks,
//! the WebDriver example or manual poking: `cargo run --release --example fixture_server -- 127.0.0.1:8099`
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:8099".into());
    let (bound, task) = pneumatic::fixture::serve(&addr).await?;
    println!("fixture at http://{bound}/  (hardened headers at /secure); Ctrl+C to stop");
    tokio::select! {
        _ = task => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(())
}
