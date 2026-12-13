//! Shared-engine editor preview: settings-to-engine resolution, debounced generation-aware
//! scheduling with cancellation, and labelled responsive approximation.
//!
//! The preview never has its own conversion code. [`render_preview`] resolves a
//! [`ConversionPlan`] from the shared effective settings, plans its quality through
//! [`ascii_render::RenderPlan::preview`] (the same planner the wallpaper uses), and converts with
//! `ascii_convert`'s production density or structural matcher and the caller's measured glyph
//! table. A responsive preview may reduce the grid or frame rate; that is always reported in
//! [`PreviewFrame::approximation_label`], and [`PreviewFidelity::FullQualityStill`] renders the
//! saved grid exactly.
//!
//! [`PreviewScheduler`] owns preview generations only. It cannot reach the desktop assignment or
//! the saved draft, so a slider storm, cancellation or failure never changes the wallpaper.

use std::fmt;
use std::sync::{Arc, Weak};
use std::time::Duration;

use ascii_config::{EffectiveSettings, SettingValue, parse_rgba8};
use ascii_convert::{
    ConversionSettings, CropRect, DensityConversion, DensityConversionError, DitherMode,
    EncodedSrgb, ErrorDiffusionKernel, FitMode, FitTransform, GlyphTable, GridSizing, LinearRgb,
    NormalizedRasterResources, OrderedPattern, PatchDimensions, QualityPatches, SamplingFilter,
    SamplingIdentity, SamplingOptions, convert_density_detailed, convert_structural, decode_srgb,
    preflight_sampling,
};
use ascii_core::{
    AsciiFrame, Budget, CancellationToken, ColorDescription, Error, FrameMetadata, Generation,
    GlyphTableId, GridSize, MalformedReason, RasterFrameView,
};
use ascii_render::{
    FrameRate, PreviewMode, ReducedPreviewLimits, RenderPlan, RenderQuality, VisualSettings,
};

/// Cell budget for a responsive preview when the caller does not supply one.
pub const DEFAULT_PREVIEW_MAX_CELLS: u64 = 16_384;

/// Retained luminance patch edge used by the developer inspector.
const INSPECTOR_PATCH_EDGE: u32 = 4;

/// Preview pacing and debounce policy, independent of the desktop assignment's frame budget.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PreviewPolicy {
    debounce: Duration,
    auto_update: bool,
    fps: u32,
    max_cells: u64,
}

impl PreviewPolicy {
    /// Validates a policy. `fps` must be 1..=60 and `max_cells` nonzero.
    pub fn new(
        debounce: Duration,
        auto_update: bool,
        fps: u32,
        max_cells: u64,
    ) -> Result<Self, PreviewError> {
        if !(1..=60).contains(&fps) {
            return Err(PreviewError::InvalidSetting("ui.preview-fps"));
        }
        if max_cells == 0 || debounce > Duration::from_secs(1) {
            return Err(PreviewError::InvalidSetting("ui.preview-debounce-ms"));
        }
        Ok(Self {
            debounce,
            auto_update,
            fps,
            max_cells,
        })
    }

    /// Reads `ui.preview-debounce-ms`, `ui.preview-auto-update` and `ui.preview-fps` from the
    /// shared effective snapshot. `playback.fps` (the desktop budget) is deliberately not read.
    pub fn from_effective(settings: &EffectiveSettings) -> Result<Self, PreviewError> {
        let debounce = integer(settings, "ui.preview-debounce-ms")?;
        let auto_update = boolean(settings, "ui.preview-auto-update")?;
        let fps = integer(settings, "ui.preview-fps")?;
        Self::new(
            Duration::from_millis(
                u64::try_from(debounce)
                    .map_err(|_| PreviewError::InvalidSetting("ui.preview-debounce-ms"))?,
            ),
            auto_update,
            u32::try_from(fps).map_err(|_| PreviewError::InvalidSetting("ui.preview-fps"))?,
            DEFAULT_PREVIEW_MAX_CELLS,
        )
    }

    /// Replaces the responsive cell budget.
    pub fn with_max_cells(self, max_cells: u64) -> Result<Self, PreviewError> {
        Self::new(self.debounce, self.auto_update, self.fps, max_cells)
    }

    #[must_use]
    pub const fn debounce(&self) -> Duration {
        self.debounce
    }

