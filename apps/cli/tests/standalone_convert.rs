use std::ffi::OsStr;
use std::fs;
use std::num::NonZeroU32;
use std::path::Path;
use std::process::{Command, Output};

use ascii_convert::{
    ColorFitStrategy, ConversionSettings, GlyphConfig, GlyphRepertoire, GridSizing, LinearRgb,
    NormalizedRasterResources, Palette, PaletteDefinition, PaletteDistanceSpace,
    convert_structural,
};
use ascii_core::{Budget, CancellationToken, FrameMetadata, GlyphTableId};
use ascii_media::{DecodeLimits, DecodeResources, decode_image};
use ascii_render::{AnsiColorMode, ExportTarget, export};
use asciiwall_cli::convert::{monochrome_density, source_color_density};
use asciiwall_cli::font::load_glyph_table_with_repertoire;

#[allow(dead_code)]
#[path = "../../../crates/ascii-convert/tests/support/synthetic_font.rs"]
mod synthetic_font;

// A generated 1×1 RGBA PNG fixture; no third-party image asset is used.
const RIGHTS_CLEARED_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xff, 0xff, 0xff,
    0x7f, 0x00, 0x09, 0xfb, 0x03, 0xfd, 0x2a, 0x86, 0xe3, 0x8a, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

fn solid_rgba_png(width: u32, height: u32) -> Vec<u8> {
    let pixel_count = usize::try_from(width * height).unwrap();
    let mut pixels = Vec::with_capacity(pixel_count * 4);
    for _ in 0..pixel_count {
        pixels.extend_from_slice(&[64, 128, 192, 255]);
    }

    let mut encoded = Vec::new();
    let mut encoder = png::Encoder::new(&mut encoded, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&pixels).unwrap();
    drop(writer);
    encoded
}

fn run<I, S>(args: I) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Command::new(env!("CARGO_BIN_EXE_asciiwall"))
        .args(args)
        .output()
        .expect("CLI process starts")
}

fn status(output: &Output) -> i32 {
    output.status.code().expect("CLI exited with a status")
}

#[cfg(windows)]
fn offline_test_tempdir() -> tempfile::TempDir {
    let cwd = std::env::current_dir().expect("Windows offline tests require a current directory");
    assert_direct_local_ntfs_path(&cwd);
    let temp = tempfile::Builder::new()
        .prefix(".asciiwall-offline-test-")
        .tempdir_in(&cwd)
        .expect("Windows offline tests require a writable worktree-local fixture root");
    assert_direct_local_ntfs_path(temp.path());
    temp
}

#[cfg(windows)]
fn assert_direct_local_ntfs_path(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;

    for ancestor in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let metadata = fs::symlink_metadata(ancestor).expect("fixture ancestor is inspectable");
        assert_eq!(
            metadata.file_attributes() & 0x0000_0400,
            0,
            "offline fixture ancestors must not be reparse points: {ancestor:?}"
        );
    }

    let volume_root = path
        .ancestors()
        .last()
        .expect("absolute Windows fixture path has a volume root");
    let volume_root_wide: Vec<u16> = volume_root
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    assert_eq!(
        unsafe { GetDriveTypeW(volume_root_wide.as_ptr()) },
        3,
        "Windows offline fixtures require a fixed local volume"
    );
    let mut filesystem = [0_u16; 64];
    assert_ne!(
        unsafe {
            GetVolumeInformationW(
                volume_root_wide.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                filesystem.as_mut_ptr(),
                filesystem.len() as u32,
            )
        },
        0,
        "Windows offline fixture volume information is available"
    );
    let end = filesystem
        .iter()
        .position(|unit| *unit == 0)
        .expect("filesystem name is terminated");
    assert_eq!(end, 4, "filesystem name must be exactly NTFS");
    let ascii_lower = |unit: u16| {
        if (b'A' as u16..=b'Z' as u16).contains(&unit) {
            unit + (b'a' - b'A') as u16
        } else {
            unit
        }
    };
    assert!(
        filesystem[..end]
            .iter()
            .copied()
            .zip("NTFS".encode_utf16())
            .all(|(actual, expected)| ascii_lower(actual) == ascii_lower(expected)),
        "Windows offline fixtures require a local NTFS volume"
    );
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetDriveTypeW(root_path_name: *const u16) -> u32;
    fn GetVolumeInformationW(
        root_path_name: *const u16,
        volume_name: *mut u16,
        volume_name_size: u32,
        volume_serial: *mut u32,
        maximum_component_length: *mut u32,
        file_system_flags: *mut u32,
        file_system_name: *mut u16,
        file_system_name_size: u32,
    ) -> i32;
}

fn shared_engine_export(source_path: &Path, font_path: &Path, target: ExportTarget) -> Vec<u8> {
    let budget = Budget::new(8_000_000, 64_000_000, 16_000_000);
    let raster_resources = NormalizedRasterResources::new(budget.max_raster_bytes());
    let cancellation = CancellationToken::new();
    let geometry = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let repertoire = GlyphRepertoire::new(" AB").unwrap();
    let glyphs =
        load_glyph_table_with_repertoire(font_path, &repertoire, &geometry, &budget, &cancellation)
            .unwrap();
    let decode_limits = DecodeLimits::new(
        budget,
        DecodeResources::new(1, budget.max_frame_bytes()),
        16_384,
        16_384,
        budget.max_raster_bytes(),
        budget.max_frame_bytes(),
    );
    let mut source = fs::File::open(source_path).unwrap();
    let decoded = decode_image(&mut source, &decode_limits, &cancellation).unwrap();
    let converted = monochrome_density(
        decoded.view(),
        &glyphs,
        NonZeroU32::new(12).unwrap(),
        &budget,
        &raster_resources,
        &cancellation,
    )
    .unwrap();
    export(converted.frame(), &glyphs, target, &budget, &cancellation)
        .unwrap()
        .bytes()
        .to_vec()
}
fn shared_source_engine_export(
    source_path: &Path,
    font_path: &Path,
    target: ExportTarget,
) -> Vec<u8> {
    let budget = Budget::new(8_000_000, 64_000_000, 16_000_000);
    let raster_resources = NormalizedRasterResources::new(budget.max_raster_bytes());
    let cancellation = CancellationToken::new();
    let geometry = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let repertoire = GlyphRepertoire::new(" AB").unwrap();
    let glyphs =
        load_glyph_table_with_repertoire(font_path, &repertoire, &geometry, &budget, &cancellation)
            .unwrap();
    let decode_limits = DecodeLimits::new(
        budget,
        DecodeResources::new(1, budget.max_frame_bytes()),
        16_384,
        16_384,
        budget.max_raster_bytes(),
        budget.max_frame_bytes(),
    );
    let mut source = fs::File::open(source_path).unwrap();
    let decoded = decode_image(&mut source, &decode_limits, &cancellation).unwrap();
    let converted = source_color_density(
        decoded.view(),
        &glyphs,
        NonZeroU32::new(12).unwrap(),
        &budget,
        &raster_resources,
        &cancellation,
    )
    .unwrap();
    export(converted.frame(), &glyphs, target, &budget, &cancellation)
        .unwrap()
        .bytes()
        .to_vec()
}

