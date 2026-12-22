//! `bake`: resolves a deterministic recipe and precomputes it into a real ascii-clip, an
//! animated GIF/APNG, or a portable `.asciiwall` package that carries the baked clip, through
//! the transactional export pipeline (VID-014; packages via PKG-009/PKG-010, see
//! [`crate::bake_package`]).
//!
//! The source (PNG/JPEG still, or GIF/APNG animation) is converted with the shared density
//! engine at every frame time `start + i * den / num` seconds. `ascii-clip` keeps the glyph
//! grid; `video` rasterizes the grid on the CPU and encodes it with an encoder compiled into this
//! build (`gif` or `apng`, both pure Rust; no FFmpeg). Unsupported encoders, containers and
//! frame rates fail with a capability error before any frame is rendered. Output is staged
//! beside the destination, reopened and validated, then published atomically; failures and
//! cancellation leave an existing destination untouched.

use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ascii_convert::{
    BUILTIN_MONO_DESIGN_VERSION, BUILTIN_MONO_FACE, BUILTIN_MONO_LICENSE, ColorNormalizationError,
    DensityConversionError, GlyphConfig, GlyphRepertoire, GlyphTable, NormalizedRasterResources,
    build_builtin_glyph_table, build_glyph_table,
};
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, CancellationToken, Error, FrameMetadata, GridSize,
    MalformedReason, UnsupportedReason,
};
use ascii_media::{
    Animation, DecodeLimits, DecodeResources, DecodedFrame, VideoContainer, decode_animation,
    decode_image, encoder_name, video_encoder_capabilities,
};
use ascii_render::{
    AnimatedContainer, AsciiFrameSequence, ClipExportProducer, FrameRate, SequenceExportSpec,
    VideoExportProducer,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::arguments::{BakeArgs, BakeFormat, Color, EventReplay, Format, Matcher};
use crate::diagnostic::CliError;
use crate::font::{FontLoadError, open_regular_input_file, read_font_bytes};
use crate::{ExecutionError, conversion_budget, convert, density_error, export, font_error};

const MAX_FRAMES: u64 = 108_000;
const MAX_DIMENSION: u32 = 16_384;
const MAX_TIME_MS: u64 = 24 * 60 * 60 * 1000;
/// Grid width when `--width` is not given (the `convert` default).
const DEFAULT_COLUMNS: u32 = 240;
/// Glyph repertoire, ordered light to dense (the `convert` default).
const BAKE_REPERTOIRE: &str = " .:-=+*#%@";
/// Bound on retained decoded source frames (an animation keeps every composed canvas).
const MAX_SOURCE_DECODE_BYTES: u64 = 512 * 1024 * 1024;
/// Bound on encoder, packet, readback and reopen memory for one video bake.
const VIDEO_MEMORY_LIMIT: u64 = 512 * 1024 * 1024;
/// Bound on clip writer scratch and clip reader validation.
const CLIP_WORKING_BYTES: u64 = 256 * 1024 * 1024;

/// Video encoders compiled into this build, from the media crate's capability table.
pub(crate) fn video_encoders() -> Vec<&'static str> {
    video_encoder_capabilities()
        .combinations
        .iter()
        .filter_map(|combination| encoder_name(combination.container))
        .collect()
}

/// What `bake` can produce in this build, for the engine capability report (`doctor`).
///
/// `ascii-clip` is conformant: it needs no external tool or font, and two runs of the same
/// recipe write byte-identical clips on every host (pinned by the CLI conformance tests).
pub(crate) fn capability_report() -> Value {
    json!({
        "ascii_clip": {
            "status": "conformant",
            "writer": "ascii-clip v1, uncompressed",
            "deterministic": true,
            "default_font": {
                "source": "builtin",
                "face": BUILTIN_MONO_FACE,
                "design_version": BUILTIN_MONO_DESIGN_VERSION,
                "license": BUILTIN_MONO_LICENSE,
                "coverage": "printable ASCII (U+0020..U+007E)",
            },
            "font_option": "--font PATH selects a local font file instead",
            "repertoire": BAKE_REPERTOIRE,
        },
        "package": {
            "status": "implemented",
            "source": "the ascii-clip writer above, packed as a portable .asciiwall package",
        },
        "video": {
            "status": "implemented",
            "encoder_names": video_encoders(),
            "webm": "unavailable: no WebM encoder is compiled into this build",
        },
    })
}

