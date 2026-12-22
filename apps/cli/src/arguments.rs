use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use ascii_convert::{
    AdjustmentSettings, ContourOptions, EdgeSettings, EncodedSrgb, GlyphRepertoire, LinearRgb,
    OutputEncoding, decode_srgb, encode_output,
};
use ascii_runtime::refresh::{RefreshScope, UnknownRefreshScope};
use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};

use crate::diagnostic::CliError;

#[derive(Debug, Parser)]
#[command(
    name = "asciiwall",
    about = "Headless AsciiWall conversion (some engine integrations are not yet available)",
    color = clap::ColorChoice::Never
)]
pub struct Cli {
    /// Emit a single machine-readable status object on stdout.
    #[arg(long, global = true)]
    pub json: bool,
    /// Suppress non-error human output.
    #[arg(long, global = true)]
    pub quiet: bool,
    /// Request additional diagnostics on stderr.
    #[arg(long, global = true)]
    pub verbose: bool,
    /// Read application settings (settings.toml) from this path, read-only, validated against the
    /// shared settings registry. For `convert`, an explicit flag wins over a saved value, which
    /// wins over the built-in default; `--offline` wins over a saved network preference. Only
    /// `convert` accepts `--config`.
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,
    /// Disable diagnostic color; explicit ANSI artwork is unaffected.
    #[arg(long, global = true)]
    pub no_color: bool,
    /// Windows rejects recognized remote roots/provider flags and reparse points, then pins traversal and file I/O to checked handles; this does not guarantee no network I/O. Unsupported platforms reject offline conversion.
    #[arg(long, global = true)]
    pub offline: bool,
    /// Use this directory as the local library/data root instead of the platform directories.
    #[arg(long, global = true, value_name = "DIR")]
    pub data_root: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Convert a local image without starting a controller or wallpaper host.
    Convert(ConvertArgs),
    /// Ask a running controller to perform one named refresh scope.
    Refresh(RefreshArgs),
    /// Apply, pause, resume, stop or inspect wallpaper assignments on a running controller.
    #[command(subcommand)]
    Wallpaper(WallpaperCommand),
    /// List the controller's local display identifiers.
    #[command(subcommand)]
    Displays(DisplaysCommand),
    /// Ask the running controller to shut down gracefully.
    Quit(QuitArgs),
    /// Open a normal interactive preview window; never starts or claims a desktop host.
    Preview(PreviewArgs),
    /// Precompute an ASCII clip or rendered video through engine export APIs.
    Bake(BakeArgs),
    /// Run an explicitly requested local benchmark and write machine-readable evidence.
    Benchmark(BenchmarkArgs),
    /// Inspect strict single-cell glyph repertoires against a local font.
    #[command(subcommand)]
    Font(FontCommand),
    /// Inspect, validate, pack, import and export wallpaper packages.
    #[command(subcommand)]
    Package(PackageCommand),
    /// List, search, download and remove library packages.
    #[command(subcommand)]
    Library(LibraryCommand),
    /// Report observed capabilities and safe remediation; optionally write a redacted local export.
    Doctor(DoctorArgs),
    /// Read and atomically change settings through the shared typed registry.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Manage derived cache data only.
    #[command(subcommand)]
    Cache(CacheCommand),
    /// Clear caches or factory-reset app data; referenced user originals are never deleted.
    #[command(subcommand)]
    Reset(ResetCommand),
    /// Convert many images; reports one outcome per item and exits nonzero if any item failed
    /// (exit status follows the documented batch precedence).
    Batch(BatchArgs),
    /// Check TypeScript scene sources against the deterministic authoring subset.
    #[command(subcommand)]
    Scene(SceneCommand),
    /// Create a TypeScript + CSS scene project (project file, sources, SDK types, sample test)
    /// in a new or empty directory; works offline and never overwrites a file.
    Init(InitArgs),
    /// Compile a scene project to a verified scene.json and scene.map.json, written atomically.
    Build(BuildArgs),
    /// Watch a scene project, rebuild on save and hot-reload it into a preview window.
    Dev(DevArgs),
}

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Directory to create (or an existing empty directory).
    pub dir: PathBuf,
    /// Scene id (default: derived from the directory name).
    #[arg(long)]
    pub id: Option<String>,
}

