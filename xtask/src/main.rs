//! `xtask verify-release <manifest.json> [--root <dir>]`: verify a release manifest and
//! print the receipt as JSON. Exit code 1 on any rejection.

use std::path::PathBuf;
use std::process::ExitCode;

use xtask::release::{ReleaseManifest, verify_artifacts_on_disk, verify_release};

fn run(args: &[String]) -> Result<String, String> {
    match args {
        [cmd, manifest, rest @ ..] if cmd == "verify-release" => {
            let raw = std::fs::read(manifest).map_err(|e| format!("cannot read manifest: {e}"))?;
            let parsed = ReleaseManifest::from_bytes(&raw).map_err(|e| e.to_string())?;
            let receipt = verify_release(&parsed).map_err(|e| e.to_string())?;
            if let [flag, root] = rest {
                if flag != "--root" {
                    return Err(format!("unknown argument {flag}"));
                }
                verify_artifacts_on_disk(&parsed, &PathBuf::from(root))
                    .map_err(|e| e.to_string())?;
            } else if !rest.is_empty() {
                return Err("usage: verify-release <manifest.json> [--root <dir>]".into());
            }
            serde_json::to_string_pretty(&receipt).map_err(|e| e.to_string())
        }
        _ => Err("usage: xtask verify-release <manifest.json> [--root <dir>]".into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(out) => {
            println!("{out}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}