fn shared_structural_engine_export(
    source_path: &Path,
    font_path: &Path,
    target: ExportTarget,
) -> Vec<u8> {
    let budget = Budget::new(8_000_000, 64_000_000, 16_000_000);
    let cancellation = CancellationToken::new();
    let geometry = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let repertoire = GlyphRepertoire::new(" AB").unwrap();
    let glyphs =
        load_glyph_table_with_repertoire(font_path, &repertoire, &geometry, &budget, &cancellation)
            .unwrap();
    let decode_limits = DecodeLimits::new(
        budget,
        DecodeResources::new(1, budget.max_frame_bytes()),
        16_384,
        16_384,
        budget.max_raster_bytes(),
        budget.max_frame_bytes(),
    );
    let mut source = fs::File::open(source_path).unwrap();
    let decoded = decode_image(&mut source, &decode_limits, &cancellation).unwrap();
    let metadata = FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 0, 0, 0, 0);
    let settings = ConversionSettings::new(
        GridSizing::columns(12),
        metadata,
        &cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .unwrap();
    let frame = convert_structural(decoded.view(), &glyphs, &settings, None, &budget).unwrap();
    export(&frame, &glyphs, target, &budget, &cancellation)
        .unwrap()
        .bytes()
        .to_vec()
}

fn shared_default_structural_engine_export(
    source_path: &Path,
    font_path: &Path,
    target: ExportTarget,
    source_color: bool,
    columns: u32,
) -> Vec<u8> {
    let budget = Budget::new(32_000_000, 128_000_000, 512_000_000);
    let cancellation = CancellationToken::new();
    let geometry = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let repertoire = GlyphRepertoire::new(" .:-=+*#%@").unwrap();
    let glyphs =
        load_glyph_table_with_repertoire(font_path, &repertoire, &geometry, &budget, &cancellation)
            .unwrap();
    let decode_limits = DecodeLimits::new(
        budget,
        DecodeResources::new(1, budget.max_frame_bytes()),
        16_384,
        16_384,
        budget.max_raster_bytes(),
        budget.max_frame_bytes(),
    );
    let mut source = fs::File::open(source_path).unwrap();
    let decoded = decode_image(&mut source, &decode_limits, &cancellation).unwrap();
    let metadata = FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 0, 0, 0, 0);
    let frame = if source_color {
        let palette = Palette::new(
            PaletteDefinition::Original,
            PaletteDistanceSpace::LinearRgb,
            &budget,
            &cancellation,
        )
        .unwrap();
        let settings = ConversionSettings::new(
            GridSizing::columns(columns),
            metadata,
            &cancellation,
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        )
        .unwrap()
        .with_color_fit(&palette, ColorFitStrategy::TwoColorLeastSquares);
        convert_structural(decoded.view(), &glyphs, &settings, None, &budget).unwrap()
    } else {
        let settings = ConversionSettings::new(
            GridSizing::columns(columns),
            metadata,
            &cancellation,
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        )
        .unwrap();
        convert_structural(decoded.view(), &glyphs, &settings, None, &budget).unwrap()
    };
    export(&frame, &glyphs, target, &budget, &cancellation)
        .unwrap()
        .bytes()
        .to_vec()
}

#[test]
fn help_describes_headless_convert_and_missing_integrations() {
    let output = run(["--help"]);
    assert_eq!(status(&output), 0);
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("convert"));
    assert!(help.contains("not yet available"));
    assert!(help.contains("--config"));
    assert!(help.contains("shared settings registry"));
    assert!(help.contains("explicit flag wins over a saved value"));
    assert!(help.contains("`--offline` wins over a saved network preference"));
    let output = run(["convert", "--help"]);
    assert_eq!(status(&output), 0);
    let help = String::from_utf8(output.stdout).unwrap();
    for flag in [
        "--output",
        "--font",
        "--columns",
        "--matcher",
        "--charset",
        "--color",
        "--format",
        "--overwrite",
    ] {
        assert!(help.contains(flag), "missing {flag}");
    }
}

#[test]
fn malformed_requests_return_usage_before_any_conversion() {
    for args in [
        vec!["convert", "input.png"],
        vec![
            "convert",
            "input.png",
            "--output",
            "image.txt",
            "--columns",
            "0",
        ],
        vec![
            "convert",
            "input.png",
            "--output",
            "image.txt",
            "--matcher",
            "unknown",
        ],
        vec!["convert", "input.png", "--output", "image.unknown"],
        vec![
            "convert",
            "input.png",
            "--output",
            "image.txt",
            "--format",
            "png",
        ],
        vec!["--json", "convert", "input.png", "--output", "-"],
        vec![
            "convert",
            "input.png",
            "--output",
            "-",
            "--format",
            "png",
            "--json",
        ],
        vec![
            "convert",
            "input.png",
            "--output",
            "-",
            "--color",
            "source",
            "--foreground",
            "FFFFFF",
        ],
        vec![
            "convert",
            "input.png",
            "--output",
            "-",
            "--color",
            "source",
            "--background",
            "000000",
        ],
    ] {
        let output = run(&args);
        assert_eq!(status(&output), 2, "args: {args:?}");
        if args.contains(&"--json") {
            let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(body["schema_version"], 1);
            assert_eq!(body["status"], "error");
            assert_eq!(body["error"]["category"], "usage");
            assert!(output.stderr.is_empty());
        } else {
            assert!(output.stdout.is_empty());
            assert!(!output.stderr.is_empty());
        }
    }
}
#[test]
fn charset_validation_uses_the_shared_single_cell_repertoire() {
    for charset in ["A", "░", "⣿"] {
        let output = run([
            "convert",
            "input.png",
            "--output",
            "-",
            "--charset",
            charset,
        ]);
        assert_eq!(status(&output), 4, "charset: {charset}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("no built-in font"),
            "charset: {charset}"
        );
    }
}

#[test]
fn existing_spaced_paths_and_format_conflicts_never_modify_output() {
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("existing artwork.txt");
    fs::write(&destination, b"previous output").unwrap();
    let input = dir.path().join("input image.png");

    let output = run([
        OsStr::new("convert"),
        input.as_os_str(),
        OsStr::new("--output"),
        destination.as_os_str(),
        OsStr::new("--charset"),
        OsStr::new("aa"),
    ]);
    assert_eq!(status(&output), 2);
    assert_eq!(fs::read(&destination).unwrap(), b"previous output");
    let output = run([
        OsStr::new("convert"),
        input.as_os_str(),
        OsStr::new("--output"),
        destination.as_os_str(),
        OsStr::new("--format"),
        OsStr::new("png"),
    ]);
    assert_eq!(status(&output), 2);
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("output already exists"), "{message}");
    assert!(!message.contains("output format conflicts"), "{message}");
    assert_eq!(fs::read(&destination).unwrap(), b"previous output");

    let output = run([
        OsStr::new("convert"),
        input.as_os_str(),
        OsStr::new("--output"),
        destination.as_os_str(),
        OsStr::new("--overwrite"),
        OsStr::new("--charset"),
        OsStr::new("aa"),
    ]);
    assert_eq!(status(&output), 3);
    assert_eq!(fs::read(&destination).unwrap(), b"previous output");

    let output = run([
        OsStr::new("convert"),
        input.as_os_str(),
        OsStr::new("--output"),
        destination.as_os_str(),
        OsStr::new("--overwrite"),
        OsStr::new("--format"),
        OsStr::new("png"),
    ]);
    assert_eq!(status(&output), 2);
    assert_eq!(fs::read(&destination).unwrap(), b"previous output");

    // An explicit but missing font blocks conversion and cannot partially overwrite the target.
    let output = run([
        OsStr::new("convert"),
        input.as_os_str(),
        OsStr::new("--output"),
        destination.as_os_str(),
        OsStr::new("--font"),
        OsStr::new("font with spaces.ttf"),
        OsStr::new("--overwrite"),
    ]);
    assert_eq!(status(&output), 8);
    assert_eq!(fs::read(&destination).unwrap(), b"previous output");
}