    #[must_use]
    pub const fn auto_update(&self) -> bool {
        self.auto_update
    }

    #[must_use]
    pub const fn fps(&self) -> u32 {
        self.fps
    }

    #[must_use]
    pub const fn max_cells(&self) -> u64 {
        self.max_cells
    }

    fn reduced_limits(&self) -> Result<ReducedPreviewLimits, PreviewError> {
        let fps = FrameRate::hz(self.fps).map_err(PreviewError::Engine)?;
        ReducedPreviewLimits::new(self.max_cells, fps).map_err(PreviewError::Engine)
    }
}

/// Glyph matcher selected by `conversion.matcher`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Matcher {
    Density,
    Structural,
}

/// The exact engine inputs resolved from the shared effective settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConversionPlan {
    pub matcher: Matcher,
    pub columns: u32,
    pub foreground: LinearRgb,
    pub background: LinearRgb,
    pub fit: FitMode,
    pub filter: SamplingFilter,
    pub dither: DitherMode,
    pub seed: u32,
    /// Desktop frame-rate request (`playback.fps`), used only to disclose preview pacing.
    pub desktop_fps: u32,
}

impl ConversionPlan {
    /// Resolves engine inputs from the effective (not requested) values.
    ///
    /// `conversion.sample=bilinear` has no matching engine filter yet and is reported as
    /// [`PreviewError::Unsupported`] instead of being silently approximated.
    pub fn from_effective(settings: &EffectiveSettings) -> Result<Self, PreviewError> {
        let matcher = match text(settings, "conversion.matcher")?.as_str() {
            "density" => Matcher::Density,
            "structural" => Matcher::Structural,
            _ => return Err(PreviewError::InvalidSetting("conversion.matcher")),
        };
        let columns = u32::try_from(integer(settings, "grid.columns")?)
            .map_err(|_| PreviewError::InvalidSetting("grid.columns"))?;
        let foreground = color(settings, "color.foreground")?;
        let background = color(settings, "color.background")?;
        let fit = match text(settings, "grid.fit")?.as_str() {
            "contain" => FitMode::Contain,
            "cover" => FitMode::Cover,
            "stretch" => FitMode::CustomCrop(
                CropRect::new(0.0, 0.0, 1.0, 1.0).map_err(PreviewError::Engine)?,
            ),
            _ => return Err(PreviewError::InvalidSetting("grid.fit")),
        };
        let filter = match text(settings, "conversion.sample")?.as_str() {
            "area" => SamplingFilter::Box,
            "bilinear" => {
                return Err(PreviewError::Unsupported {
                    key: "conversion.sample",
                    reason: "the conversion engine has no bilinear cell filter",
                });
            }
            _ => return Err(PreviewError::InvalidSetting("conversion.sample")),
        };
        let seed = u32::try_from(integer(settings, "scene.seed")?)
            .map_err(|_| PreviewError::InvalidSetting("scene.seed"))?;
        let dither = match text(settings, "conversion.dither")?.as_str() {
            "none" => DitherMode::Off,
            "ordered" => DitherMode::Ordered {
                pattern: OrderedPattern::Bayer8,
                seed: u64::from(seed),
            },
            "error-diffusion" => DitherMode::ErrorDiffusion {
                kernel: ErrorDiffusionKernel::FloydSteinberg,
            },
            _ => return Err(PreviewError::InvalidSetting("conversion.dither")),
        };
        let desktop_fps = u32::try_from(integer(settings, "playback.fps")?)
            .map_err(|_| PreviewError::InvalidSetting("playback.fps"))?;
        Ok(Self {
            matcher,
            columns,
            foreground,
            background,
            fit,
            filter,
            dither,
            seed,
            desktop_fps,
        })
    }

