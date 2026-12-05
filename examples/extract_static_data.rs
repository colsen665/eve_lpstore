//! Extracts the static data that a build without filesystem or download access, such as the web
//! page, needs from the EVE Online static data archive.
//!
//! Usage: `cargo run --example extract_static_data -- <out-dir>`
//!
//! Downloads the archive (about 100 MB) and writes the four plain JSON files the static data
//! cache is made of into `<out-dir>`. The page fetches them by these names and passes their texts
//! to `StaticData::from_texts` in this order: `regions.json`, `corporations.json`, `types.json`,
//! `corporation_agent_stations.json`. Compression is left to the server that serves them.

use eve_lpstore::static_data::StaticData;
use std::path::PathBuf;
use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let (Some(dir), None) = (args.next(), args.next()) else {
        eprintln!("usage: extract_static_data <out-dir>");
        return ExitCode::FAILURE;
    };
    match StaticData::extract_to(&PathBuf::from(dir)).await {
        Ok(files) => {
            for file in files {
                let size = std::fs::metadata(&file).map_or(0, |meta| meta.len());
                println!("wrote {} ({size} bytes)", file.display());
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