#[test]
fn source_color_ansi_conversion_matches_the_shared_original_palette_engine() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source image.png");
    let font = directory.path().join("font with spaces.ttf");
    fs::write(&source, RIGHTS_CLEARED_PNG).unwrap();
    fs::write(&font, synthetic_font::synthetic_font(false)).unwrap();

    let output = run([
        OsStr::new("convert"),
        source.as_os_str(),
        OsStr::new("--font"),
        font.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--color"),
        OsStr::new("source"),
        OsStr::new("--format"),
        OsStr::new("ansi"),
        OsStr::new("--output"),
        OsStr::new("-"),
    ]);

    assert_eq!(
        status(&output),
        0,
        "source-color conversion failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.stdout,
        shared_source_engine_export(&source, &font, ExportTarget::Ansi(AnsiColorMode::TrueColor))
    );
}

#[test]
fn structural_matcher_matches_the_shared_structural_engine() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("image.png");
    let font = directory.path().join("font with spaces.ttf");
    fs::write(&source, RIGHTS_CLEARED_PNG).unwrap();
    fs::write(&font, synthetic_font::synthetic_font(false)).unwrap();

    let output = run([
        OsStr::new("convert"),
        source.as_os_str(),
        OsStr::new("--font"),
        font.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--matcher"),
        OsStr::new("structural"),
        OsStr::new("--color"),
        OsStr::new("mono"),
        OsStr::new("--format"),
        OsStr::new("ansi"),
        OsStr::new("--output"),
        OsStr::new("-"),
    ]);

    assert_eq!(
        status(&output),
        0,
        "structural conversion failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        output.stdout,
        shared_structural_engine_export(
            &source,
            &font,
            ExportTarget::Ansi(AnsiColorMode::TrueColor)
        )
    );
}

#[test]
fn source_color_density_accepts_default_sized_rgba_decode_frame() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("1920x1080 source.png");
    let font = directory.path().join("font with spaces.ttf");
    fs::write(&source, solid_rgba_png(1_920, 1_080)).unwrap();
    fs::write(&font, synthetic_font::synthetic_font(false)).unwrap();

    let output = run([
        OsStr::new("convert"),
        source.as_os_str(),
        OsStr::new("--font"),
        font.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--color"),
        OsStr::new("source"),
        OsStr::new("--format"),
        OsStr::new("ansi"),
        OsStr::new("--output"),
        OsStr::new("-"),
    ]);

    assert_eq!(
        status(&output),
        0,
        "1080p source-color conversion failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.starts_with(b"\x1b["));
}

#[test]
fn structural_default_grid_converts_1080p_default_repertoire_to_staged_files() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("1920x1080 source.png");
    let font = directory.path().join("default repertoire font.ttf");
    let source_bytes = solid_rgba_png(1_920, 1_080);
    fs::write(&source, &source_bytes).unwrap();
    fs::write(&font, synthetic_font::default_repertoire_font()).unwrap();

    let mut artworks = Vec::new();
    for color in ["mono", "source"] {
        let destination = directory.path().join(format!("structural-{color}.ansi"));
        let output = run([
            OsStr::new("convert"),
            source.as_os_str(),
            OsStr::new("--font"),
            font.as_os_str(),
            OsStr::new("--matcher"),
            OsStr::new("structural"),
            OsStr::new("--color"),
            OsStr::new(color),
            OsStr::new("--format"),
            OsStr::new("ansi"),
            OsStr::new("--output"),
            destination.as_os_str(),
        ]);

        assert_eq!(
            status(&output),
            0,
            "1080p default-grid structural {color} conversion failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let artwork = fs::read(destination).unwrap();
        assert!(artwork.starts_with(b"\x1b["));
        artworks.push(artwork);
        assert_eq!(fs::read(&source).unwrap(), source_bytes);
    }
    assert_ne!(artworks[0], artworks[1]);
}

#[test]
fn structural_source_color_matches_shared_original_palette_engine() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("colored input.png");
    let font = directory.path().join("default repertoire font.ttf");
    fs::write(&source, solid_rgba_png(64, 48)).unwrap();
    fs::write(&font, synthetic_font::default_repertoire_font()).unwrap();

    let mut outputs = Vec::new();
    for (color, source_color) in [("mono", false), ("source", true)] {
        let output = run([
            OsStr::new("convert"),
            source.as_os_str(),
            OsStr::new("--font"),
            font.as_os_str(),
            OsStr::new("--columns"),
            OsStr::new("12"),
            OsStr::new("--matcher"),
            OsStr::new("structural"),
            OsStr::new("--color"),
            OsStr::new(color),
            OsStr::new("--format"),
            OsStr::new("ansi"),
            OsStr::new("--output"),
            OsStr::new("-"),
        ]);
        assert_eq!(
            status(&output),
            0,
            "structural {color} conversion failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let expected = shared_default_structural_engine_export(
            &source,
            &font,
            ExportTarget::Ansi(AnsiColorMode::TrueColor),
            source_color,
            12,
        );
        assert_eq!(output.stdout, expected);
        outputs.push(output.stdout);
    }
    assert_ne!(outputs[0], outputs[1]);
}

#[test]
fn unreadable_configuration_is_reported_before_any_conversion() {
    let output = run([
        "--quiet",
        "convert",
        "image.png",
        "--output",
        "-",
        "--config",
        "settings-that-do-not-exist.toml",
    ]);
    assert_eq!(status(&output), 2);
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("configuration file was not found")
    );
}

#[cfg(windows)]
#[test]
fn offline_help_and_argument_terminator_follow_clap_semantics() {
    for args in [
        vec![
            "--offline",
            "--help",
            "--config",
            r"\\offline.invalid\share\settings.toml",
        ],
        vec![
            "--offline",
            "convert",
            "--charset",
            r"\\offline.invalid\share\not-a-path",
            "--help",
        ],
    ] {
        let output = run(&args);
        assert_eq!(status(&output), 0, "args: {args:?}");
        assert!(String::from_utf8(output.stdout).unwrap().contains("Usage:"));
        assert!(output.stderr.is_empty());
    }

    // After the terminator, --offline is the image operand, not the global flag.
    // A UNC-looking charset is not a filesystem path.
    let output = run([
        "convert",
        "--charset",
        r"\\offline.invalid\share\not-a-path",
        "--output",
        "-",
        "--",
        "--offline",
    ]);
    assert_eq!(status(&output), 3);
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("charset")
    );
}