    /// Stable fingerprint of every field that changes converted cells.
    #[must_use]
    pub fn fingerprint(&self) -> [u8; 32] {
        let mut bytes = Vec::with_capacity(128);
        bytes.push(match self.matcher {
            Matcher::Density => 0,
            Matcher::Structural => 1,
        });
        bytes.extend_from_slice(&self.columns.to_le_bytes());
        for value in [
            self.foreground.red(),
            self.foreground.green(),
            self.foreground.blue(),
            self.background.red(),
            self.background.green(),
            self.background.blue(),
        ] {
            bytes.extend_from_slice(&value.to_bits().to_le_bytes());
        }
        match self.fit {
            FitMode::Contain => bytes.push(0),
            FitMode::Cover => bytes.push(1),
            FitMode::CustomCrop(crop) => {
                bytes.push(2);
                for value in [crop.left(), crop.top(), crop.right(), crop.bottom()] {
                    bytes.extend_from_slice(&value.to_bits().to_le_bytes());
                }
            }
        }
        bytes.push(match self.filter {
            SamplingFilter::Box => 0,
            SamplingFilter::Nearest => 1,
        });
        bytes.extend_from_slice(self.dither.cache_identity().as_bytes());
        bytes.extend_from_slice(&self.seed.to_le_bytes());
        fnv_256(&bytes)
    }
}

/// Deterministic 256-bit FNV-1a fold; used only as a local cache/disclosure identity.
fn fnv_256(bytes: &[u8]) -> [u8; 32] {
    let mut output = [0_u8; 32];
    for lane in 0..4_u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325 ^ lane;
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let start = usize::try_from(lane).unwrap_or(0) * 8;
        output[start..start + 8].copy_from_slice(&hash.to_le_bytes());
    }
    output
}

fn resolved<'a>(
    settings: &'a EffectiveSettings,
    key: &'static str,
) -> Result<&'a SettingValue, PreviewError> {
    settings
        .get_str(key)
        .map(ascii_config::ResolvedValue::effective)
        .ok_or(PreviewError::InvalidSetting(key))
}

fn integer(settings: &EffectiveSettings, key: &'static str) -> Result<i64, PreviewError> {
    match resolved(settings, key)? {
        SettingValue::Integer(value) => Ok(*value),
        _ => Err(PreviewError::InvalidSetting(key)),
    }
}

fn boolean(settings: &EffectiveSettings, key: &'static str) -> Result<bool, PreviewError> {
    match resolved(settings, key)? {
        SettingValue::Boolean(value) => Ok(*value),
        _ => Err(PreviewError::InvalidSetting(key)),
    }
}

fn text(settings: &EffectiveSettings, key: &'static str) -> Result<String, PreviewError> {
    match resolved(settings, key)? {
        SettingValue::Text(value) => Ok(value.to_string()),
        _ => Err(PreviewError::InvalidSetting(key)),
    }
}

fn color(settings: &EffectiveSettings, key: &'static str) -> Result<LinearRgb, PreviewError> {
    let rgba = parse_rgba8(&text(settings, key)?).map_err(|_| PreviewError::InvalidSetting(key))?;
    let encoded = EncodedSrgb::new(
        f64::from(rgba.red) / 255.0,
        f64::from(rgba.green) / 255.0,
        f64::from(rgba.blue) / 255.0,
    )
    .map_err(|_| PreviewError::InvalidSetting(key))?;
    Ok(decode_srgb(encoded))
}

/// Scene time shared by wallpaper and preview: a fixed step index and presentation time.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct SceneTime {
    pub step_index: u64,
    pub pts_us: i64,
}

/// What a preview job renders.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewFidelity {
    /// Responsive: may reduce grid/FPS within the policy budget, always disclosed.
    Responsive,
    /// The saved grid exactly, as the wallpaper would render the same frame.
    FullQualityStill,
}

/// Preview failure categories shown to the user.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewError {
    /// The job was superseded or cancelled; never shown as a failure.
    Cancelled,
    /// A setting needed by the preview is missing or malformed.
    InvalidSetting(&'static str),
    /// A valid setting has no engine implementation yet.
    Unsupported {
        key: &'static str,
        reason: &'static str,
    },
    /// The source raster's color encoding could not be normalized.
    UnsupportedSourceColor,
    /// The shared engine rejected the input or exceeded a budget.
    Engine(Error),
}

impl fmt::Display for PreviewError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("preview superseded"),
            Self::InvalidSetting(key) => write!(formatter, "setting {key} is invalid for preview"),
            Self::Unsupported { key, reason } => {
                write!(formatter, "setting {key} is not supported: {reason}")
            }
            Self::UnsupportedSourceColor => {
                formatter.write_str("the source color encoding is not supported")
            }
            Self::Engine(error) => write!(formatter, "preview conversion failed: {error}"),
        }
    }
}

impl std::error::Error for PreviewError {}

impl From<Error> for PreviewError {
    fn from(error: Error) -> Self {
        if error == Error::Cancelled {
            Self::Cancelled
        } else {
            Self::Engine(error)
        }
    }
}

