use std::{env, fs};

use anyhow::{bail, Context, Result};
use thendock_app::{AppConfig, AppRuntime};

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() != 4 || args[0] != "--id" || args[2] != "--file" {
        bail!("usage: thendock-e2e-seed --id BLOB_ID --file SYNTHETIC_BYTES");
    }
    let bytes = fs::read(&args[3]).context("read synthetic blob input")?;
    let config = AppConfig::from_env().map_err(anyhow::Error::msg)?;
    let runtime = AppRuntime::open(config)?;
    runtime.blobs().put(&args[1], &bytes)?;
    println!("{{\"stored\":true,\"bytes\":{}}}", bytes.len());
    Ok(())
}