#[derive(Debug, Args)]
pub struct BuildArgs {
    /// Project directory containing asciiwall.scene.json.
    #[arg(default_value = ".")]
    pub project: PathBuf,
    /// Output directory (default: the project's `out`).
    #[arg(long, value_name = "DIR")]
    pub out: Option<PathBuf>,
    /// Write nothing; exit 3 unless the existing output equals a fresh build byte for byte.
    #[arg(long)]
    pub check: bool,
    /// With --check: compare the fresh build with the scene.json packed in this package
    /// archive instead of the output directory (library intake); a mismatch names the first
    /// differing JSON pointer and the compiler versions.
    #[arg(
        long,
        value_name = "PACKAGE",
        requires = "check",
        conflicts_with = "out"
    )]
    pub reproduce: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct DevArgs {
    /// Project directory containing asciiwall.scene.json.
    #[arg(default_value = ".")]
    pub project: PathBuf,
    /// Emulated viewport in physical pixels, WIDTHxHEIGHT (default 1280x720).
    #[arg(long, value_name = "WxH")]
    pub size: Option<String>,
    /// Device pixel ratio of the emulated viewport (1 to 4, default 1).
    #[arg(long, value_name = "N")]
    pub dpr: Option<f64>,
    /// Comma-separated viewports to cycle with the V key (for example 1920x1080,1080x1920);
    /// the first is shown at start.
    #[arg(long, value_name = "LIST")]
    pub viewports: Option<String>,
    /// Author parameter override ID=VALUE; kept across reloads while the parameter exists.
    #[arg(long = "param", value_name = "ID=VALUE")]
    pub params: Vec<String>,
    /// Local font path (default on Windows: %WINDIR%\Fonts\consola.ttf).
    #[arg(long, value_name = "PATH")]
    pub font: Option<PathBuf>,
    /// Watch, rebuild and verify without opening a preview window.
    #[arg(long)]
    pub no_window: bool,
}