impl From<DensityConversionError> for PreviewError {
    fn from(error: DensityConversionError) -> Self {
        match error {
            DensityConversionError::Core(error) => Self::from(error),
            DensityConversionError::ColorNormalization(_) => Self::UnsupportedSourceColor,
            DensityConversionError::ColorFit(_) => Self::Unsupported {
                key: "color.mode",
                reason: "palette fitting failed for this source",
            },
        }
    }
}

/// The geometry, color space, seed and time a frame was produced with. Two frames are an honest
/// algorithm comparison only when their bases are equal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ComparisonBasis {
    pub source_dimensions: (u32, u32),
    pub color: ColorDescription,
    pub fit: FitMode,
    pub filter: SamplingFilter,
    pub grid: GridSize,
    pub seed: u32,
    pub time: SceneTime,
    pub sampling_identity: SamplingIdentity,
}

/// Engine output retained for the canvas and inspector.
pub(crate) enum PreviewCells {
    Density(Box<DensityConversion>),
    Structural(AsciiFrame),
}

/// One rendered preview frame. `Debug` deliberately omits cells and retained luminance patches
/// so diagnostics never contain source-derived pixel payloads.
pub struct PreviewFrame {
    pub(crate) generation: Generation,
    pub(crate) fidelity: PreviewFidelity,
    pub(crate) matcher: Matcher,
    pub(crate) dither: DitherMode,
    pub(crate) foreground: LinearRgb,
    pub(crate) background: LinearRgb,
    pub(crate) cells: PreviewCells,
    pub(crate) transform: FitTransform,
    pub(crate) basis: ComparisonBasis,
    pub(crate) quality: RenderQuality,
    pub(crate) saved_grid: GridSize,
    pub(crate) saved_fps: u32,
    pub(crate) effective_fps: u32,
    pub(crate) glyph_table_id: GlyphTableId,
}

impl fmt::Debug for PreviewFrame {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreviewFrame")
            .field("generation", &self.generation.value())
            .field("fidelity", &self.fidelity)
            .field("matcher", &self.matcher)
            .field("grid", &self.frame().size())
            .field("saved_grid", &self.saved_grid)
            .field("quality", &self.quality)
            .finish_non_exhaustive()
    }
}

impl PreviewFrame {
    #[must_use]
    pub const fn generation(&self) -> Generation {
        self.generation
    }

    #[must_use]
    pub const fn fidelity(&self) -> PreviewFidelity {
        self.fidelity
    }

    #[must_use]
    pub const fn matcher(&self) -> Matcher {
        self.matcher
    }

    /// Converted cells, identical to what the shared engine produces for the effective grid.
    #[must_use]
    pub const fn frame(&self) -> &AsciiFrame {
        match &self.cells {
            PreviewCells::Density(conversion) => conversion.frame(),
            PreviewCells::Structural(frame) => frame,
        }
    }

    /// Retained per-cell luminance patches (density matcher with the inspector enabled).
    #[must_use]
    pub const fn patches(&self) -> Option<&QualityPatches> {
        match &self.cells {
            PreviewCells::Density(conversion) => conversion.patches(),
            PreviewCells::Structural(_) => None,
        }
    }

    /// Exact source/display mapping used to sample this frame (for original/ASCII overlays and
    /// local pointer mapping).
    #[must_use]
    pub const fn transform(&self) -> FitTransform {
        self.transform
    }

    #[must_use]
    pub const fn basis(&self) -> &ComparisonBasis {
        &self.basis
    }

    #[must_use]
    pub const fn quality(&self) -> RenderQuality {
        self.quality
    }

    #[must_use]
    pub const fn saved_grid(&self) -> GridSize {
        self.saved_grid
    }

    #[must_use]
    pub const fn effective_grid(&self) -> GridSize {
        self.frame().size()
    }

    /// Whether this frame deviates from the wallpaper's grid or frame rate.
    #[must_use]
    pub const fn is_approximation(&self) -> bool {
        matches!(self.quality, RenderQuality::Reduced)
    }