#[cfg(windows)]
#[test]
fn offline_unc_paths_are_rejected_before_destination_metadata() {
    let dir = offline_test_tempdir();
    let existing_output = dir.path().join("existing output.txt");
    fs::write(&existing_output, b"preserve this output").unwrap();
    let assert_rejected = |output: Output| {
        assert_eq!(status(&output), 2);
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("offline path checks reject known remote, reparse, or unsafe paths")
        );
        assert!(stderr.contains("storage providers may still perform network I/O"));
    };

    // Request validation would inspect this existing local destination and report its conflict;
    // the offline diagnostic proves that the veto returns before that metadata probe.
    assert_rejected(run([
        OsStr::new("--offline"),
        OsStr::new("convert"),
        OsStr::new(r"\\offline.invalid\share\source.png"),
        OsStr::new("--font"),
        OsStr::new("local font.ttf"),
        OsStr::new("--output"),
        existing_output.as_os_str(),
    ]));
    assert_rejected(run([
        OsStr::new("--offline"),
        OsStr::new("convert"),
        OsStr::new("missing source.png"),
        OsStr::new("--font"),
        OsStr::new(r"\\?\UNC\offline.invalid\share\font.ttf"),
        OsStr::new("--output"),
        existing_output.as_os_str(),
    ]));
    assert_rejected(run([
        OsStr::new("--offline"),
        OsStr::new("--config"),
        OsStr::new(r"\\offline.invalid\share\settings.toml"),
        OsStr::new("convert"),
        OsStr::new("missing source.png"),
        OsStr::new("--font"),
        OsStr::new("local font.ttf"),
        OsStr::new("--output"),
        existing_output.as_os_str(),
    ]));

    // A missing local image would fail request validation before destination metadata if offline
    // preflight were absent, keeping this output-path regression away from share access.
    assert_rejected(run([
        OsStr::new("--offline"),
        OsStr::new("convert"),
        OsStr::new("missing source.png"),
        OsStr::new("--output"),
        OsStr::new("//offline.invalid/share/output.txt"),
    ]));
    // The parsed output path is rejected before any destination access.
    assert_rejected(run([
        OsStr::new("--offline"),
        OsStr::new("convert"),
        OsStr::new("missing source.png"),
        OsStr::new("--output=//offline.invalid/share/output.txt"),
    ]));
    assert_eq!(fs::read(existing_output).unwrap(), b"preserve this output");
}

#[cfg(windows)]
#[test]
fn offline_reparse_source_is_rejected_before_target_or_output_metadata() {
    use std::os::windows::fs::MetadataExt;

    let dir = offline_test_tempdir();
    let target = dir.path().join("local target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("source.png"), b"local junction target").unwrap();

    let junction = dir.path().join("source junction");
    let junction_result = Command::new("cmd.exe")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&target)
        .output()
        .expect("Windows command processor creates a directory junction");
    assert!(
        junction_result.status.success(),
        "failed to create test junction: {}",
        String::from_utf8_lossy(&junction_result.stderr)
    );
    assert_ne!(
        fs::symlink_metadata(&junction).unwrap().file_attributes() & 0x0000_0400,
        0
    );

    let existing_output = dir.path().join("existing output.txt");
    fs::write(&existing_output, b"preserve this output").unwrap();
    let junction_source = junction.join("source.png");
    let output = run([
        OsStr::new("--offline"),
        OsStr::new("convert"),
        junction_source.as_os_str(),
        OsStr::new("--font"),
        OsStr::new("local font.ttf"),
        OsStr::new("--output"),
        existing_output.as_os_str(),
    ]);
    assert_eq!(status(&output), 2);
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("offline path checks reject known remote, reparse, or unsafe paths"));
    assert!(stderr.contains("storage providers may still perform network I/O"));
    assert_eq!(fs::read(existing_output).unwrap(), b"preserve this output");
}

#[cfg(windows)]
#[test]
fn offline_directory_font_uses_regular_file_validation_error() {
    let dir = offline_test_tempdir();
    let source = dir.path().join("local source.png");
    let font_directory = dir.path().join("font directory");
    fs::write(&source, RIGHTS_CLEARED_PNG).unwrap();
    fs::create_dir(&font_directory).unwrap();

    let output = run([
        OsStr::new("--offline"),
        OsStr::new("convert"),
        source.as_os_str(),
        OsStr::new("--font"),
        font_directory.as_os_str(),
        OsStr::new("--output"),
        OsStr::new("-"),
    ]);

    assert_eq!(status(&output), 3);
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("font input must be a regular file")
    );
}

