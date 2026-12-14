//! Release-engineering commands. Exit code 1 on any rejection.
//!
//! ```text
//! xtask verify-release <manifest.json> [--root <dir>] [--signature <sig> --public-key <key>]
//! xtask sign-file <file> --key <secret-key> [--out <sig>]      (signing hook; default <file>.sig)
//! xtask verify-file <file> --signature <sig> --public-key <key>
//! xtask public-key --key <secret-key>
//! ```
//!
//! Keys and signatures are raw bytes or hex text. `sign-file` is the hook the protected signing
//! environment runs over a release manifest or a Windows payload `inventory.json`; the production
//! key is chosen there, never committed.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;

use xtask::release::{ReleaseManifest, verify_artifacts_on_disk, verify_release};
use xtask::signing::{
    parse_key, parse_signature, public_key, sign_detached, to_hex, verify_detached,
    verify_release_signed,
};

const USAGE: &str = "usage: xtask verify-release <manifest.json> [--root <dir>] [--signature <sig> --public-key <key>]\n       xtask sign-file <file> --key <secret-key> [--out <sig>]\n       xtask verify-file <file> --signature <sig> --public-key <key>\n       xtask public-key --key <secret-key>";

fn flags<'a>(rest: &'a [String], allowed: &[&str]) -> Result<BTreeMap<&'a str, &'a str>, String> {
    let mut out = BTreeMap::new();
    let mut iter = rest.iter();
    while let Some(flag) = iter.next() {
        let value = iter.next().ok_or_else(|| format!("{flag} needs a value"))?;
        if !allowed.contains(&flag.as_str()) || out.insert(flag.as_str(), value.as_str()).is_some()
        {
            return Err(format!("unexpected argument {flag}\n{USAGE}"));
        }
    }
    Ok(out)
}

fn read(path: &str, what: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("cannot read {what}: {e}"))
}

fn run(args: &[String]) -> Result<String, String> {
    match args {
        [cmd, manifest, rest @ ..] if cmd == "verify-release" => {
            let flags = flags(rest, &["--root", "--signature", "--public-key"])?;
            let raw = read(manifest, "manifest")?;
            let parsed = ReleaseManifest::from_bytes(&raw).map_err(|e| e.to_string())?;
            let receipt = match (flags.get("--signature"), flags.get("--public-key")) {
                (Some(sig), Some(key)) => {
                    let key = parse_key(&read(key, "public key")?).map_err(|e| e.to_string())?;
                    verify_release_signed(&raw, &read(sig, "signature")?, &key)
                        .map_err(|e| e.to_string())?
                }
                (None, None) => verify_release(&parsed).map_err(|e| e.to_string())?,
                _ => return Err("--signature and --public-key go together".into()),
            };
            if let Some(root) = flags.get("--root") {
                verify_artifacts_on_disk(&parsed, &PathBuf::from(root))
                    .map_err(|e| e.to_string())?;
            }
            serde_json::to_string_pretty(&receipt).map_err(|e| e.to_string())
        }
        [cmd, file, rest @ ..] if cmd == "sign-file" => {
            let flags = flags(rest, &["--key", "--out"])?;
            let key = flags.get("--key").ok_or(USAGE)?;
            let secret = parse_key(&read(key, "secret key")?).map_err(|e| e.to_string())?;
            let signature = sign_detached(&read(file, "file")?, &secret);
            let out = flags
                .get("--out")
                .map_or_else(|| format!("{file}.sig"), |out| (*out).to_owned());
            std::fs::write(&out, format!("{}\n", to_hex(&signature)))
                .map_err(|e| format!("cannot write signature: {e}"))?;
            Ok(format!("signed {file} -> {out}"))
        }
        [cmd, file, rest @ ..] if cmd == "verify-file" => {
            let flags = flags(rest, &["--signature", "--public-key"])?;
            let (Some(sig), Some(key)) = (flags.get("--signature"), flags.get("--public-key"))
            else {
                return Err(USAGE.into());
            };
            let key = parse_key(&read(key, "public key")?).map_err(|e| e.to_string())?;
            let sig = parse_signature(&read(sig, "signature")?).map_err(|e| e.to_string())?;
            verify_detached(&read(file, "file")?, &sig, &key).map_err(|e| e.to_string())?;
            Ok(format!("verified {file}"))
        }
        [cmd, rest @ ..] if cmd == "public-key" => {
            let flags = flags(rest, &["--key"])?;
            let key = flags.get("--key").ok_or(USAGE)?;
            let secret = parse_key(&read(key, "secret key")?).map_err(|e| e.to_string())?;
            Ok(to_hex(&public_key(&secret)))
        }
        _ => Err(USAGE.into()),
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