/// One line per bake format for the human `doctor` report.
pub(crate) fn capability_lines() -> Vec<String> {
    vec![
        format!(
            "bake ascii-clip: conformant (default font {BUILTIN_MONO_FACE} v{BUILTIN_MONO_DESIGN_VERSION}, {BUILTIN_MONO_LICENSE}; byte-identical output)"
        ),
        "bake package: implemented (ascii-clip source)".to_owned(),
        format!(
            "bake video: implemented (encoders: {}; WebM unavailable)",
            video_encoders().join(", ")
        ),
    ]
}

fn container_for(encoder: &str) -> Option<AnimatedContainer> {
    let combination = video_encoder_capabilities()
        .combinations
        .iter()
        .find(|combination| encoder_name(combination.container) == Some(encoder))?;
    match combination.container {
        VideoContainer::Gif => Some(AnimatedContainer::Gif),
        VideoContainer::Apng => Some(AnimatedContainer::Apng),
        _ => None,
    }
}

/// Everything that determines a bake, in a stable key order. Equal requests give equal recipes.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct BakeRecipe {
    pub format: BakeFormat,
    pub fps: (u32, u32),
    pub start_ms: u64,
    pub duration_ms: u64,
    pub frames: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub seed: u64,
    pub seed_defaulted: bool,
    /// Requested or extension-implied encoder name (video only).
    pub encoder: Option<String>,
    /// Lower-case output extension when it names a video container.
    pub container_extension: Option<&'static str>,
    /// Whether a local font file was selected; otherwise the built-in face is used.
    pub font_recorded: bool,
    pub event_replay: EventReplay,
}

impl BakeRecipe {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "format": match self.format {
                BakeFormat::AsciiClip => "ascii-clip",
                BakeFormat::Video => "video",
                BakeFormat::Package => "package",
            },
            "fps": { "numerator": self.fps.0, "denominator": self.fps.1 },
            "time_range_ms": { "start": self.start_ms, "duration": self.duration_ms },
            "frames": self.frames,
            "width": self.width,
            "height": self.height,
            "seed": self.seed,
            "seed_defaulted": self.seed_defaulted,
            "encoder": self.encoder,
            "font_recorded": self.font_recorded,
            "font": if self.font_recorded {
                json!({ "source": "local-file" })
            } else {
                json!({
                    "source": "builtin",
                    "face": BUILTIN_MONO_FACE,
                    "design_version": BUILTIN_MONO_DESIGN_VERSION,
                })
            },
            "event_replay": match self.event_replay {
                EventReplay::None => "none",
                EventReplay::Recorded => "recorded",
            },
            "audio": "absent",
            "warnings": warnings(self.format),
        })
    }
}

fn warnings(format: BakeFormat) -> Vec<&'static str> {
    let mut notes = vec![
        "Live pointer, click, and window interaction is not retained in a bake; only the recorded recipe above is.",
        "Image sources have no procedural randomness; the seed is recorded but does not change frames.",
    ];
    if format == BakeFormat::Video {
        notes.push(
            "Video pixels show the ASCII artwork; grid structure and glyph choices are not editable data after baking.",
        );
    }
    if format == BakeFormat::Package {
        notes.push(
            "The package ships the baked ASCII clip, not the original source; conversion does not erase the original artwork's rights.",
        );
    }
    notes
}

fn lower_name(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_str()?.to_ascii_lowercase())
}

fn format_from_path(path: &Path) -> Option<BakeFormat> {
    let name = lower_name(path)?;
    if name.ends_with(".ascii-clip") || name.ends_with(".asciiclip") {
        Some(BakeFormat::AsciiClip)
    } else if name.ends_with(".asciiwall") {
        Some(BakeFormat::Package)
    } else if video_extension(path).is_some() && !name.ends_with(".png") {
        Some(BakeFormat::Video)
    } else {
        None
    }
}

/// Video container named by the output extension. `.png` names APNG only together with an
/// explicit `--format video`.
fn video_extension(path: &Path) -> Option<&'static str> {
    let name = lower_name(path)?;
    ["gif", "apng", "png", "webm", "mp4", "mkv"]
        .into_iter()
        .find(|extension| {
            name.strip_suffix(extension)
                .is_some_and(|stem| stem.ends_with('.'))
        })
}

