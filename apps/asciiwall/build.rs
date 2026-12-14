//! Embeds an `asInvoker` application manifest in `asciiwall-setup.exe` (REL-003).
//!
//! Without a manifest, Windows installer detection may treat an executable named "setup" as an
//! installer and request elevation. The per-user installer must never need administrator rights,
//! so it declares `requestedExecutionLevel level='asInvoker'` explicitly.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if windows && msvc {
        println!("cargo:rustc-link-arg-bin=asciiwall-setup=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bin=asciiwall-setup=/MANIFESTUAC:level='asInvoker'");
    }
}