    /// User-visible label for a deliberate approximation, `None` at full quality.
    #[must_use]
    pub fn approximation_label(&self) -> Option<String> {
        if !self.is_approximation() {
            return None;
        }
        let saved = self.saved_grid;
        let effective = self.effective_grid();
        let mut parts = Vec::new();
        if saved != effective {
            parts.push(format!(
                "{}x{} grid instead of {}x{}",
                effective.columns(),
                effective.rows(),
                saved.columns(),
                saved.rows()
            ));
        }
        if self.effective_fps < self.saved_fps {
            parts.push(format!(
                "{} fps instead of {} fps",
                self.effective_fps, self.saved_fps
            ));
        }
        Some(format!(
            "Reduced preview: {}. Request a full-quality still to see exact output.",
            parts.join(", ")
        ))
    }
}

/// Everything one preview render needs. The glyph table and raster are borrowed from the caller,
/// which measured/decoded them with the same code paths the desktop uses.
#[derive(Clone, Copy)]
pub struct PreviewRequest<'a> {
    pub raster: RasterFrameView<'a>,
    pub glyphs: &'a GlyphTable,
    pub plan: ConversionPlan,
    pub time: SceneTime,
    pub policy: PreviewPolicy,
    /// Retain per-cell luminance patches for the developer inspector.
    pub inspector: bool,
}

/// Renders one preview job through the shared engine.
pub fn render_preview(
    request: &PreviewRequest<'_>,
    job: &PreviewJob,
    budget: &Budget,
    resources: &NormalizedRasterResources,
) -> Result<PreviewFrame, PreviewError> {
    render_with_matcher(request, job, request.plan.matcher, budget, resources)
}

pub(crate) fn render_with_matcher(
    request: &PreviewRequest<'_>,
    job: &PreviewJob,
    matcher: Matcher,
    budget: &Budget,
    resources: &NormalizedRasterResources,
) -> Result<PreviewFrame, PreviewError> {
    let cancellation = job.cancellation();
    if cancellation.is_cancelled() {
        return Err(PreviewError::Cancelled);
    }
    let glyphs = request.glyphs;
    let plan = request.plan;
    let saved_grid = GridSizing::columns(plan.columns).resolve(
        request.raster.width(),
        request.raster.height(),
        glyphs.cell_width(),
        glyphs.cell_height(),
    )?;
    let saved_fps = FrameRate::hz(plan.desktop_fps)?;
    let visual = VisualSettings::new(
        saved_grid,
        plan.seed,
        *glyphs.fingerprint(),
        plan.fingerprint(),
        saved_fps,
    )?;
    let mode = match job.fidelity {
        PreviewFidelity::Responsive => PreviewMode::Responsive(request.policy.reduced_limits()?),
        PreviewFidelity::FullQualityStill => PreviewMode::Final,
    };
    let render_plan = RenderPlan::preview(&visual, mode);
    let effective = render_plan.effective();
    let disclosure = render_plan
        .disclosure()
        .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
    let sizing = GridSizing::columns(effective.grid().columns());

    let patch = if request.inspector && matcher == Matcher::Density {
        Some(PatchDimensions::new(
            INSPECTOR_PATCH_EDGE,
            INSPECTOR_PATCH_EDGE,
        )?)
    } else {
        None
    };
    let sampling = SamplingOptions::new(plan.fit, plan.filter, patch);
    let metadata = FrameMetadata::new(
        GlyphTableId::new(*glyphs.fingerprint()),
        request.time.step_index,
        job.generation.value(),
        request.time.pts_us,
        0,
    );
    let settings = ConversionSettings::new(
        sizing,
        metadata,
        cancellation,
        plan.foreground,
        plan.background,
    )?
    .with_sampling(sampling);
    // The comparison identity excludes inspector-only patch retention, which does not change
    // geometry or cells.
    let preflight = preflight_sampling(
        request.raster,
        glyphs,
        &settings.with_sampling(SamplingOptions::new(plan.fit, plan.filter, None)),
        budget,
    )?;

    let cells = match matcher {
        Matcher::Density => PreviewCells::Density(Box::new(convert_density_detailed(
            request.raster,
            glyphs,
            &settings.with_dither(plan.dither),
            budget,
            resources,
        )?)),
        Matcher::Structural => {
            if plan.dither != DitherMode::Off {
                return Err(PreviewError::Unsupported {
                    key: "conversion.dither",
                    reason: "structural matching does not combine with dithering",
                });
            }
            PreviewCells::Structural(convert_structural(
                request.raster,
                glyphs,
                &settings,
                None,
                budget,
            )?)
        }
    };
    let grid = match &cells {
        PreviewCells::Density(conversion) => conversion.frame().size(),
        PreviewCells::Structural(frame) => frame.size(),
    };
    if cancellation.is_cancelled() {
        return Err(PreviewError::Cancelled);
    }
    let effective_fps = disclosure.effective_fps();
    let quality = if grid == saved_grid && effective_fps == saved_fps {
        RenderQuality::Final
    } else {
        RenderQuality::Reduced
    };
    Ok(PreviewFrame {
        generation: job.generation,
        fidelity: job.fidelity,
        matcher,
        dither: if matcher == Matcher::Density {
            plan.dither
        } else {
            DitherMode::Off
        },
        foreground: plan.foreground,
        background: plan.background,
        transform: preflight.transform(),
        basis: ComparisonBasis {
            source_dimensions: (request.raster.width(), request.raster.height()),
            color: request.raster.color(),
            fit: plan.fit,
            filter: plan.filter,
            grid,
            seed: plan.seed,
            time: request.time,
            sampling_identity: preflight.sampling_identity(),
        },
        cells,
        quality,
        saved_grid,
        saved_fps: plan.desktop_fps,
        effective_fps: fps_whole(effective_fps),
        glyph_table_id: GlyphTableId::new(*glyphs.fingerprint()),
    })
}