/// Encoder an extension implies, if this build has one for it.
fn extension_encoder(extension: &str) -> Option<&'static str> {
    match extension {
        "gif" => Some("gif"),
        "apng" | "png" => Some("apng"),
        _ => None,
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Parses `N` or `N/D` into a reduced rational no higher than the engine's frame-rate ceiling.
pub(crate) fn parse_fps(text: &str) -> Result<(u32, u32), CliError> {
    let invalid = || CliError::usage("--fps must be a positive rational such as 30 or 30000/1001");
    let (numerator, denominator) = match text.split_once('/') {
        Some((n, d)) => (n, d),
        None => (text, "1"),
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(numerator) || !digits(denominator) {
        return Err(invalid());
    }
    let numerator: u32 = numerator.parse().map_err(|_| invalid())?;
    let denominator: u32 = denominator.parse().map_err(|_| invalid())?;
    FrameRate::new(numerator, denominator)
        .map_err(|_| CliError::usage("--fps must be positive and no higher than 240 frames/s"))?;
    let divisor = gcd(numerator, denominator);
    Ok((numerator / divisor, denominator / divisor))
}

/// Parses `1500ms`, `12s`, or `2.5s` (at most millisecond precision) into milliseconds.
pub(crate) fn parse_time_ms(text: &str) -> Result<u64, CliError> {
    let invalid = || CliError::usage("times must look like 1500ms, 12s, or 2.5s");
    let milliseconds = if let Some(value) = text.strip_suffix("ms") {
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid());
        }
        value.parse::<u64>().map_err(|_| invalid())?
    } else if let Some(value) = text.strip_suffix('s') {
        let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
        if whole.is_empty()
            || fraction.len() > 3
            || !whole.bytes().all(|byte| byte.is_ascii_digit())
            || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(invalid());
        }
        let whole: u64 = whole.parse().map_err(|_| invalid())?;
        let fraction: u64 = format!("{fraction:0<3}").parse().map_err(|_| invalid())?;
        whole
            .checked_mul(1000)
            .and_then(|value| value.checked_add(fraction))
            .ok_or_else(invalid)?
    } else {
        return Err(invalid());
    };
    if milliseconds > MAX_TIME_MS {
        return Err(CliError::resource("time range exceeds 24 hours"));
    }
    Ok(milliseconds)
}