#[cfg(windows)]
#[test]
fn offline_local_ntfs_conversion_succeeds_with_local_source_font_and_destination() {
    let dir = offline_test_tempdir();
    let source = dir.path().join("local source.png");
    let font = dir.path().join("local font.ttf");
    let destination = dir.path().join("local output.txt");
    fs::write(&source, RIGHTS_CLEARED_PNG).unwrap();
    fs::write(&font, synthetic_font::synthetic_font(false)).unwrap();

    let output = run([
        OsStr::new("--offline"),
        OsStr::new("convert"),
        source.as_os_str(),
        OsStr::new("--font"),
        font.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--format"),
        OsStr::new("txt"),
        OsStr::new("--output"),
        destination.as_os_str(),
    ]);

    assert_eq!(
        status(&output),
        0,
        "local NTFS offline conversion failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    assert_eq!(
        fs::read(destination).unwrap(),
        shared_engine_export(&source, &font, ExportTarget::Text)
    );
}
#[cfg(unix)]
#[test]
fn posix_symlink_input_and_overwrite_semantics_are_preserved_without_offline_mode() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source image.png");
    let source_link = directory.path().join("source image link.png");
    let font = directory.path().join("font.ttf");
    let destination = directory.path().join("output.txt");
    fs::write(&source, RIGHTS_CLEARED_PNG).unwrap();
    symlink(&source, &source_link).unwrap();
    fs::write(&font, synthetic_font::synthetic_font(false)).unwrap();
    fs::write(&destination, b"previous output").unwrap();

    let output = run([
        OsStr::new("convert"),
        source_link.as_os_str(),
        OsStr::new("--font"),
        font.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--format"),
        OsStr::new("txt"),
        OsStr::new("--output"),
        destination.as_os_str(),
        OsStr::new("--overwrite"),
    ]);
    assert_eq!(status(&output), 0);
    assert_eq!(
        fs::read(destination).unwrap(),
        shared_engine_export(&source, &font, ExportTarget::Text)
    );
}
#[cfg(unix)]
#[test]
fn offline_mode_fails_closed_before_posix_path_validation() {
    let directory = tempfile::tempdir().unwrap();
    let destination = directory.path().join("existing output.txt");
    fs::write(&destination, b"preserve this output").unwrap();

    let output = run([
        OsStr::new("--offline"),
        OsStr::new("convert"),
        OsStr::new("//offline.invalid/share/source.png"),
        OsStr::new("--font"),
        OsStr::new("//offline.invalid/share/font.ttf"),
        OsStr::new("--output"),
        destination.as_os_str(),
    ]);

    assert_eq!(status(&output), 2);
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("offline mode cannot guarantee that filesystem path resolution stays local")
    );
    assert_eq!(fs::read(destination).unwrap(), b"preserve this output");
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn shared_decoder_density_and_text_ansi_export_are_wired_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("rights-cleared source image.png");
    let invalid_path = dir.path().join("malformed source image.png");
    let font_path = dir.path().join("rights-cleared font.ttf");
    fs::write(&source_path, RIGHTS_CLEARED_PNG).unwrap();
    fs::write(&invalid_path, b"not a PNG or JPEG").unwrap();
    fs::write(&font_path, synthetic_font::synthetic_font(false)).unwrap();

    let text_output = run([
        OsStr::new("--verbose"),
        OsStr::new("--no-color"),
        OsStr::new("convert"),
        source_path.as_os_str(),
        OsStr::new("--font"),
        font_path.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--format"),
        OsStr::new("txt"),
        OsStr::new("--output"),
        OsStr::new("-"),
    ]);
    assert_eq!(status(&text_output), 0);
    assert!(!text_output.stdout.is_empty());
    let text = String::from_utf8(text_output.stdout.clone()).unwrap();
    assert_eq!(
        text_output.stdout.as_slice(),
        shared_engine_export(&source_path, &font_path, ExportTarget::Text)
    );
    assert!(text.ends_with('\n'));
    assert!(text.lines().all(|line| line.chars().count() == 12));
    assert!(!text.contains('\x1b'));
    assert!(
        text.chars()
            .all(|glyph| glyph == '\n' || " AB".contains(glyph))
    );
    let progress = String::from_utf8(text_output.stderr).unwrap();
    assert!(progress.contains("decoding source image"));
    assert!(!progress.contains(source_path.to_string_lossy().as_ref()));
    assert!(!progress.contains('\x1b'));

    let text_path = dir.path().join("converted output with spaces.txt");
    fs::write(&text_path, b"previous text output").unwrap();
    let text_file_output = run([
        OsStr::new("convert"),
        source_path.as_os_str(),
        OsStr::new("--quiet"),
        OsStr::new("--font"),
        font_path.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--format"),
        OsStr::new("txt"),
        OsStr::new("--output"),
        text_path.as_os_str(),
        OsStr::new("--overwrite"),
    ]);
    assert_eq!(status(&text_file_output), 0);
    assert!(text_file_output.stdout.is_empty());
    assert!(text_file_output.stderr.is_empty());
    assert_eq!(fs::read(&text_path).unwrap(), text.as_bytes());

    let ansi_output = run([
        OsStr::new("--quiet"),
        OsStr::new("convert"),
        source_path.as_os_str(),
        OsStr::new("--font"),
        font_path.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--format"),
        OsStr::new("ansi"),
        OsStr::new("--output"),
        OsStr::new("-"),
    ]);
    assert_eq!(status(&ansi_output), 0);
    let ansi = String::from_utf8(ansi_output.stdout.clone()).unwrap();
    assert_eq!(
        ansi_output.stdout.as_slice(),
        shared_engine_export(
            &source_path,
            &font_path,
            ExportTarget::Ansi(AnsiColorMode::TrueColor)
        )
    );
    assert!(ansi.starts_with("\x1b[0m\x1b[38;2;255;255;255;48;2;0;0;0m"));
    assert!(ansi.ends_with("\x1b[0m\n"));
    assert!(!ansi.contains("\x1b]"));
    assert!(!ansi.contains("\x1bP"));
    assert!(ansi_output.stderr.is_empty());

    let ansi_path = dir.path().join("converted output with spaces.ans");
    let ansi_file_output = run([
        OsStr::new("--quiet"),
        OsStr::new("convert"),
        source_path.as_os_str(),
        OsStr::new("--font"),
        font_path.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--format"),
        OsStr::new("ansi"),
        OsStr::new("--output"),
        ansi_path.as_os_str(),
    ]);
    assert_eq!(status(&ansi_file_output), 0);
    assert!(ansi_file_output.stderr.is_empty());
    assert_eq!(fs::read(&ansi_path).unwrap(), ansi_output.stdout);

    let json_path = dir.path().join("machine-readable output.txt");
    let json_output = run([
        OsStr::new("--quiet"),
        OsStr::new("--json"),
        OsStr::new("convert"),
        source_path.as_os_str(),
        OsStr::new("--font"),
        font_path.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--format"),
        OsStr::new("txt"),
        OsStr::new("--output"),
        json_path.as_os_str(),
    ]);
    assert_eq!(status(&json_output), 0);
    assert!(json_output.stderr.is_empty());
    let json: serde_json::Value = serde_json::from_slice(&json_output.stdout).unwrap();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["command"], "convert");
    assert_eq!(json["status"], "ok");
    assert_eq!(json["columns"], 12);
    assert_eq!(
        json["loss_notice"],
        "Plain text preserves the printable character grid but loses the source font, colors, and motion; character-cell aspect depends on the viewer's font and layout."
    );
    assert!(json.get("terminal_appearance_notice").is_none());
    assert_eq!(fs::read(&json_path).unwrap(), text.as_bytes());
    let receipt = &json["receipt"];
    assert_eq!(receipt["outcome"], "committed");
    assert_eq!(receipt["target"], "txt");
    assert_eq!(receipt["output_bytes"], text.len());
    assert_eq!(receipt["validation"]["passed"], true);
    assert_eq!(receipt["validation"]["reader"], "utf-8 grid reader");
    assert_eq!(receipt["replaced_existing"], false);
    assert_eq!(receipt["grid"]["columns"], 12);
    assert_eq!(receipt["source_digest_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(receipt["output_digest_sha256"].as_str().unwrap().len(), 64);
    assert!(
        receipt["limitations"]
            .as_array()
            .is_some_and(|l| !l.is_empty())
    );
    assert!(!receipt["backend"].as_str().unwrap().is_empty());

    let ansi_json_path = dir.path().join("machine-readable output.ans");
    let ansi_json_output = run([
        OsStr::new("--json"),
        OsStr::new("--quiet"),
        OsStr::new("convert"),
        source_path.as_os_str(),
        OsStr::new("--font"),
        font_path.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--format"),
        OsStr::new("ansi"),
        OsStr::new("--output"),
        ansi_json_path.as_os_str(),
    ]);
    assert_eq!(status(&ansi_json_output), 0);
    assert!(ansi_json_output.stderr.is_empty());
    let ansi_json: serde_json::Value = serde_json::from_slice(&ansi_json_output.stdout).unwrap();
    assert_eq!(ansi_json["status"], "ok");
    assert_eq!(ansi_json["format"], "ansi");
    assert_eq!(
        ansi_json["loss_notice"],
        "ANSI true-color output flattens background alpha against black and foreground alpha against the flattened background; it uses direct sRGB color parameters but loses the source font and live effects, and character-cell aspect depends on the terminal font and layout."
    );
    assert_eq!(
        ansi_json["terminal_appearance_notice"],
        "Terminal color management and display settings may change the appearance of direct sRGB parameters."
    );
    assert_eq!(fs::read(&ansi_json_path).unwrap(), ansi_output.stdout);
    for (format, destination) in [("txt", &text_path), ("ansi", &ansi_path)] {
        fs::write(destination, b"preserve this output").unwrap();
        let failed = run([
            OsStr::new("--quiet"),
            OsStr::new("convert"),
            invalid_path.as_os_str(),
            OsStr::new("--font"),
            font_path.as_os_str(),
            OsStr::new("--columns"),
            OsStr::new("12"),
            OsStr::new("--charset"),
            OsStr::new(" AB"),
            OsStr::new("--format"),
            OsStr::new(format),
            OsStr::new("--output"),
            destination.as_os_str(),
            OsStr::new("--overwrite"),
        ]);
        assert_eq!(status(&failed), 6);
        assert!(failed.stdout.is_empty());
        let message = String::from_utf8(failed.stderr).unwrap();
        assert!(!message.contains(invalid_path.to_string_lossy().as_ref()));
        assert!(!message.contains(font_path.to_string_lossy().as_ref()));
        assert!(!message.contains('\x1b'));
        assert_eq!(fs::read(destination).unwrap(), b"preserve this output");
    }
}

#[test]
fn ansi_terminal_appearance_notices_reach_json_and_verbose_output() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("notice source.png");
    let font = dir.path().join("notice font.ttf");
    fs::write(&source, RIGHTS_CLEARED_PNG).unwrap();
    fs::write(&font, synthetic_font::synthetic_font(false)).unwrap();

    let palettes = [
        (
            "ansi16",
            "The terminal's ANSI 16-color palette and color management determine the appearance of quantized colors.",
        ),
        (
            "ansi256",
            "The terminal's ANSI 256-color palette and color management determine the appearance of quantized colors.",
        ),
        (
            "truecolor",
            "Terminal color management and display settings may change the appearance of direct sRGB parameters.",
        ),
    ];
    for (palette, notice) in palettes {
        let destination = dir.path().join(format!("{palette}.ans"));
        let json_output = run([
            OsStr::new("--json"),
            OsStr::new("--quiet"),
            OsStr::new("convert"),
            source.as_os_str(),
            OsStr::new("--font"),
            font.as_os_str(),
            OsStr::new("--columns"),
            OsStr::new("12"),
            OsStr::new("--charset"),
            OsStr::new(" AB"),
            OsStr::new("--format"),
            OsStr::new("ansi"),
            OsStr::new("--ansi-palette"),
            OsStr::new(palette),
            OsStr::new("--output"),
            destination.as_os_str(),
        ]);
        assert_eq!(status(&json_output), 0);
        let json: serde_json::Value = serde_json::from_slice(&json_output.stdout).unwrap();
        assert_eq!(json["terminal_appearance_notice"], notice);
        let loss_notice = json["loss_notice"].as_str().unwrap();

        let verbose_output = run([
            OsStr::new("--verbose"),
            OsStr::new("convert"),
            source.as_os_str(),
            OsStr::new("--font"),
            font.as_os_str(),
            OsStr::new("--columns"),
            OsStr::new("12"),
            OsStr::new("--charset"),
            OsStr::new(" AB"),
            OsStr::new("--format"),
            OsStr::new("ansi"),
            OsStr::new("--ansi-palette"),
            OsStr::new(palette),
            OsStr::new("--output"),
            OsStr::new("-"),
        ]);
        assert_eq!(status(&verbose_output), 0);
        let stderr = String::from_utf8_lossy(&verbose_output.stderr);
        assert!(stderr.contains(loss_notice));
        assert!(stderr.contains(notice));
    }

    let text_output = run([
        OsStr::new("--verbose"),
        OsStr::new("convert"),
        source.as_os_str(),
        OsStr::new("--font"),
        font.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--format"),
        OsStr::new("txt"),
        OsStr::new("--output"),
        OsStr::new("-"),
    ]);
    assert_eq!(status(&text_output), 0);
    let stderr = String::from_utf8_lossy(&text_output.stderr);
    assert!(!stderr.contains("Terminal color management"));
    assert!(!stderr.contains("terminal's ANSI"));
}