impl Command {
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Convert(_) => "convert",
            Self::Refresh(_) => "refresh",
            Self::Wallpaper(_) => "wallpaper",
            Self::Displays(_) => "displays",
            Self::Quit(_) => "quit",
            Self::Preview(_) => "preview",
            Self::Bake(_) => "bake",
            Self::Benchmark(_) => "benchmark",
            Self::Font(_) => "font",
            Self::Package(_) => "package",
            Self::Library(_) => "library",
            Self::Doctor(_) => "doctor",
            Self::Config(_) => "config",
            Self::Cache(_) => "cache",
            Self::Reset(_) => "reset",
            Self::Batch(_) => "batch",
            Self::Scene(_) => "scene",
            Self::Init(_) => "init",
            Self::Build(_) => "build",
            Self::Dev(_) => "dev",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum SceneCommand {
    /// Parse one TypeScript entry module, enforce the authoring subset and report coded
    /// diagnostics; executes nothing and writes nothing.
    Check {
        /// TypeScript entry module (for example src/scene.ts).
        source: PathBuf,
    },
    /// Write the @asciiwall/sdk type package (index.d.ts, package.json, tsconfig.base.json,
    /// README.md) embedded in this build, or compare a directory with it.
    SdkTypes {
        /// Directory to write (for example sdk or sdk/asciiwall-sdk); created if missing.
        #[arg(long)]
        out: PathBuf,
        /// Compare instead of writing: exit 3 if any file differs or is missing.
        #[arg(long)]
        check: bool,
    },
    /// Render the golden cases of a project's tests/scene.tests.json and compare glyphs and
    /// colours exactly with tests/goldens/.
    Test {
        /// Project directory containing asciiwall.scene.json.
        #[arg(default_value = ".")]
        project: PathBuf,
        /// Record the rendered frames as the new goldens instead of comparing.
        #[arg(long)]
        update: bool,
        /// Local font for every case (overrides the test file's `font`).
        #[arg(long, value_name = "PATH")]
        font: Option<PathBuf>,
        /// Run only the case with this name.
        #[arg(long, value_name = "NAME")]
        case: Option<String>,
        /// Also write every rendered frame as `<case>-<tick>.png` in this directory, drawn over
        /// the case's viewport like the wallpaper presenter (for visual review).
        #[arg(long, value_name = "DIR")]
        png: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum FontCommand {
    /// Report every repertoire entry with its raster preview, coverage and availability state.
    Inspect(FontInspectArgs),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum RepertoirePreset {
    /// Printable ASCII including space.
    Ascii,
    /// Unicode block elements U+2580..U+259F.
    Blocks,
    /// Braille patterns U+2800..U+28FF.
    Braille,
    /// All of the above.
    All,
}

#[derive(Debug, Args)]
pub struct FontInspectArgs {
    /// Explicit local font path.
    #[arg(long, value_name = "PATH")]
    pub font: PathBuf,
    /// Candidate glyphs to inspect, in order; entries that are controls, bidi controls,
    /// combining marks, multi-cell or emoji scalars, or repeats are reported as rejected.
    #[arg(long, value_name = "GLYPHS", conflicts_with = "preset")]
    pub charset: Option<String>,
    /// Curated repertoire to inspect instead of `--charset`.
    #[arg(long, value_enum)]
    pub preset: Option<RepertoirePreset>,
    /// Raster size in pixels used for the preview.
    #[arg(long, default_value_t = 8.0, value_name = "PX")]
    pub raster_size: f32,
    /// Fixed cell width in pixels.
    #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u32).range(1..=1024))]
    pub cell_width: u32,
    /// Fixed cell height in pixels.
    #[arg(long, default_value_t = 12, value_parser = clap::value_parser!(u32).range(1..=1024))]
    pub cell_height: u32,
    /// Baseline in pixels from the top of the cell.
    #[arg(long, default_value_t = 9, value_parser = clap::value_parser!(u32).range(0..=1024))]
    pub baseline: u32,
    /// Include each glyph's rasterized coverage mask as a printable-ASCII picture.
    #[arg(long)]
    pub masks: bool,
    /// Exit with a validation error unless every entry is available.
    #[arg(long)]
    pub strict: bool,
}

#[derive(Debug, Default, Args)]
pub struct DoctorArgs {
    /// Diagnose one symptom (for example unexpected-pause, tray-missing).
    #[arg(long, value_name = "ID")]
    pub symptom: Option<String>,
    /// Redact display names in addition to the default redactions.
    #[arg(long)]
    pub redact_display: bool,
    /// Redact GPU device and driver details in addition to the default redactions.
    #[arg(long)]
    pub redact_driver: bool,
    /// Report the safe-mode startup plan.
    #[arg(long)]
    pub safe_mode: bool,
    /// Write a redacted, versioned diagnostic report to this new local file; never uploaded.
    #[arg(long, value_name = "FILE")]
    pub export: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct PreviewArgs {
    /// Local source path.
    pub source: PathBuf,
    /// Named preset from the local preset store (`presets.toml` in the config directory).
    #[arg(long, value_name = "NAME")]
    pub preset: Option<String>,
    /// Preview grid width in columns (default 120).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub columns: Option<u32>,
    /// Show only the first frame, rendered on the CPU, with no animation or effects.
    #[arg(long)]
    pub safe_mode: bool,
    /// Local font path; required because no built-in font is supplied.
    #[arg(long, value_name = "PATH")]
    pub font: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum BakeFormat {
    #[value(name = "ascii-clip")]
    AsciiClip,
    Video,
    /// A portable `.asciiwall` package whose source is the baked ASCII clip.
    Package,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum EventReplay {
    /// No recorded interaction is replayed; the bake is a pure function of the recipe.
    None,
    /// Replay recorded normalized events; live interaction is never retained.
    Recorded,
}

#[derive(Debug, Args)]
pub struct BakeArgs {
    /// Local source path.
    pub source: PathBuf,
    /// Destination path.
    #[arg(long, value_name = "FILE")]
    pub output: PathBuf,
    /// Output representation; inferred from the extension (`.ascii-clip`, `.gif`, `.apng`,
    /// `.asciiwall`) when omitted.
    #[arg(long, value_enum)]
    pub format: Option<BakeFormat>,
    /// Rational frame rate such as 30 or 30000/1001.
    #[arg(long, default_value = "30", value_name = "N[/D]")]
    pub fps: String,
    /// Start offset such as 0s, 1500ms or 2.5s.
    #[arg(long, default_value = "0s", value_name = "TIME")]
    pub start: String,
    /// Duration such as 12s or 1500ms.
    #[arg(long, value_name = "TIME")]
    pub duration: String,
    /// Video canvas width in pixels (grid columns = width / 8 px cells) or clip columns;
    /// defaults to 240 columns.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub width: Option<u32>,
    /// Video canvas height in pixels (the grid is centered, padded or cropped); clip rows
    /// follow the source aspect ratio.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub height: Option<u32>,
    /// Deterministic seed; recorded in the recipe. Defaults to 0.
    #[arg(long)]
    pub seed: Option<u64>,
    /// Video encoder from this build's inventory (listed by `asciiwall doctor`; currently
    /// `gif` and `apng`); inferred from a .gif/.apng output. Any other name is a capability
    /// error that lists the encoders actually compiled in.
    #[arg(long)]
    pub encoder: Option<String>,
    /// Local font path. Without it the built-in `builtin-mono` face (printable ASCII, original
    /// MIT bitmap design) is used, which gives byte-identical bakes on every host.
    #[arg(long, value_name = "PATH")]
    pub font: Option<PathBuf>,
    /// Event replay choice recorded with the recipe; `recorded` needs a scene event log.
    #[arg(long, value_enum, default_value = "none")]
    pub event_replay: EventReplay,
    /// Package identity and rights for `--format package`: a JSON file with `id`, `version`,
    /// `name`, `summary`, `authors`, `license`, `license_files` (read next to the file) and
    /// optional `tags` and `settings`.
    #[arg(long, value_name = "FILE")]
    pub package_descriptor: Option<PathBuf>,
    /// Replace an existing output only after a complete successful export.
    #[arg(long)]
    pub overwrite: bool,
}

#[derive(Debug, Args)]
pub struct BenchmarkArgs {
    /// Local source image path.
    pub source: PathBuf,
    /// Named preset from the local preset store (`presets.toml` in the config directory).
    #[arg(long, value_name = "NAME")]
    pub preset: Option<String>,
    /// Untimed warmup iterations; required, there is no implicit default.
    #[arg(long, value_parser = clap::value_parser!(u32).range(0..=1000))]
    pub warmup: u32,
    /// Measured iterations; required, there is no implicit default.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=10000))]
    pub frames: u32,
    /// Grid width benchmarked (default: the preset's grid.columns, else 240).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub columns: Option<u32>,
    /// Explicit local font path; no built-in font is currently supplied.
    #[arg(long, value_name = "PATH")]
    pub font: Option<PathBuf>,
    /// Evidence file; without it `--json` prints the evidence to stdout.
    #[arg(long, value_name = "FILE")]
    pub output: Option<PathBuf>,
    /// Replace an existing evidence file only after the run completes.
    #[arg(long)]
    pub overwrite: bool,
}

#[derive(Debug, Args)]
pub struct RefreshArgs {
    /// One of: redraw, reload-source, restart-scene, reattach-desktop, rescan-library.
    #[arg(long, value_name = "SCOPE", value_parser = parse_refresh_scope)]
    pub scope: RefreshScope,
    /// Settings revision this request was issued against; a newer committed revision conflicts.
    #[arg(long, value_name = "REVISION")]
    pub expected_revision: Option<u64>,
    /// Request ID, to repeat this exact request safely.
    #[arg(long, value_name = "ID")]
    pub request_id: Option<String>,
}

#[derive(Debug, Args)]
pub struct QuitArgs {
    /// Settings revision this request was issued against; a newer committed revision conflicts.
    #[arg(long, value_name = "REVISION")]
    pub expected_revision: Option<u64>,
    /// Request ID, to repeat this exact request safely.
    #[arg(long, value_name = "ID")]
    pub request_id: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum DisplaysCommand {
    /// Local output identifiers known to the controller.
    List,
}

#[derive(Debug, Subcommand)]
pub enum WallpaperCommand {
    /// Apply an installed package to an explicit display.
    Apply(ApplyArgs),
    /// Add the user pause reason to an assignment.
    Pause(TargetArgs),
    /// Clear the user pause reason only, never a lock or power reason.
    Resume(TargetArgs),
    /// Detach the owned wallpaper and reveal the existing background.
    Stop(TargetArgs),
    /// Report assignments, effective state, pause reasons and controller capabilities.
    Status(StatusArgs),
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Report the durable state of one job (its request ID) instead of the assignments.
    #[arg(long, value_name = "REQUEST_ID")]
    pub job: Option<String>,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("target").required(true).args(["display", "all_displays"])))]
pub struct TargetArgs {
    /// Controller display ID from `displays list`.
    #[arg(long, value_name = "ID")]
    pub display: Option<String>,
    /// Explicitly act on every eligible display.
    #[arg(long)]
    pub all_displays: bool,
    /// Revision this decision is based on; a newer committed revision is a conflict (exit 12).
    #[arg(long, value_name = "REVISION")]
    pub expected_revision: Option<u64>,
    /// Request ID, to repeat this exact request safely (requires --expected-revision).
    #[arg(long, value_name = "ID")]
    pub request_id: Option<String>,
    /// Start the controller when none is running. Unavailable in this build.
    #[arg(long)]
    pub start: bool,
}

#[derive(Debug, Args)]
pub struct ApplyArgs {
    /// Installed package ID.
    pub package: String,
    #[command(flatten)]
    pub target: TargetArgs,
}

fn parse_refresh_scope(value: &str) -> Result<RefreshScope, String> {
    value
        .parse()
        .map_err(|error: UnknownRefreshScope| error.to_string())
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Print the effective value of one setting.
    Get {
        /// Registry key, for example `conversion.matcher`.
        key: String,
    },
    /// Persist one setting (one atomic revision).
    Set {
        key: String,
        value: String,
        /// Reject the write unless the stored revision equals this number.
        #[arg(long, value_name = "N")]
        expect_revision: Option<u64>,
    },
    /// Remove one saved override so the registry default applies.
    Reset {
        key: String,
        /// Reject the write unless the stored revision equals this number.
        #[arg(long, value_name = "N")]
        expect_revision: Option<u64>,
    },
    /// Explain a setting: type, range, scope, default, saved value, effective value and source.
    Explain { key: String },
    /// Apply a JSON object of `key: value` (null resets) as one all-or-nothing batch.
    Apply {
        /// Batch file.
        file: PathBuf,
        /// Reject the batch unless the stored revision equals this number.
        #[arg(long, value_name = "N")]
        expect_revision: Option<u64>,
    },
}

/// `asciiwall batch <INPUT>... --output-dir DIR [--format F] [-- <convert options>]`.
#[derive(Debug, Args)]
pub struct BatchArgs {
    /// Images to convert (at most 256). Each produces `<stem>.<ext>` in the output folder.
    #[arg(required = true, value_name = "INPUT")]
    pub inputs: Vec<PathBuf>,
    /// Existing folder that receives one output per successful item.
    #[arg(long, value_name = "DIR")]
    pub output_dir: PathBuf,
    /// Output format for every item.
    #[arg(long, value_enum, default_value = "txt")]
    pub format: Format,
    /// Replace existing outputs only after each item's complete successful export.
    #[arg(long)]
    pub overwrite: bool,
    /// Conversion options applied to every item, after `--` (for example `-- --columns 80`).
    #[arg(last = true, value_name = "CONVERT_OPTIONS")]
    pub convert_args: Vec<std::ffi::OsString>,
}

#[derive(Debug, Subcommand)]
pub enum ResetCommand {
    /// Remove derived caches, catalog responses, staging and redacted logs.
    Cache {
        /// Execute the reset; without it the plan is only previewed.
        #[arg(long)]
        confirm: bool,
    },
    /// Remove settings, caches and logs (and the managed library with --include-library).
    Factory {
        /// Also remove imported packages and managed copies.
        #[arg(long)]
        include_library: bool,
        /// Execute the reset; without it the plan is only previewed.
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum CacheCommand {
    /// Remove derived cache data; packages, projects and sources are never touched and leased
    /// entries are retained.
    Clear,
}

#[derive(Debug, Subcommand)]
pub enum PackageCommand {
    /// Bounded metadata inspection; extracts and activates nothing.
    Inspect {
        /// Package archive.
        archive: PathBuf,
    },
    /// Full static validation; makes no network request.
    Validate {
        /// Package archive.
        archive: PathBuf,
    },
    /// Build an archive from a source directory containing manifest.source.json, or build a
    /// TypeScript + CSS scene project (asciiwall.scene.json) and pack its compiled scene.json
    /// with the project's package/ directory; sources, stylesheets and source maps are never
    /// packed.
    Pack {
        /// Source directory or scene project directory.
        source: PathBuf,
        /// Archive to create.
        #[arg(long, value_name = "FILE")]
        output: PathBuf,
        /// Replace an existing archive after a complete successful pack.
        #[arg(long)]
        overwrite: bool,
    },
    /// Validate and install an immutable local package; never applies it.
    Import {
        /// Package archive.
        archive: PathBuf,
    },
    /// Export an installed package after rights and privacy review.
    Export {
        /// Installed package id.
        id: String,
        /// Exact installed version; required when several versions are installed.
        #[arg(long)]
        version: Option<String>,
        /// Archive to create.
        #[arg(long, value_name = "FILE")]
        output: PathBuf,
        /// Confirm the rights/privacy review result.
        #[arg(long)]
        confirm_review: bool,
        /// Replace an existing archive after a complete successful export.
        #[arg(long)]
        overwrite: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum LibraryCommand {
    /// Installed local metadata.
    List,
    /// Search installed packages and the cached catalog; never uses the network.
    Search {
        /// Search terms; all must match.
        #[arg(required = true)]
        terms: Vec<String>,
    },
    /// Catalog operations.
    #[command(subcommand)]
    Catalog(CatalogCommand),
    /// Explicit verified download of a cached-catalog entry; does not apply it.
    Download {
        /// Package id.
        id: String,
        /// Exact package version.
        #[arg(long)]
        version: String,
        /// Permit this network operation.
        #[arg(long)]
        allow_network: bool,
        /// Approved catalog origin, https://host[:port].
        #[arg(long, value_name = "ORIGIN")]
        catalog_origin: Option<String>,
    },
    /// Remove a managed package after active-reference and dependency checks.
    Remove {
        /// Package id.
        id: String,
        /// Exact installed version.
        #[arg(long)]
        version: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum CatalogCommand {
    /// Explicit network operation: refresh the cached catalog index.
    Refresh {
        /// Permit this network operation.
        #[arg(long)]
        allow_network: bool,
        /// Approved catalog origin, https://host[:port].
        #[arg(long, value_name = "ORIGIN")]
        catalog_origin: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct ConvertArgs {
    /// Local source image path.
    pub image: PathBuf,
    /// Destination path, or '-' for stdout.
    #[arg(long, value_name = "FILE")]
    pub output: PathBuf,
    /// Explicit local font path; no built-in font is currently supplied.
    #[arg(long, value_name = "PATH")]
    pub font: Option<PathBuf>,
    /// Requested output grid width.
    #[arg(long, default_value_t = 240, value_parser = clap::value_parser!(u32).range(1..))]
    pub columns: u32,
    /// Matching algorithm: density, bounded structural shortlist/reconstruction, or contour.
    ///
    /// Contour is an aesthetic/structure tradeoff, not universally higher fidelity: it emphasizes
    /// oriented edges and suppresses low-contrast texture (with visible tone loss).
    #[arg(long, value_enum, default_value = "density")]
    pub matcher: Matcher,
    /// Contour matcher: minimum normalized coverage kept as foreground, in [0, 1]; fainter
    /// texture becomes background.
    #[arg(long, default_value_t = 0.12, value_name = "0..1")]
    pub contour_contrast: f64,
    /// Contour matcher: minimum normalized coverage gradient treated as an edge, in [0, 1].
    #[arg(long, default_value_t = 0.10, value_name = "0..1")]
    pub contour_edge: f64,
    /// Artistic exposure in stops, [-8, 8], applied after fit/resampling, before matching.
    #[arg(
        long,
        default_value_t = 0.0,
        allow_negative_numbers = true,
        value_name = "STOPS"
    )]
    pub exposure: f64,
    /// Artistic contrast multiplier around linear-light 0.5, [0, 4].
    #[arg(long, default_value_t = 1.0, value_name = "FACTOR")]
    pub contrast: f64,
    /// Artistic gamma, [0.1, 4] (not source transfer decoding); 1 is identity.
    #[arg(long, default_value_t = 1.0, value_name = "GAMMA")]
    pub gamma: f64,
    /// Artistic saturation multiplier, [0, 4].
    #[arg(long, default_value_t = 1.0, value_name = "FACTOR")]
    pub saturation: f64,
    /// Bounded radius-one edge emphasis gain, [0, 1]; 0 disables it.
    #[arg(long, default_value_t = 0.0, value_name = "GAIN")]
    pub sharpen: f64,
    /// Strict supported single-cell glyph repertoire.
    #[arg(long, default_value = " .:-=+*#%@", value_name = "GLYPHS")]
    pub charset: String,
    /// Cell colors. Source mode uses original-color fitting for the selected matcher.
    #[arg(long, value_enum, default_value = "mono")]
    pub color: Color,
    /// sRGB foreground for monochrome matching as RRGGBB; incompatible with `--color source`.
    #[arg(long, value_name = "RRGGBB")]
    pub foreground: Option<String>,
    /// sRGB background for monochrome matching as RRGGBB; incompatible with `--color source`.
    #[arg(long, value_name = "RRGGBB")]
    pub background: Option<String>,
    /// Output format; inferred from .txt, .ans/.ansi, or .png. PNG rasterizes the shared frame
    /// through the offscreen GPU renderer; unavailable adapters return a capability error.
    #[arg(long, value_enum)]
    pub format: Option<Format>,
    /// ANSI palette for ANSI output; defaults to truecolor. Valid only with ANSI output.
    #[arg(long, value_enum)]
    pub ansi_palette: Option<AnsiPalette>,
    /// Replace an existing output only after a complete successful export.
    #[arg(long)]
    pub overwrite: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum Matcher {
    Density,
    Structural,
    Contour,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum Color {
    Mono,
    Source,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum AnsiPalette {
    Ansi16,
    Ansi256,
    Truecolor,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum Format {
    Txt,
    Ansi,
    Png,
}

impl Format {
    fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?;
        if extension.eq_ignore_ascii_case("txt") {
            Some(Self::Txt)
        } else if extension.eq_ignore_ascii_case("ans") || extension.eq_ignore_ascii_case("ansi") {
            Some(Self::Ansi)
        } else if extension.eq_ignore_ascii_case("png") {
            Some(Self::Png)
        } else {
            None
        }
    }
}

impl ConvertArgs {
    /// Validates the request without opening or modifying the destination.
    pub fn validate(&self, json: bool) -> Result<(Format, GlyphRepertoire), CliError> {
        #[cfg(windows)]
        {
            self.validate_inner(json, None)
        }
        #[cfg(not(windows))]
        {
            self.validate_inner(json)
        }
    }

    #[cfg(windows)]
    pub(crate) fn validate_with_output_state(
        &self,
        json: bool,
        output_state: OutputPathState,
    ) -> Result<(Format, GlyphRepertoire), CliError> {
        self.validate_inner(json, Some(output_state))
    }

    fn validate_inner(
        &self,
        json: bool,
        #[cfg(windows)] bound_output_state: Option<OutputPathState>,
    ) -> Result<(Format, GlyphRepertoire), CliError> {
        if self.image.as_os_str().is_empty()
            || self.output.as_os_str().is_empty()
            || self
                .font
                .as_ref()
                .is_some_and(|path| path.as_os_str().is_empty())
        {
            return Err(CliError::usage(
                "input, font, and output paths must not be empty",
            ));
        }

        let stdout = self.output.as_os_str() == OsStr::new("-");
        if json && stdout {
            return Err(CliError::usage(
                "artwork and JSON status cannot both be written to stdout",
            ));
        }

        // Offline Windows callers supply state from the pinned destination directory handle;
        // other callers retain the path-based validation contract.
        #[cfg(windows)]
        let output_metadata = if !stdout && bound_output_state.is_none() {
            Some(fs::symlink_metadata(&self.output))
        } else {
            None
        };
        #[cfg(not(windows))]
        let output_metadata = if !stdout {
            Some(fs::symlink_metadata(&self.output))
        } else {
            None
        };
        #[cfg(windows)]
        let output_exists = match bound_output_state {
            Some(OutputPathState::Missing) => false,
            Some(OutputPathState::File | OutputPathState::Directory) => true,
            None => matches!(&output_metadata, Some(Ok(_))),
        };
        #[cfg(not(windows))]
        let output_exists = matches!(&output_metadata, Some(Ok(_)));
        if !stdout && !self.overwrite && output_exists {
            return Err(CliError::usage(
                "output already exists; use --overwrite to replace it",
            ));
        }

        if !stdout {
            #[cfg(windows)]
            match bound_output_state {
                Some(OutputPathState::Directory) => {
                    return Err(CliError::io("output path is a directory"));
                }
                Some(OutputPathState::Missing | OutputPathState::File) => {}
                None => match output_metadata.unwrap_or_else(|| fs::symlink_metadata(&self.output))
                {
                    Ok(metadata) if metadata.is_dir() => {
                        return Err(CliError::io("output path is a directory"));
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                        return Err(CliError::permission("cannot inspect output path"));
                    }
                    Err(_) => return Err(CliError::io("cannot inspect output path")),
                },
            }
            #[cfg(not(windows))]
            match output_metadata.unwrap_or_else(|| fs::symlink_metadata(&self.output)) {
                Ok(metadata) if metadata.is_dir() => {
                    return Err(CliError::io("output path is a directory"));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    return Err(CliError::permission("cannot inspect output path"));
                }
                Err(_) => return Err(CliError::io("cannot inspect output path")),
            }
        }

        let inferred = if stdout {
            None
        } else {
            Format::from_path(&self.output)
        };
        if self.format.is_some() && inferred.is_some() && self.format != inferred {
            return Err(CliError::usage(
                "output format conflicts with the file extension",
            ));
        }
        let format = match (self.format, inferred, stdout) {
            (Some(format), _, _) | (None, Some(format), _) => format,
            (None, None, true) => Format::Txt,
            (None, None, false) => {
                return Err(CliError::usage(
                    "specify --format when the output extension does not identify a format",
                ));
            }
        };
        if self.color == Color::Source && (self.foreground.is_some() || self.background.is_some()) {
            return Err(CliError::usage(
                "--foreground and --background cannot be used with --color source",
            ));
        }
        if self.color == Color::Mono {
            self.density_colors()?;
        }
        if self.matcher == Matcher::Contour && self.color == Color::Source {
            return Err(CliError::usage(
                "--matcher contour uses fixed foreground/background colors; use --color mono",
            ));
        }
        self.contour_options(1)?;
        self.adjustments()?;

        if self.ansi_palette.is_some() && format != Format::Ansi {
            return Err(CliError::usage(
                "--ansi-palette is only valid with ANSI output",
            ));
        }

        let repertoire = GlyphRepertoire::new(&self.charset).map_err(|_| {
            CliError::validation("charset must contain unique supported single-cell glyphs")
        })?;
        Ok((format, repertoire))
    }

    /// Validated contour thresholds with a shortlist bounded by the loaded glyph count.
    pub(crate) fn contour_options(&self, glyph_count: usize) -> Result<ContourOptions, CliError> {
        ContourOptions::new(
            glyph_count.clamp(1, 8),
            self.contour_contrast,
            self.contour_edge,
            0.20,
            0.60,
            0.20,
        )
        .map_err(|_| {
            CliError::validation(
                "--contour-contrast and --contour-edge must be finite values in [0, 1]",
            )
        })
    }

    /// Validated artistic adjustments; identity values leave conversion unchanged.
    pub(crate) fn adjustments(&self) -> Result<AdjustmentSettings, CliError> {
        AdjustmentSettings {
            exposure: self.exposure,
            contrast: self.contrast,
            gamma: self.gamma,
            saturation: self.saturation,
            edge: Some(EdgeSettings { gain: self.sharpen }),
        }
        .validate()
        .map_err(|_| {
            CliError::validation(
                "adjustments must be finite: exposure [-8, 8], contrast [0, 4], gamma [0.1, 4], saturation [0, 4], sharpen [0, 1]",
            )
        })
    }

    pub(crate) fn density_colors(&self) -> Result<(LinearRgb, LinearRgb), CliError> {
        let foreground = parse_srgb_hex(self.foreground.as_deref().unwrap_or("FFFFFF"))?;
        let background = parse_srgb_hex(self.background.as_deref().unwrap_or("000000"))?;
        if foreground.luminance().value() == background.luminance().value()
            || encode_output(foreground, OutputEncoding::Srgb8).channels()
                == encode_output(background, OutputEncoding::Srgb8).channels()
        {
            return Err(CliError::validation(
                "foreground and background must be visually distinct",
            ));
        }
        Ok((foreground, background))
    }
}

fn parse_srgb_hex(value: &str) -> Result<LinearRgb, CliError> {
    let digits = value.strip_prefix('#').unwrap_or(value);
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(CliError::validation(
            "foreground and background must use six-digit sRGB hex colors",
        ));
    }
    let channel = |range| {
        u8::from_str_radix(&digits[range], 16)
            .map(|value| f64::from(value) / 255.0)
            .map_err(|_| {
                CliError::validation("foreground and background must use six-digit sRGB hex colors")
            })
    };
    let encoded =
        EncodedSrgb::new(channel(0..2)?, channel(2..4)?, channel(4..6)?).map_err(|_| {
            CliError::validation("foreground and background must use six-digit sRGB hex colors")
        })?;
    Ok(decode_srgb(encoded))
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OutputPathState {
    Missing,
    File,
    Directory,
}
