// `.asciiwall` association handler (REL-003).
//
// Opening a package from Explorer runs `asciiwall-desktop --inspect-package "<file>"`. The package
// goes through every import safety phase in preview mode, its display-safe metadata is shown, and
// only on an explicit "Yes" is it imported into the managed library. It is never applied to a
// display, never activated, and no package hook or executable content is run: packages are
// declarative data and the importer refuses executable content.

#![allow(dead_code)]

use std::error::Error;
use std::fs::{self, File};
use std::path::Path;
use std::sync::Arc;

use ascii_library::{InstallOptions, Library};
use ascii_package::{
    CancelToken, ImportDisposition, ImportOptions, ImportOutcome, LibraryRoot, PackageMetadata,
    display_safe, preview_archive,
};

/// Import options: every safety phase, plus the compatibility summary against this desktop
/// host's real engine profile (INT-007), so the stored entry says whether it can run live.
fn options() -> ImportOptions {
    ImportOptions {
        host: Some(Arc::new(super::library_scenes::desktop_host_profile())),
        // PKG-007: decode in the restricted worker process when it is installed.
        worker: ascii_package::default_resource_worker(),
        ..ImportOptions::default()
    }
}

/// Previews `archive` against the library at `library` without committing anything.
pub(crate) fn inspect(archive: &Path, library: &Path) -> Result<PackageMetadata, Box<dyn Error>> {
    fs::create_dir_all(library)?;
    let root = LibraryRoot::open(library)?;
    let mut file = File::open(archive)?;
    Ok(preview_archive(
        &mut file,
        &root,
        &CancelToken::new(),
        &options(),
    )?)
}

/// Imports `archive` into the library through the shared library service
/// (`Library::import_archive`), so the CLI, the index and `asciiwall reset` see the same entry.
/// The result is an immutable library entry; nothing is applied or activated.
pub(crate) fn import(archive: &Path, library: &Path) -> Result<ImportOutcome, Box<dyn Error>> {
    fs::create_dir_all(library)?;
    let root = LibraryRoot::open(library)?;
    let mut index = Library::open(root)?;
    let mut file = File::open(archive)?;
    let imported = index.import_archive(
        &mut file,
        &CancelToken::new(),
        &options(),
        &InstallOptions::default(),
    )?;
    Ok(ImportOutcome {
        receipt: imported.receipt,
        disposition: imported.disposition,
    })
}

/// The inspection prompt.
pub(crate) fn describe(metadata: &PackageMetadata) -> String {
    let capabilities = if metadata.required_capabilities.is_empty() {
        "none".to_owned()
    } else {
        display_safe(&metadata.required_capabilities.join(", "))
    };
    format!(
        "{} {} ({})\n{}\nKind: {}  License: {}  Size: {} bytes\nRequired capabilities: {}\n\
         {}\n\n\
         The package passed the safety checks. Import it into your library?\n\
         Importing only stores it; it is not applied to any display, and packages never run \
         programs or hooks.",
        display_safe(&metadata.name),
        display_safe(&metadata.version),
        display_safe(&metadata.id),
        metadata.author_label(),
        display_safe(&metadata.source_kind),
        display_safe(&metadata.license),
        metadata.archive_size,
        capabilities,
        compatibility_line(&metadata.compatibility),
    )
}

/// One line on whether this AsciiWall can run the package live, from the compatibility query.
pub(crate) fn compatibility_line(summary: &ascii_package::CompatibilitySummary) -> String {
    if !summary.evaluated {
        return "Compatibility: not evaluated.".to_owned();
    }
    match summary.activation.as_str() {
        "live" => "Compatibility: this AsciiWall can run it live.".to_owned(),
        "previewonly" => "Compatibility: preview only on this desktop.".to_owned(),
        _ => format!(
            "Compatibility: this AsciiWall cannot run it live ({}).",
            display_safe(&summary.reasons.join("; "))
        ),
    }
}

/// Message after an import.
pub(crate) fn imported_message(outcome: &ImportOutcome) -> String {
    let name = display_safe(&outcome.receipt.metadata.name);
    match outcome.disposition {
        ImportDisposition::Installed => format!(
            "{name} was imported into your library. It has not been applied; choose it from \
             AsciiWall when you want to use it."
        ),
        ImportDisposition::Deduplicated => {
            format!("{name} is already in your library; nothing was changed.")
        }
    }
}

