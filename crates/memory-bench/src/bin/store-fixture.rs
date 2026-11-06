//! `store-fixture`: writes a Rust-authored store tree and the manifest its
//! writer published. The Node checker
//! (`apps/server/scripts/check-store-fixture.mjs`) reads the tree back through
//! the real Node implementation and must see exactly the manifest.
//!
//! ```text
//! cargo run -p memory-bench --bin store-fixture -- --out DIR [--manifest FILE]
//! ```

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use memory_bench::store_fixture::write_tree_with_manifest;

fn argument(name: &str) -> Option<String> {
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        if argument == name {
            return arguments.next();
        }
    }
    None
}

#[tokio::main]
async fn main() -> ExitCode {
    let Some(out) = argument("--out") else {
        eprintln!("usage: store-fixture --out DIR [--manifest FILE]");
        return ExitCode::from(2);
    };
    let manifest = argument("--manifest").unwrap_or_else(|| format!("{out}.manifest.json"));
    let out = PathBuf::from(out);
    let manifest = PathBuf::from(manifest);
    match write_tree_with_manifest(&out, &manifest).await {
        Ok((records, files)) => {
            println!(
                "store-fixture  ok - {records} records, {files} files -> {} (manifest {})",
                out.display(),
                manifest.display()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("store-fixture  failed: {error}");
            ExitCode::FAILURE
        }
    }
}