#[test]
#[ignore = "requires a working offscreen wgpu adapter; run explicitly on a GPU-enabled host"]
fn cli_png_offscreen_output_decodes_to_visible_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("rights-cleared source image.png");
    let font_path = dir.path().join("rights-cleared font.ttf");
    let png_path = dir.path().join("offscreen output.png");
    fs::write(&png_path, b"replace this output after complete render").unwrap();
    fs::write(&source_path, RIGHTS_CLEARED_PNG).unwrap();
    fs::write(&font_path, synthetic_font::synthetic_font(false)).unwrap();

    let png_output = run([
        OsStr::new("--json"),
        OsStr::new("--verbose"),
        OsStr::new("convert"),
        source_path.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--font"),
        font_path.as_os_str(),
        OsStr::new("--format"),
        OsStr::new("png"),
        OsStr::new("--output"),
        png_path.as_os_str(),
        OsStr::new("--overwrite"),
    ]);
    assert_eq!(
        status(&png_output),
        0,
        "offscreen PNG test requires a working adapter: {}",
        String::from_utf8_lossy(&png_output.stderr)
    );
    let status_json: serde_json::Value = serde_json::from_slice(&png_output.stdout).unwrap();
    assert!(status_json.get("terminal_appearance_notice").is_none());
    let stderr = String::from_utf8_lossy(&png_output.stderr);
    assert!(!stderr.contains("Terminal color management"));
    assert!(!stderr.contains("terminal's ANSI"));
    let decoder = png::Decoder::new(std::io::BufReader::new(fs::File::open(&png_path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    assert_eq!((reader.info().width, reader.info().height), (96, 96));
    assert_eq!(reader.info().color_type, png::ColorType::Rgba);
    let mut pixels = vec![
        0;
        reader
            .output_buffer_size()
            .expect("validated 96x96 RGBA PNG fits in a decoded output buffer")
    ];
    let frame = reader.next_frame(&mut pixels).unwrap();
    assert_eq!((frame.width, frame.height), (96, 96));
    assert_eq!(frame.buffer_size(), pixels.len());
    assert!(
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| pixel[3] == 255),
        "offscreen PNG should contain fully opaque pixels"
    );
    assert!(
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[..3] == [255, 255, 255]),
        "offscreen PNG should contain visible glyph pixels"
    );
    assert!(
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[..3] == [0, 0, 0]),
        "offscreen PNG should contain opaque cell backgrounds"
    );

    let limited_path = dir.path().join("preserved after PNG render preflight.png");
    fs::write(&limited_path, b"preserve staged-render failure").unwrap();
    let limited_output = run([
        OsStr::new("--quiet"),
        OsStr::new("convert"),
        source_path.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("300"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--font"),
        font_path.as_os_str(),
        OsStr::new("--format"),
        OsStr::new("png"),
        OsStr::new("--output"),
        limited_path.as_os_str(),
        OsStr::new("--overwrite"),
    ]);
    assert_eq!(
        status(&limited_output),
        11,
        "PNG render preflight should fail after destination staging: {}",
        String::from_utf8_lossy(&limited_output.stderr)
    );
    assert_eq!(
        fs::read(&limited_path).unwrap(),
        b"preserve staged-render failure"
    );
}

#[test]
fn png_cli_decode_failure_preserves_existing_output() {
    let dir = tempfile::tempdir().unwrap();
    let invalid_path = dir.path().join("invalid.png");
    let font_path = dir.path().join("font.ttf");
    let output_path = dir.path().join("existing.png");
    fs::write(&invalid_path, b"not a PNG or JPEG").unwrap();
    fs::write(&font_path, synthetic_font::synthetic_font(false)).unwrap();
    fs::write(&output_path, b"preserve this output").unwrap();

    let output = run([
        OsStr::new("--quiet"),
        OsStr::new("convert"),
        invalid_path.as_os_str(),
        OsStr::new("--font"),
        font_path.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--format"),
        OsStr::new("png"),
        OsStr::new("--output"),
        output_path.as_os_str(),
        OsStr::new("--overwrite"),
    ]);
    assert_eq!(status(&output), 6);
    assert_eq!(fs::read(&output_path).unwrap(), b"preserve this output");
}

#[test]
fn png_cli_work_limit_failure_preserves_existing_output() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("source.png");
    let font_path = dir.path().join("font.ttf");
    let output_path = dir.path().join("existing.png");
    fs::write(&source_path, RIGHTS_CLEARED_PNG).unwrap();
    fs::write(&font_path, synthetic_font::synthetic_font(false)).unwrap();
    fs::write(&output_path, b"preserve this output").unwrap();

    let output = run([
        OsStr::new("--quiet"),
        OsStr::new("convert"),
        source_path.as_os_str(),
        OsStr::new("--font"),
        font_path.as_os_str(),
        OsStr::new("--columns"),
        OsStr::new("16384"),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--format"),
        OsStr::new("png"),
        OsStr::new("--output"),
        output_path.as_os_str(),
        OsStr::new("--overwrite"),
    ]);
    assert_eq!(status(&output), 11);
    assert_eq!(fs::read(&output_path).unwrap(), b"preserve this output");
}