/// GUI flow for the association: inspect, ask, optionally import.
pub(crate) fn run_inspection(archive: &Path, library: &Path) -> Result<(), Box<dyn Error>> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_YESNO,
        MessageBoxW,
    };
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain(std::iter::once(0)).collect() };
    let title = wide("AsciiWall - Open package");
    let show = |text: &str, flags| unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wide(text).as_ptr(),
            title.as_ptr(),
            flags,
        )
    };
    let metadata = match inspect(archive, library) {
        Ok(metadata) => metadata,
        Err(error) => {
            show(
                &format!(
                    "This package was not imported because it failed a safety check:\n{}",
                    display_safe(&error.to_string())
                ),
                MB_OK | MB_ICONWARNING,
            );
            return Ok(());
        }
    };
    if show(
        &describe(&metadata),
        MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
    ) != IDYES
    {
        return Ok(());
    }
    match import(archive, library) {
        Ok(outcome) => {
            show(&imported_message(&outcome), MB_OK | MB_ICONINFORMATION);
        }
        Err(error) => {
            show(
                &format!("Import failed: {}", display_safe(&error.to_string())),
                MB_OK | MB_ICONWARNING,
            );
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod package_open_tests {
    use super::*;
    use sha2::{Digest, Sha256};

    pub(crate) fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// Minimal stored-only ZIP writer for a fixture package.
    pub(crate) fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in entries {
            let offset = out.len() as u32;
            let crc = crc32fast::hash(data);
            let header = |out: &mut Vec<u8>, signature: u32, central: bool| {
                out.extend_from_slice(&signature.to_le_bytes());
                if central {
                    out.extend_from_slice(&20_u16.to_le_bytes());
                }
                out.extend_from_slice(&20_u16.to_le_bytes());
                out.extend_from_slice(&0_u16.to_le_bytes()); // flags
                out.extend_from_slice(&0_u16.to_le_bytes()); // stored
                out.extend_from_slice(&0_u32.to_le_bytes()); // time/date
                out.extend_from_slice(&crc.to_le_bytes());
                out.extend_from_slice(&(data.len() as u32).to_le_bytes());
                out.extend_from_slice(&(data.len() as u32).to_le_bytes());
                out.extend_from_slice(&(name.len() as u16).to_le_bytes());
                out.extend_from_slice(&0_u16.to_le_bytes()); // extra
                if central {
                    out.extend_from_slice(&0_u16.to_le_bytes()); // comment
                    out.extend_from_slice(&0_u16.to_le_bytes()); // disk
                    out.extend_from_slice(&0_u16.to_le_bytes()); // internal attrs
                    out.extend_from_slice(&0_u32.to_le_bytes()); // external attrs
                    out.extend_from_slice(&offset.to_le_bytes());
                }
                out.extend_from_slice(name.as_bytes());
            };
            header(&mut out, 0x0403_4b50, false);
            out.extend_from_slice(data);
            header(&mut central, 0x0201_4b50, true);
        }
        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out
    }

    fn png() -> Vec<u8> {
        use image::ImageEncoder;
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(
                &[10, 20, 30, 40, 50, 60],
                2,
                1,
                image::ColorType::Rgb8.into(),
            )
            .unwrap();
        bytes
    }

    fn package() -> Vec<u8> {
        let image = png();
        let license = b"Original test fixture, CC0-1.0.\n";
        let manifest = serde_json::json!({
            "format": "asciiwall", "format_version": "1.0", "id": "example.package",
            "version": "1.2.3", "name": "Example", "summary": "Fixture",
            "authors": [{"name": "Fixture Author"}], "license": "CC0-1.0",
            "license_files": ["licenses/example.txt"],
            "engine": {"min_version": "1.0.0", "features_required": []},
            "source": {"kind": "image", "path": "assets/source.png"},
            "settings": {}, "capabilities": {"required": [], "optional": []}, "tags": [],
            "assets": [
                {"path": "assets/source.png", "media_type": "image/png",
                 "sha256": sha(&image), "size": image.len(), "license": "CC0-1.0"},
                {"path": "licenses/example.txt", "media_type": "text/plain",
                 "sha256": sha(license), "size": license.len(), "license": "CC0-1.0"},
            ],
        });
        zip(&[
            ("manifest.json", &serde_json::to_vec(&manifest).unwrap()),
            ("assets/source.png", &image),
            ("licenses/example.txt", license),
        ])
    }

    pub(crate) fn scratch(name: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "asciiwall-open-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn packages(library: &Path) -> usize {
        fs::read_dir(library.join("packages")).map_or(0, |entries| entries.count())
    }

    #[test]
    fn opening_a_package_inspects_without_importing_until_confirmed() {
        let dir = scratch("valid");
        let archive = dir.join("example.asciiwall");
        fs::write(&archive, package()).unwrap();
        let library = dir.join("data").join("library");
        let metadata = inspect(&archive, &library).unwrap();
        assert_eq!(metadata.name, "Example");
        assert_eq!(packages(&library), 0, "inspection imports nothing");
        let prompt = describe(&metadata);
        assert!(prompt.contains("Example 1.2.3 (example.package)"));
        assert!(prompt.contains("Claimed author (unverified): Fixture Author"));
        assert!(prompt.contains("not applied to any display"));
        let outcome = import(&archive, &library).unwrap();
        assert_eq!(outcome.disposition, ImportDisposition::Installed);
        assert_eq!(packages(&library), 1);
        // The shared index lists it, so the CLI and `asciiwall reset` see the same entry.
        let index = Library::open(LibraryRoot::open(&library).unwrap()).unwrap();
        let entry = index.get("example.package", "1.2.3").expect("indexed");
        assert_eq!(entry.archive_sha256, outcome.receipt.archive_sha256);
        assert!(!index.rebuilt_on_open());
        assert!(imported_message(&outcome).contains("has not been applied"));
        let again = import(&archive, &library).unwrap();
        assert_eq!(again.disposition, ImportDisposition::Deduplicated);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_package_with_executable_content_is_refused_before_import() {
        let dir = scratch("exe");
        let archive = dir.join("evil.asciiwall");
        let mut pe = b"MZ".to_vec();
        pe.resize(256, 0);
        fs::write(
            &archive,
            zip(&[("manifest.json", b"{}"), ("assets/run.exe", &pe)]),
        )
        .unwrap();
        let library = dir.join("library");
        assert!(inspect(&archive, &library).is_err());
        assert!(import(&archive, &library).is_err());
        assert_eq!(packages(&library), 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