fn fps_whole(rate: FrameRate) -> u32 {
    rate.numerator() / rate.denominator().max(1)
}

/// A unit of preview work handed to a worker. Dropping it (after completion, failure or
/// cancellation) releases its tracking slot, so abandoned work cannot leak.
#[derive(Debug)]
pub struct PreviewJob {
    generation: Generation,
    fidelity: PreviewFidelity,
    cancellation: Arc<CancellationToken>,
}

impl PreviewJob {
    #[must_use]
    pub const fn generation(&self) -> Generation {
        self.generation
    }

    #[must_use]
    pub const fn fidelity(&self) -> PreviewFidelity {
        self.fidelity
    }

    /// Token polled by the shared engine; cancelled when a newer edit supersedes this job.
    #[must_use]
    pub fn cancellation(&self) -> &CancellationToken {
        &self.cancellation
    }

    /// A standalone job for one-off renders (comparisons, tests). It is not tracked by any
    /// scheduler and is never superseded.
    #[must_use]
    pub fn detached(generation: Generation, fidelity: PreviewFidelity) -> Self {
        Self {
            generation,
            fidelity,
            cancellation: Arc::new(CancellationToken::new()),
        }
    }
}

/// User-visible preview status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewState {
    /// Nothing requested yet.
    Idle,
    /// An edit is waiting for the debounce interval (or, with auto-update off, for Refresh).
    Pending { generation: Generation },
    /// The newest job is being rendered.
    Rendering { generation: Generation },
    /// The canvas shows this generation.
    Ready { generation: Generation },
    /// The newest job failed; the canvas keeps the last good frame.
    Error {
        generation: Generation,
        error: PreviewError,
    },
}

#[derive(Clone, Copy, Debug)]
struct PendingRequest {
    generation: Generation,
    fidelity: PreviewFidelity,
    due: Option<Duration>,
}

/// Result of delivering a job's outcome.
#[derive(Debug)]
pub enum Delivery {
    /// The frame is the newest generation and is now on the canvas.
    Presented(Generation),
    /// The newest generation failed; the previous canvas frame is kept.
    Failed(Generation, PreviewError),
    /// The job was superseded or cancelled; its output was dropped unseen.
    Discarded(Generation),
}

/// Debounced, generation-aware preview scheduler and canvas.
#[derive(Debug)]
pub struct PreviewScheduler {
    policy: PreviewPolicy,
    current: Generation,
    pending: Option<PendingRequest>,
    in_flight: Vec<(Generation, Weak<CancellationToken>)>,
    state: PreviewState,
    canvas: Option<PreviewFrame>,
    discarded: u64,
}

impl PreviewScheduler {
    #[must_use]
    pub const fn new(policy: PreviewPolicy) -> Self {
        Self {
            policy,
            current: Generation::INITIAL,
            pending: None,
            in_flight: Vec::new(),
            state: PreviewState::Idle,
            canvas: None,
            discarded: 0,
        }
    }

    #[must_use]
    pub const fn policy(&self) -> PreviewPolicy {
        self.policy
    }