#[test]
fn explicit_density_colors_are_srgb_encoded_for_ansi() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("source.png");
    let font_path = dir.path().join("font.ttf");
    fs::write(&source_path, RIGHTS_CLEARED_PNG).unwrap();
    fs::write(&font_path, synthetic_font::synthetic_font(false)).unwrap();

    let output = run([
        OsStr::new("--quiet"),
        OsStr::new("convert"),
        source_path.as_os_str(),
        OsStr::new("--font"),
        font_path.as_os_str(),
        OsStr::new("--charset"),
        OsStr::new(" AB"),
        OsStr::new("--columns"),
        OsStr::new("12"),
        OsStr::new("--format"),
        OsStr::new("ansi"),
        OsStr::new("--foreground"),
        OsStr::new("#808080"),
        OsStr::new("--background"),
        OsStr::new("#404040"),
        OsStr::new("--output"),
        OsStr::new("-"),
    ]);
    assert_eq!(
        status(&output),
        0,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let ansi = String::from_utf8(output.stdout).unwrap();
    assert!(ansi.starts_with("\x1b[0m\x1b[38;2;128;128;128;48;2;64;64;64m"));

    let invalid = run([
        OsStr::new("convert"),
        source_path.as_os_str(),
        OsStr::new("--format"),
        OsStr::new("txt"),
        OsStr::new("--foreground"),
        OsStr::new("red"),
        OsStr::new("--output"),
        OsStr::new("-"),
    ]);
    assert_eq!(status(&invalid), 3);
    assert!(invalid.stdout.is_empty());
}
#[test]
fn ansi_palette_option_selects_shared_export_palette() {
    let dir = tempfile::tempdir().unwrap();
    let source_path = dir.path().join("palette source.png");
    let font_path = dir.path().join("palette font.ttf");
    fs::write(&source_path, RIGHTS_CLEARED_PNG).unwrap();
    fs::write(&font_path, synthetic_font::synthetic_font(false)).unwrap();

    for (palette_name, palette) in [
        ("ansi16", AnsiColorMode::Ansi16),
        ("ansi256", AnsiColorMode::Ansi256),
        ("truecolor", AnsiColorMode::TrueColor),
    ] {
        let output = run([
            OsStr::new("convert"),
            source_path.as_os_str(),
            OsStr::new("--font"),
            font_path.as_os_str(),
            OsStr::new("--columns"),
            OsStr::new("12"),
            OsStr::new("--charset"),
            OsStr::new(" AB"),
            OsStr::new("--format"),
            OsStr::new("ansi"),
            OsStr::new("--ansi-palette"),
            OsStr::new(palette_name),
            OsStr::new("--output"),
            OsStr::new("-"),
            OsStr::new("--quiet"),
        ]);
        assert_eq!(status(&output), 0, "palette: {palette_name}");
        assert_eq!(
            output.stdout,
            shared_engine_export(&source_path, &font_path, ExportTarget::Ansi(palette)),
            "palette: {palette_name}"
        );
    }

    let incompatible = run([
        OsStr::new("convert"),
        OsStr::new("unused.png"),
        OsStr::new("--output"),
        OsStr::new("-"),
        OsStr::new("--format"),
        OsStr::new("txt"),
        OsStr::new("--ansi-palette"),
        OsStr::new("ansi256"),
    ]);
    assert_eq!(status(&incompatible), 2);
    assert!(incompatible.stdout.is_empty());
    assert!(
        String::from_utf8(incompatible.stderr)
            .unwrap()
            .contains("--ansi-palette is only valid with ANSI output")
    );
}

#[test]
fn explicit_font_failures_block_conversion_without_disclosure_or_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("private input.png");
    let font_path = dir.path().join("private font.ttf");
    let destination = dir.path().join("existing artwork.txt");
    fs::write(&font_path, b"not a font").unwrap();
    fs::write(&destination, b"previous output").unwrap();

    let output = run([
        OsStr::new("--json"),
        OsStr::new("convert"),
        input.as_os_str(),
        OsStr::new("--font"),
        font_path.as_os_str(),
        OsStr::new("--output"),
        destination.as_os_str(),
        OsStr::new("--overwrite"),
    ]);
    assert_eq!(status(&output), 3);
    let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["command"], "convert");
    assert_eq!(body["error"]["category"], "validation");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("font is invalid"));
    assert!(!message.contains(input.to_string_lossy().as_ref()));
    assert!(!message.contains(font_path.to_string_lossy().as_ref()));
    assert_eq!(fs::read(&destination).unwrap(), b"previous output");

    let missing_font = dir.path().join("missing private font.ttf");
    let output = run([
        OsStr::new("--json"),
        OsStr::new("convert"),
        input.as_os_str(),
        OsStr::new("--font"),
        missing_font.as_os_str(),
        OsStr::new("--output"),
        destination.as_os_str(),
        OsStr::new("--overwrite"),
    ]);
    assert_eq!(status(&output), 8);
    let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["error"]["category"], "io");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("cannot read selected font input"));
    assert!(!message.contains(input.to_string_lossy().as_ref()));
    assert!(!message.contains(missing_font.to_string_lossy().as_ref()));
    assert_eq!(fs::read(&destination).unwrap(), b"previous output");
}

#[test]
fn missing_selected_font_glyph_returns_stable_validation_diagnostic() {
    let dir = tempfile::tempdir().unwrap();
    let font_path = dir.path().join("private font.ttf");
    let output_path = dir.path().join("artwork.txt");
    fs::write(&font_path, synthetic_font::synthetic_font(false)).unwrap();

    let output = run([
        OsStr::new("--json"),
        OsStr::new("convert"),
        OsStr::new("unopened input.png"),
        OsStr::new("--font"),
        font_path.as_os_str(),
        OsStr::new("--charset"),
        OsStr::new("C"),
        OsStr::new("--format"),
        OsStr::new("txt"),
        OsStr::new("--output"),
        output_path.as_os_str(),
    ]);

    assert_eq!(status(&output), 3);
    assert!(output.stderr.is_empty());
    let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["schema_version"], 1);
    assert_eq!(body["command"], "convert");
    assert_eq!(body["status"], "error");
    assert_eq!(body["error"]["code"], "cli.validation");
    assert_eq!(body["error"]["category"], "validation");
    assert_eq!(
        body["error"]["message"],
        "selected font lacks a requested glyph"
    );
    assert_eq!(body["error"]["retryable"], false);
    assert!(!output_path.exists());
}

#[test]
fn unsafe_glyphs_and_terminal_sequences_cannot_escape_diagnostics() {
    let output = run([
        "convert",
        "image.png",
        "--output",
        "-",
        "--charset",
        "a\u{1b}]52;c;c2VjcmV0\u{7}b",
    ]);
    assert_eq!(status(&output), 3);
    assert!(!output.stderr.contains(&0x1b));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("c2VjcmV0"));

    let output = run([
        "--json",
        "convert",
        "image.png",
        "--output",
        "-",
        "--bad-\u{1b}]0;owned\u{7}",
    ]);
    assert_eq!(status(&output), 2);
    assert!(!output.stdout.contains(&0x1b));
    let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        !body["error"]["message"]
            .as_str()
            .unwrap()
            .contains('\u{1b}')
    );
}