/// Validates the request (no filesystem access) and resolves the recipe.
pub(crate) fn resolve_recipe(request: &BakeArgs) -> Result<BakeRecipe, CliError> {
    if request.source.as_os_str().is_empty()
        || request.output.as_os_str().is_empty()
        || request
            .font
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty())
    {
        return Err(CliError::usage(
            "source, font, and output paths must not be empty",
        ));
    }
    let inferred = format_from_path(&request.output);
    if request.format.is_some() && inferred.is_some() && request.format != inferred {
        return Err(CliError::usage(
            "output format conflicts with the file extension",
        ));
    }
    let format = request.format.or(inferred).ok_or_else(|| {
        CliError::usage("specify --format when the output extension does not identify a format")
    })?;
    let grid_format = matches!(format, BakeFormat::AsciiClip | BakeFormat::Package);
    if grid_format && request.encoder.is_some() {
        return Err(CliError::usage(
            "--encoder is only valid with --format video",
        ));
    }
    if grid_format && request.height.is_some() {
        return Err(CliError::usage(
            "--height is only valid with --format video; clip rows follow the source aspect ratio",
        ));
    }
    match (format, &request.package_descriptor) {
        (BakeFormat::Package, None) => {
            return Err(CliError::usage(
                "--format package needs --package-descriptor with the package identity and license",
            ));
        }
        (BakeFormat::Package, Some(path)) if path.as_os_str().is_empty() => {
            return Err(CliError::usage("--package-descriptor must not be empty"));
        }
        (BakeFormat::AsciiClip | BakeFormat::Video, Some(_)) => {
            return Err(CliError::usage(
                "--package-descriptor is only valid with --format package",
            ));
        }
        _ => {}
    }
    let container_extension = match format {
        BakeFormat::Video => video_extension(&request.output),
        BakeFormat::AsciiClip | BakeFormat::Package => None,
    };
    let implied = container_extension.and_then(extension_encoder);
    if let (Some(requested), Some(implied)) = (request.encoder.as_deref(), implied)
        && !requested.eq_ignore_ascii_case(implied)
        && video_encoders().contains(&requested.to_ascii_lowercase().as_str())
    {
        return Err(CliError::usage(
            "--encoder conflicts with the output file extension",
        ));
    }
    let encoder = match format {
        BakeFormat::Video => request
            .encoder
            .clone()
            .or_else(|| implied.map(str::to_owned)),
        BakeFormat::AsciiClip | BakeFormat::Package => None,
    };
    let fps = parse_fps(&request.fps)?;
    let start_ms = parse_time_ms(&request.start)?;
    let duration_ms = parse_time_ms(&request.duration)?;
    if duration_ms == 0 {
        return Err(CliError::usage("--duration must be positive"));
    }
    let frames = u128::from(duration_ms) * u128::from(fps.0) / (u128::from(fps.1) * 1000);
    if frames == 0 {
        return Err(CliError::usage(
            "the time range is shorter than one frame at --fps",
        ));
    }
    if frames > u128::from(MAX_FRAMES) {
        return Err(CliError::resource(
            "the time range and frame rate exceed the bake frame limit",
        ));
    }
    if request
        .width
        .into_iter()
        .chain(request.height)
        .any(|dimension| dimension > MAX_DIMENSION)
    {
        return Err(CliError::resource(
            "bake dimensions exceed the supported maximum",
        ));
    }
    Ok(BakeRecipe {
        format,
        fps,
        start_ms,
        duration_ms,
        frames: u64::try_from(frames).unwrap_or(MAX_FRAMES),
        width: request.width,
        height: request.height,
        seed: request.seed.unwrap_or(0),
        seed_defaulted: request.seed.is_none(),
        encoder,
        container_extension,
        font_recorded: request.font.is_some(),
        event_replay: request.event_replay,
    })
}

/// Capability error carrying the recipe and the real encoder inventory.
fn encoder_capability_error(message: String, recipe: &Value) -> CliError {
    CliError::capability_detail(
        message,
        Some(json!({ "recipe": recipe, "supported_encoders": video_encoders() })),
    )
}

/// Resolves the container for a video recipe, or explains which encoders exist.
fn resolve_container(
    recipe: &BakeRecipe,
    recipe_json: &Value,
) -> Result<AnimatedContainer, CliError> {
    let supported = video_encoders().join(", ");
    let Some(name) = recipe.encoder.as_deref() else {
        let message = match recipe.container_extension {
            Some(extension) => format!(
                "no video encoder in this build writes .{extension} output; supported encoders: {supported}"
            ),
            None => {
                format!("specify --encoder or a .gif/.apng output; supported encoders: {supported}")
            }
        };
        return Err(encoder_capability_error(message, recipe_json));
    };
    let container = container_for(&name.to_ascii_lowercase()).ok_or_else(|| {
        encoder_capability_error(
            format!(
                "video encoder \"{}\" is not included in this build; supported encoders: {supported}",
                crate::diagnostic::strip_terminal_controls(name)
            ),
            recipe_json,
        )
    })?;
    if let Some(extension) = recipe.container_extension
        && extension_encoder(extension).is_none()
    {
        return Err(encoder_capability_error(
            format!(
                "the {name} encoder cannot write .{extension} output; use a .{} file",
                if container == AnimatedContainer::Gif {
                    "gif"
                } else {
                    "apng"
                }
            ),
            recipe_json,
        ));
    }
    let mode = container.mode();
    video_encoder_capabilities()
        .check_frame_rate(mode.container, recipe.fps.0, recipe.fps.1)
        .map_err(|error| encoder_capability_error(error.to_string(), recipe_json))?;
    Ok(container)
}

