use anyhow::{Context, Result};
use meso_nowcast::export::export_site_scenario;
use std::path::PathBuf;

const USAGE: &str = "Usage: export_scenario SITE REGIME_TAG \
    [FRAME_COUNT=36] [SCENARIOS_DIR=scenarios] [DESCRIPTION]";

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--help" || arg == "-h") || args.len() < 2 {
        println!("{USAGE}");
        return Ok(());
    }

    let frame_count = args
        .get(2)
        .map(|value| value.parse::<usize>())
        .transpose()
        .context("FRAME_COUNT must be an integer")?
        .unwrap_or(36);
    let scenarios_dir = args
        .get(3)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("scenarios"));
    let description = args.get(4).map(String::as_str).unwrap_or("");

    let destination = export_site_scenario(
        &args[0],
        &args[1],
        frame_count,
        &scenarios_dir,
        description,
        |progress| eprintln!("{progress}"),
    )
    .await?;
    println!("Exported scans to {}", destination.display());
    Ok(())
}