#[test]
fn parser_diagnostics_do_not_echo_values_and_identify_the_parsed_command() {
    let private_path = "C:/Users/alice/private-input.png";
    let private_matcher = "super-secret-matcher-value";
    let output = run([
        "--json",
        "convert",
        private_path,
        "--output",
        "-",
        "--matcher",
        private_matcher,
    ]);
    assert_eq!(status(&output), 2);
    let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["command"], "convert");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(!message.contains(private_path));
    assert!(!message.contains(private_matcher));

    let output = run(["--json", "--config", "convert"]);
    assert_eq!(status(&output), 2);
    let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["command"], "asciiwall");
    assert!(
        !body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("convert")
    );
}

#[test]
fn missing_font_blocks_conversion_without_disclosing_input_path() {
    let private_path = "C:/Users/alice/private-input.png";
    let output = run([
        "--json",
        "convert",
        private_path,
        "--output",
        "safe-output.txt",
    ]);
    assert_eq!(status(&output), 4);
    let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["command"], "convert");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("no built-in font"));
    assert!(!message.contains(private_path));
}

#[test]
fn capability_diagnostics_do_not_disclose_private_config_hosts() {
    let private_host = "private-host.example";
    let private_config = "https://private-host.example/private/settings.toml";
    let output = run([
        "--json",
        "convert",
        "input.png",
        "--output",
        "safe-output.txt",
        "--config",
        private_config,
    ]);
    // The URL is only ever treated as a local path, never fetched or echoed.
    assert!(matches!(status(&output), 2 | 3 | 8), "{}", status(&output));
    let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["command"], "convert");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(!message.contains(private_host));
    assert!(!message.contains(private_config));
}

#[cfg(unix)]
#[test]
fn dangling_output_symlink_is_treated_as_existing() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let output_path = dir.path().join("output.txt");
    symlink(Path::new("missing-target"), &output_path).unwrap();
    let output = run([
        OsStr::new("convert"),
        OsStr::new("input.png"),
        OsStr::new("--output"),
        output_path.as_os_str(),
    ]);
    assert_eq!(status(&output), 2);
    assert_eq!(
        fs::read_link(output_path).unwrap().as_path(),
        Path::new("missing-target")
    );
}

fn pattern_rgba_png(width: u32, height: u32) -> Vec<u8> {
    let mut pixels = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let bar = (height / 3..height / 2).contains(&y);
            let value = if bar {
                255
            } else if (x + y) % 2 == 0 {
                48
            } else {
                0
            };
            pixels.extend_from_slice(&[value, value, value, 255]);
        }
    }
    let mut encoded = Vec::new();
    let mut encoder = png::Encoder::new(&mut encoded, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&pixels).unwrap();
    drop(writer);
    encoded
}

fn shared_engine_frame_export(
    source_path: &Path,
    font_path: &Path,
    matcher: &str,
    adjustments: ascii_convert::AdjustmentSettings,
) -> Vec<u8> {
    let budget = Budget::new(32_000_000, 128_000_000, 512_000_000);
    let cancellation = CancellationToken::new();
    let geometry = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let repertoire = GlyphRepertoire::new(" AB").unwrap();
    let glyphs =
        load_glyph_table_with_repertoire(font_path, &repertoire, &geometry, &budget, &cancellation)
            .unwrap();
    let decode_limits = DecodeLimits::new(
        budget,
        DecodeResources::new(1, budget.max_frame_bytes()),
        16_384,
        16_384,
        budget.max_raster_bytes(),
        budget.max_frame_bytes(),
    );
    let mut source = fs::File::open(source_path).unwrap();
    let decoded = decode_image(&mut source, &decode_limits, &cancellation).unwrap();
    let metadata = FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 0, 0, 0, 0);
    let settings = ConversionSettings::new(
        GridSizing::columns(6),
        metadata,
        &cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .unwrap()
    .with_adjustments(adjustments)
    .unwrap();
    let frame = match matcher {
        "contour" => ascii_convert::convert_contour(
            decoded.view(),
            &glyphs,
            &settings,
            ascii_convert::ContourOptions::new(3, 0.3, 0.05, 0.20, 0.60, 0.20).unwrap(),
            &budget,
        )
        .unwrap()
        .into_frame(),
        _ => ascii_convert::convert_density_detailed(
            decoded.view(),
            &glyphs,
            &settings,
            &budget,
            &NormalizedRasterResources::new(budget.max_raster_bytes()),
        )
        .unwrap()
        .into_frame(),
    };
    export(&frame, &glyphs, ExportTarget::Text, &budget, &cancellation)
        .unwrap()
        .bytes()
        .to_vec()
}

#[test]
fn contour_matcher_and_adjustments_match_the_shared_engine_and_validate() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("pattern.png");
    let font = directory.path().join("font.ttf");
    fs::write(&source, pattern_rgba_png(48, 36)).unwrap();
    fs::write(&font, synthetic_font::synthetic_font(false)).unwrap();
    let base = |extra: &[&str]| {
        let mut args = vec![
            OsStr::new("convert").to_owned(),
            source.as_os_str().to_owned(),
            OsStr::new("--font").to_owned(),
            font.as_os_str().to_owned(),
            OsStr::new("--columns").to_owned(),
            OsStr::new("6").to_owned(),
            OsStr::new("--charset").to_owned(),
            OsStr::new(" AB").to_owned(),
            OsStr::new("--format").to_owned(),
            OsStr::new("txt").to_owned(),
            OsStr::new("--output").to_owned(),
            OsStr::new("-").to_owned(),
        ];
        args.extend(extra.iter().map(|value| OsStr::new(value).to_owned()));
        run(args)
    };

    let contour = base(&[
        "--matcher",
        "contour",
        "--contour-contrast",
        "0.3",
        "--contour-edge",
        "0.05",
    ]);
    assert_eq!(
        status(&contour),
        0,
        "contour conversion failed: {}",
        String::from_utf8_lossy(&contour.stderr)
    );
    assert_eq!(
        contour.stdout,
        shared_engine_frame_export(
            &source,
            &font,
            "contour",
            ascii_convert::AdjustmentSettings::default()
        )
    );

    let adjusted = base(&["--gamma", "2", "--exposure", "-0.5", "--sharpen", "0.5"]);
    assert_eq!(
        status(&adjusted),
        0,
        "adjusted conversion failed: {}",
        String::from_utf8_lossy(&adjusted.stderr)
    );
    assert_eq!(
        adjusted.stdout,
        shared_engine_frame_export(
            &source,
            &font,
            "density",
            ascii_convert::AdjustmentSettings {
                exposure: -0.5,
                gamma: 2.0,
                edge: Some(ascii_convert::EdgeSettings { gain: 0.5 }),
                ..ascii_convert::AdjustmentSettings::default()
            }
        )
    );

    // Contour never fits source colors, and thresholds/adjustments are validated before decoding.
    let source_color = base(&["--matcher", "contour", "--color", "source"]);
    assert_ne!(status(&source_color), 0);
    assert!(String::from_utf8_lossy(&source_color.stderr).contains("--color mono"));
    for invalid in [
        &["--matcher", "contour", "--contour-contrast", "1.5"][..],
        &["--gamma", "0"][..],
        &["--sharpen", "NaN"][..],
    ] {
        let output = base(invalid);
        assert_ne!(status(&output), 0, "{invalid:?} must be rejected");
        assert!(
            output.stdout.is_empty(),
            "no partial artwork for {invalid:?}"
        );
    }
}