fn check_output(request: &BakeArgs) -> Result<(), CliError> {
    match fs::symlink_metadata(&request.output) {
        Ok(metadata) if metadata.is_dir() => Err(CliError::io("output path is a directory")),
        Ok(_) if !request.overwrite => Err(CliError::usage(
            "output already exists; use --overwrite to replace it",
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            Err(CliError::permission("cannot inspect output path"))
        }
        Err(_) => Err(CliError::io("cannot inspect output path")),
    }
}

/// The decoded source: one still, or a composed animation sampled on its own timeline.
pub(crate) enum BakeSource {
    Still(DecodedFrame),
    Animation(Animation),
}

impl BakeSource {
    pub(crate) fn frame_count(&self) -> usize {
        match self {
            Self::Still(_) => 1,
            Self::Animation(animation) => animation.frames().len(),
        }
    }

    /// Index of the source frame shown at `elapsed` (looping per the source's play count).
    fn index_at(&self, elapsed: Duration) -> usize {
        match self {
            Self::Still(_) => 0,
            Self::Animation(animation) => {
                let shown = animation.frame_at(elapsed);
                animation
                    .frames()
                    .iter()
                    .position(|frame| std::ptr::eq(frame, shown))
                    .unwrap_or(0)
            }
        }
    }

    /// How long source frame `index` is shown (`None` for a still).
    pub(crate) fn duration(&self, index: usize) -> Option<Duration> {
        match self {
            Self::Still(_) => None,
            Self::Animation(animation) => Some(animation.frames()[index].duration()),
        }
    }

    pub(crate) fn image(&self, index: usize) -> &DecodedFrame {
        match self {
            Self::Still(image) => image,
            Self::Animation(animation) => animation.frames()[index].image(),
        }
    }
}

/// Reads the whole source once (bounded) so its digest and decode see the same bytes.
pub(crate) fn read_source(
    path: &Path,
    limit: u64,
    cancellation: &CancellationToken,
) -> Result<Vec<u8>, CliError> {
    let (file, _) = open_regular_input_file(path, cancellation).map_err(crate::image_open_error)?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| match error.kind() {
            io::ErrorKind::PermissionDenied => CliError::permission("cannot access image input"),
            _ => CliError::io("cannot read image input"),
        })?;
    if bytes.len() as u64 > limit {
        return Err(CliError::resource(
            "image conversion exceeds configured resource limits",
        ));
    }
    Ok(bytes)
}

pub(crate) fn decode_source(
    bytes: &[u8],
    limits: &DecodeLimits,
    cancellation: &CancellationToken,
) -> Result<BakeSource, CliError> {
    if bytes.starts_with(b"GIF8") {
        return decode_animation(&mut Cursor::new(bytes), limits, cancellation)
            .map(BakeSource::Animation)
            .map_err(crate::core_error);
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        match decode_animation(&mut Cursor::new(bytes), limits, cancellation) {
            Ok(animation) => return Ok(BakeSource::Animation(animation)),
            // A PNG without an animation control chunk is an ordinary still.
            Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat)) => {}
            Err(error) => return Err(crate::core_error(error)),
        }
    }
    decode_image(&mut Cursor::new(bytes), limits, cancellation)
        .map(BakeSource::Still)
        .map_err(crate::core_error)
}

fn core_of(error: DensityConversionError) -> Error {
    match error {
        DensityConversionError::Core(error)
        | DensityConversionError::ColorNormalization(ColorNormalizationError::Raster(error)) => {
            error
        }
        DensityConversionError::ColorNormalization(ColorNormalizationError::UnsupportedColor(
            _,
        )) => Error::Unsupported(UnsupportedReason::ColorDescription),
        DensityConversionError::ColorNormalization(ColorNormalizationError::InvalidSample(_)) => {
            Error::Malformed(MalformedReason::InvalidEncodedData)
        }
        DensityConversionError::ColorFit(_) => {
            Error::Malformed(MalformedReason::InvalidConfiguration)
        }
    }
}

/// Converted cells of one source frame, reused while the timeline stays on it.
struct Converted {
    source_index: usize,
    size: GridSize,
    cells: Vec<AsciiCell>,
}

/// The recipe's frames, converted on demand in index order.
struct BakeSequence<'a> {
    source: &'a BakeSource,
    glyphs: &'a GlyphTable,
    columns: NonZeroU32,
    budget: Budget,
    resources: &'a NormalizedRasterResources,
    fps: (u32, u32),
    start_ms: u64,
    frames: u64,
    grid: (u32, u32),
    cached: Option<Converted>,
}