    #[must_use]
    pub const fn state(&self) -> PreviewState {
        self.state
    }

    #[must_use]
    pub const fn current_generation(&self) -> Generation {
        self.current
    }

    /// The frame currently on the canvas.
    #[must_use]
    pub const fn canvas(&self) -> Option<&PreviewFrame> {
        self.canvas.as_ref()
    }

    /// Number of superseded or cancelled results dropped so far.
    #[must_use]
    pub const fn discarded(&self) -> u64 {
        self.discarded
    }

    /// Jobs handed out whose workers still hold them.
    pub fn in_flight(&mut self) -> usize {
        self.in_flight.retain(|(_, token)| token.strong_count() > 0);
        self.in_flight.len()
    }

    /// Records a draft edit at `now`: supersedes and cancels all earlier work and schedules a
    /// responsive render after the debounce interval (or waits for Refresh if auto-update is off).
    pub fn edit(&mut self, now: Duration) -> Generation {
        let due = self
            .policy
            .auto_update
            .then(|| now.saturating_add(self.policy.debounce));
        self.supersede(PreviewFidelity::Responsive, due)
    }

    /// Requests an exact full-quality still of the current draft immediately.
    pub fn request_full_quality_still(&mut self, now: Duration) -> Generation {
        self.supersede(PreviewFidelity::FullQualityStill, Some(now))
    }

    /// Makes a pending manual (auto-update off) request due now.
    pub fn refresh(&mut self, now: Duration) {
        if let Some(pending) = self.pending.as_mut() {
            pending.due = Some(now);
        }
    }

    fn supersede(&mut self, fidelity: PreviewFidelity, due: Option<Duration>) -> Generation {
        self.cancel_in_flight();
        // Generations are u64 counters advanced once per edit; saturating keeps them monotone.
        self.current = self
            .current
            .checked_next()
            .unwrap_or(Generation::from_value(u64::MAX));
        self.pending = Some(PendingRequest {
            generation: self.current,
            fidelity,
            due,
        });
        self.state = PreviewState::Pending {
            generation: self.current,
        };
        self.current
    }

    fn cancel_in_flight(&mut self) {
        for (_, token) in &self.in_flight {
            if let Some(token) = token.upgrade() {
                token.cancel();
            }
        }
        self.in_flight.retain(|(_, token)| token.strong_count() > 0);
    }

    /// Hands out the pending job once its debounce interval has elapsed.
    pub fn poll(&mut self, now: Duration) -> Option<PreviewJob> {
        let pending = self.pending?;
        if pending.due.is_none_or(|due| due > now) {
            return None;
        }
        self.pending = None;
        let cancellation = Arc::new(CancellationToken::new());
        self.in_flight
            .push((pending.generation, Arc::downgrade(&cancellation)));
        self.state = PreviewState::Rendering {
            generation: pending.generation,
        };
        Some(PreviewJob {
            generation: pending.generation,
            fidelity: pending.fidelity,
            cancellation,
        })
    }

    /// Accepts a job's outcome only if it is still the newest generation and was not cancelled.
    /// Consumes the job so its tracking slot is released.
    pub fn deliver(
        &mut self,
        job: PreviewJob,
        outcome: Result<PreviewFrame, PreviewError>,
    ) -> Delivery {
        let generation = job.generation;
        let stale = !generation.is_current(self.current) || job.cancellation.is_cancelled();
        drop(job);
        self.in_flight.retain(|(_, token)| token.strong_count() > 0);
        if stale {
            self.discarded += 1;
            return Delivery::Discarded(generation);
        }
        match outcome {
            Ok(frame) if frame.generation == generation => {
                self.canvas = Some(frame);
                self.state = PreviewState::Ready { generation };
                Delivery::Presented(generation)
            }
            Ok(_) => {
                self.discarded += 1;
                Delivery::Discarded(generation)
            }
            Err(PreviewError::Cancelled) => {
                self.discarded += 1;
                Delivery::Discarded(generation)
            }
            Err(error) => {
                self.state = PreviewState::Error { generation, error };
                Delivery::Failed(generation, error)
            }
        }
    }

    /// Cancels all work, e.g. when the editor closes. The canvas is kept for display only.
    pub fn cancel_all(&mut self) {
        self.cancel_in_flight();
        self.pending = None;
    }
}
