//! Serve the demo sites (`demo-sites/`: static HTML, dynamic JavaScript, a single-page app,
//! canvas and WebGL, a heavy grid, and the published Blazor WebAssembly app if given) for
//! baselines and manual poking. Made-up data only.
//!
//! ```text
//! cargo run --release --example demo_server -- 127.0.0.1:8098 [--root demo-sites] [--wasm target/demo-wasm/wwwroot] [--order-desk v1.1]
//! ```
//!
//! `--order-desk` picks which version of the baseline app `/order-desk/` serves (default
//! `v1.0`); start one server per version to run a suite against both.
//!
//! Blazor Server runs as its own .NET process: see docs/demo-sites.md.
use anyhow::{Context, bail};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut addr = "127.0.0.1:8098".to_string();
    let mut cfg =
        pneumatic::demo::DemoConfig::new(concat!(env!("CARGO_MANIFEST_DIR"), "/demo-sites"));
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--root" => cfg.root = args.next().context("--root needs a folder")?.into(),
            "--wasm" => cfg.wasm = Some(args.next().context("--wasm needs a folder")?.into()),
            "--order-desk" => {
                let v = args.next().context("--order-desk needs v1.0 or v1.1")?;
                if !pneumatic::demo::ORDER_DESK_VERSIONS.contains(&v.as_str()) {
                    bail!(
                        "--order-desk {v}: use one of {:?}",
                        pneumatic::demo::ORDER_DESK_VERSIONS
                    );
                }
                cfg.order_desk = v;
            }
            "-h" | "--help" => {
                println!("demo_server [ADDR] [--root DIR] [--wasm DIR] [--order-desk v1.0|v1.1]");
                return Ok(());
            }
            s if s.starts_with('-') => bail!("unknown option {s}"),
            s => addr = s.to_string(),
        }
    }
    if !cfg.root.join("index.html").is_file() {
        bail!("no index.html in {}", cfg.root.display());
    }
    let (bound, task) = pneumatic::demo::serve(&addr, cfg.clone()).await?;
    println!(
        "demo sites at http://{bound}/ (order desk {}; Blazor WebAssembly: {}); Ctrl+C to stop",
        cfg.order_desk,
        match &cfg.wasm {
            Some(d) => d.display().to_string(),
            None => "not served, no --wasm".into(),
        }
    );
    tokio::select! {
        _ = task => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(())
}