impl<'a> BakeSequence<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        source: &'a BakeSource,
        glyphs: &'a GlyphTable,
        columns: NonZeroU32,
        budget: Budget,
        resources: &'a NormalizedRasterResources,
        recipe: &BakeRecipe,
        cancellation: &CancellationToken,
    ) -> Result<Self, CliError> {
        let mut sequence = Self {
            source,
            glyphs,
            columns,
            budget,
            resources,
            fps: recipe.fps,
            start_ms: recipe.start_ms,
            frames: recipe.frames,
            grid: (0, 0),
            cached: None,
        };
        // Converting the first shown frame fixes the grid and surfaces conversion errors with
        // their precise CLI category before any staging file exists.
        let first = sequence.source.index_at(sequence.elapsed(0));
        let converted = sequence
            .convert(first, cancellation)
            .map_err(density_error)?;
        sequence.grid = (converted.size.columns(), converted.size.rows());
        sequence.cached = Some(converted);
        Ok(sequence)
    }

    /// Exact presentation time of frame `index`: `start + index * den / num` seconds.
    fn elapsed(&self, index: u64) -> Duration {
        let nanos = u128::from(self.start_ms) * 1_000_000
            + u128::from(index) * u128::from(self.fps.1) * 1_000_000_000 / u128::from(self.fps.0);
        Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
    }

    fn convert(
        &self,
        source_index: usize,
        cancellation: &CancellationToken,
    ) -> Result<Converted, DensityConversionError> {
        let frame = convert::monochrome_density(
            self.source.image(source_index).view(),
            self.glyphs,
            self.columns,
            &self.budget,
            self.resources,
            cancellation,
        )?
        .into_frame();
        let (size, _, cells) = frame.into_parts();
        Ok(Converted {
            source_index,
            size,
            cells,
        })
    }
}

impl AsciiFrameSequence for BakeSequence<'_> {
    fn frame_count(&self) -> u64 {
        self.frames
    }

    fn grid(&self) -> (u32, u32) {
        self.grid
    }

    fn frame(&mut self, index: u64, cancel: &CancellationToken) -> Result<AsciiFrame, Error> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let elapsed = self.elapsed(index);
        let source_index = self.source.index_at(elapsed);
        if self
            .cached
            .as_ref()
            .is_none_or(|cached| cached.source_index != source_index)
        {
            self.cached = Some(self.convert(source_index, cancel).map_err(core_of)?);
        }
        let cached = self.cached.as_ref().expect("converted above");
        let next = self.elapsed(index + 1);
        let metadata = FrameMetadata::new(
            ascii_core::GlyphTableId::new(*self.glyphs.fingerprint()),
            index,
            0,
            i64::try_from(elapsed.as_micros()).unwrap_or(i64::MAX),
            u64::try_from((next - elapsed).as_micros()).unwrap_or(u64::MAX),
        );
        AsciiFrame::try_new(
            cached.size,
            metadata,
            cached.cells.clone(),
            u32::try_from(self.glyphs.glyphs().len()).unwrap_or(u32::MAX),
            &self.budget,
            cancel,
        )
    }
}

/// Builds the bake glyph table from `--font` or, without it, from the built-in face.
///
/// A local font goes through the same regular-file, size and parser checks as every other
/// command; only its digest and size are reported, never its path. The built-in face needs no
/// input and gives the same table on every host. The returned JSON is the font provenance.
fn load_bake_font(
    path: Option<&Path>,
    repertoire: &GlyphRepertoire,
    geometry: &GlyphConfig,
    budget: &Budget,
    cancellation: &CancellationToken,
) -> Result<(GlyphTable, Value), CliError> {
    let Some(path) = path else {
        let glyphs = build_builtin_glyph_table(repertoire, geometry, budget, cancellation)
            .map_err(|error| font_error(FontLoadError::Engine(error)))?;
        let provenance = json!({
            "source": "builtin",
            "face": BUILTIN_MONO_FACE,
            "design_version": BUILTIN_MONO_DESIGN_VERSION,
            "license": BUILTIN_MONO_LICENSE,
            "redistributable": true,
            "glyph_table_sha256": hex(glyphs.fingerprint()),
        });
        return Ok((glyphs, provenance));
    };
    let bytes = read_font_bytes(path, budget, cancellation).map_err(font_error)?;
    let glyphs = build_glyph_table(&bytes, repertoire, geometry, budget, cancellation)
        .map_err(|error| font_error(FontLoadError::Engine(error)))?;
    let provenance = json!({
        "source": "local-file",
        "file_sha256": hex(&Sha256::digest(&bytes)),
        "file_bytes": bytes.len(),
        "redistributable": Value::Null,
        "glyph_table_sha256": hex(glyphs.fingerprint()),
    });
    Ok((glyphs, provenance))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Context the CLI dispatcher passes in.
pub(crate) struct Context<'a> {
    pub json: bool,
    pub quiet: bool,
    pub offline: bool,
    pub config: Option<&'a Path>,
}

