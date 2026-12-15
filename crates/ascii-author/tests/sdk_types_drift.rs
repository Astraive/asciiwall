//! SDK-008: the checked-in `@asciiwall/sdk` package equals what the surface registry generates.
//!
//! Regenerate with `cargo run -p xtask -- sdk-types` (or `asciiwall scene sdk-types --out sdk/asciiwall-sdk`)
//! after changing `sdk_surface.rs`, then review the diff.

use std::path::PathBuf;

use ascii_author::sdk_types::{PACKAGE_DIR, SdkFile, files};

fn package_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(PACKAGE_DIR)
}

/// The first differing line of two texts, for a readable failure.
fn first_difference(expected: &str, actual: &str) -> String {
    for (index, (want, have)) in expected.lines().zip(actual.lines()).enumerate() {
        if want != have {
            return format!(
                "line {}:\n  generated: {want}\n  on disk:   {have}",
                index + 1
            );
        }
    }
    format!(
        "length differs: generated {} lines, on disk {} lines",
        expected.lines().count(),
        actual.lines().count()
    )
}

/// Every difference between the generated files and `dir`.
fn drift(generated: &[SdkFile], dir: &std::path::Path) -> Vec<String> {
    let mut problems = Vec::new();
    for file in generated {
        let path = dir.join(file.name);
        match std::fs::read(&path) {
            Err(error) => problems.push(format!("{}: {error}", file.name)),
            Ok(bytes) => match String::from_utf8(bytes) {
                Err(_) => problems.push(format!("{}: not UTF-8", file.name)),
                Ok(text) if text != file.contents => problems.push(format!(
                    "{} differs from the registry; {}",
                    file.name,
                    first_difference(&file.contents, &text)
                )),
                Ok(_) => {}
            },
        }
    }
    // No stray files: the package is exactly the generated set.
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !generated.iter().any(|file| file.name == name) {
                problems.push(format!("{name}: not a generated file"));
            }
        }
    }
    problems
}

#[test]
fn checked_in_sdk_package_matches_the_registry() {
    let generated = files().expect("the registry renders");
    let dir = package_dir();
    if std::env::var_os("ASCIIWALL_REGENERATE_SDK").is_some() {
        std::fs::create_dir_all(&dir).unwrap();
        for file in &generated {
            std::fs::write(dir.join(file.name), &file.contents).unwrap();
        }
    }
    let problems = drift(&generated, &dir);
    assert!(
        problems.is_empty(),
        "sdk/asciiwall-sdk is out of date with crates/ascii-author/src/sdk_surface.rs:\n{}\n\
         regenerate with `cargo run -p xtask -- sdk-types` and review the diff",
        problems.join("\n")
    );
}

/// The negative cases: a hand edit, a renamed intrinsic and a tsconfig that re-enables DOM
/// types are each reported.
#[test]
fn drift_is_detected() {
    let generated = files().unwrap();
    let scratch = std::env::temp_dir().join(format!("asciiwall-sdk-drift-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let write_all = |files: &[SdkFile]| {
        for file in files {
            std::fs::write(scratch.join(file.name), &file.contents).unwrap();
        }
    };
    write_all(&generated);
    assert!(drift(&generated, &scratch).is_empty());

    // A `.d.ts` edited by hand.
    let mut edited = generated.clone();
    edited[0].contents = edited[0].contents.replace(
        "export declare namespace math {",
        "export declare namespace math {\n  function lerp(a: number, b: number, t: number): number;",
    );
    write_all(&edited);
    let problems = drift(&generated, &scratch);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].starts_with("index.d.ts differs"),
        "{problems:?}"
    );
    assert!(problems[0].contains("function lerp"), "{problems:?}");

    // An intrinsic renamed in Rust only: the registry renders a name the file does not have.
    write_all(&generated);
    let mut renamed = generated.clone();
    renamed[0].contents = renamed[0]
        .contents
        .replace("function smoothstep(", "function smoothStep(");
    assert_ne!(renamed[0].contents, generated[0].contents);
    assert_eq!(drift(&renamed, &scratch).len(), 1);

    // A tsconfig that re-enables the DOM library.
    let mut dom = generated.clone();
    dom[2].contents = dom[2].contents.replace("\"lib\": []", "\"lib\": [\"dom\"]");
    write_all(&dom);
    let problems = drift(&generated, &scratch);
    assert!(
        problems
            .iter()
            .any(|p| p.starts_with("tsconfig.base.json differs")),
        "{problems:?}"
    );

    // A stray file.
    write_all(&generated);
    std::fs::write(scratch.join("index.js"), "export {};\n").unwrap();
    let problems = drift(&generated, &scratch);
    assert_eq!(problems, ["index.js: not a generated file"]);
    let _ = std::fs::remove_dir_all(&scratch);
}