pub(crate) fn run(
    request: &BakeArgs,
    context: Context<'_>,
    cancellation: &Arc<CancellationToken>,
    stdout: &mut impl Write,
) -> Result<(), ExecutionError> {
    let recipe = resolve_recipe(request)?;
    check_output(request)?;
    crate::reject_unsupported_globals(context.offline, context.config, "bake")?;
    if cancellation.is_cancelled() {
        return Err(CliError::cancelled("bake was cancelled").into());
    }
    let recipe_json = recipe.to_json();
    let container = match recipe.format {
        BakeFormat::Video => Some(resolve_container(&recipe, &recipe_json)?),
        BakeFormat::AsciiClip | BakeFormat::Package => None,
    };
    if recipe.event_replay == EventReplay::Recorded {
        return Err(CliError::capability_detail(
            "recorded event replay needs a scene with an event log; image sources have none"
                .to_owned(),
            Some(json!({ "recipe": recipe_json })),
        )
        .into());
    }
    // The package identity and license files are checked before any frame is baked.
    let descriptor = request
        .package_descriptor
        .as_deref()
        .map(|path| crate::bake_package::resolve_descriptor(path, cancellation))
        .transpose()?;

    let budget = conversion_budget(Color::Mono, Matcher::Density, Format::Png);
    let resources = NormalizedRasterResources::new(budget.max_raster_bytes());
    let repertoire = GlyphRepertoire::new(BAKE_REPERTOIRE)
        .map_err(|_| CliError::validation("bake repertoire is invalid"))?;
    let geometry = GlyphConfig::new(8.0, 8, 12, 9)
        .map_err(|_| CliError::validation("configured font geometry is invalid"))?;
    let (glyphs, font) = load_bake_font(
        request.font.as_deref(),
        &repertoire,
        &geometry,
        &budget,
        cancellation,
    )?;

    let source_bytes = read_source(&request.source, budget.max_raster_bytes(), cancellation)?;
    let source_sha256: [u8; 32] = Sha256::digest(&source_bytes).into();
    let limits = DecodeLimits::new(
        budget,
        DecodeResources::new(1, MAX_SOURCE_DECODE_BYTES),
        16_384,
        16_384,
        budget.max_raster_bytes(),
        budget.max_frame_bytes(),
    );
    let source = decode_source(&source_bytes, &limits, cancellation)?;
    drop(source_bytes);

    let columns = match (recipe.format, recipe.width) {
        (BakeFormat::AsciiClip | BakeFormat::Package, Some(columns)) => columns,
        (BakeFormat::Video, Some(pixels)) => (pixels / glyphs.cell_width()).max(1),
        (_, None) => DEFAULT_COLUMNS,
    };
    let columns =
        NonZeroU32::new(columns).ok_or_else(|| CliError::validation("columns must be positive"))?;
    let sequence = BakeSequence::new(
        &source,
        &glyphs,
        columns,
        budget,
        &resources,
        &recipe,
        cancellation,
    )?;
    let grid = sequence.grid;
    let canvas = match (recipe.width, recipe.height) {
        (None, None) => None,
        (width, height) => Some((
            width.unwrap_or(grid.0 * glyphs.cell_width()),
            height.unwrap_or(grid.1 * glyphs.cell_height()),
        )),
    };
    let algorithm = format!(
        "density mono white-on-black, repertoire \"{BAKE_REPERTOIRE}\", {} columns, {} source frame(s) sampled at start {} ms + i * {}/{} s",
        columns,
        source.frame_count(),
        recipe.start_ms,
        recipe.fps.1,
        recipe.fps.0
    );
    let mut digest = Sha256::new();
    digest.update(b"asciiwall-bake-recipe-v1\0");
    digest.update(source_sha256);
    digest.update(recipe_json.to_string().as_bytes());
    digest.update(algorithm.as_bytes());
    let spec = SequenceExportSpec {
        frame_rate: recipe.fps,
        source_digest: digest.finalize().into(),
        algorithm,
        limitations: warnings(recipe.format)
            .into_iter()
            .map(str::to_owned)
            .chain(std::iter::once("Audio is absent.".to_owned()))
            .collect(),
    };

    #[cfg(windows)]
    let committer = export::CliCommitter::new(None);
    #[cfg(not(windows))]
    let committer = export::CliCommitter::new();
    let mut packaged = None;
    let receipt = match (container, descriptor) {
        (None, Some(descriptor)) => {
            let baked = crate::bake_package::publish(
                &descriptor,
                &request.output,
                request.overwrite,
                cancellation,
                |clip_path| {
                    let producer = ClipExportProducer::new(
                        sequence,
                        &glyphs,
                        spec,
                        Arc::clone(cancellation),
                        CLIP_WORKING_BYTES,
                    );
                    export::run_export(&producer, &committer, clip_path, false, cancellation)
                        .map_err(export::failure_error)
                },
            )?;
            let receipt = baked.receipt.clone();
            packaged = Some(baked);
            Ok(receipt)
        }
        (None, None) => {
            let producer = ClipExportProducer::new(
                sequence,
                &glyphs,
                spec,
                Arc::clone(cancellation),
                CLIP_WORKING_BYTES,
            );
            export::run_export(
                &producer,
                &committer,
                &request.output,
                request.overwrite,
                cancellation,
            )
        }
        (Some(container), _) => {
            let producer = VideoExportProducer::new(
                sequence,
                &glyphs,
                container,
                spec,
                canvas,
                budget,
                VIDEO_MEMORY_LIMIT,
            );
            export::run_export(
                &producer,
                &committer,
                &request.output,
                request.overwrite,
                cancellation,
            )
        }
    }
    .map_err(export::failure_error)?;

    if context.json {
        let mut result = json!({
            "recipe": recipe_json,
            "source_sha256": hex(&source_sha256),
            "grid": { "columns": grid.0, "rows": grid.1 },
            "frames": recipe.frames,
            "receipt": export::receipt_json(&receipt),
            "font": font,
        });
        if let Some(baked) = &packaged {
            // The clip was validated and committed to private staging, then packed: its
            // receipt names its path inside the package.
            let mut clip = export::receipt_json(&baked.clip);
            clip["outcome"] = json!("packaged");
            clip["path"] = json!(crate::bake_package::CLIP_PATH);
            result["clip_receipt"] = clip;
            result["package"] =
                serde_json::from_str(&baked.digest.to_json()).unwrap_or(Value::Null);
            result["resource_isolation"] = json!(baked.isolation);
        }
        crate::write_success_status(
            stdout,
            &json!({
                "schema_version": 1,
                "command": "bake",
                "status": "ok",
                "result": result,
            }),
        )
        .map_err(ExecutionError::SuccessStatus)?;
    } else if !context.quiet {
        let _ = writeln!(
            io::stderr().lock(),
            "bake complete ({} frames, {} columns, {} rows)",
            recipe.frames,
            grid.0,
            grid.1
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fps_is_reduced_and_bounded() {
        assert_eq!(parse_fps("30").unwrap(), (30, 1));
        assert_eq!(parse_fps("60000/2002").unwrap(), (30000, 1001));
        for bad in ["0", "30/0", "-1", "30.5", "241", "a/b", "", "1/"] {
            assert!(parse_fps(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn times_parse_with_millisecond_precision() {
        assert_eq!(parse_time_ms("12s").unwrap(), 12_000);
        assert_eq!(parse_time_ms("2.5s").unwrap(), 2_500);
        assert_eq!(parse_time_ms("1500ms").unwrap(), 1_500);
        for bad in ["12", "s", ".5s", "1.2345s", "-1s", "1m"] {
            assert!(parse_time_ms(bad).is_err(), "{bad}");
        }
    }
}
