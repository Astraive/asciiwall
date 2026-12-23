//! Bundled [`FrameSourceProvider`] adapters for every draft-v1 source node (FX-001).
//!
//! [`BundledSources`] binds the zero-input source nodes of one compiled scene to real engine
//! work:
//!
//! * `matrix-rain`, `starfield`, `waves`, `noise-field`, `cube-wireframe`, `event-horizon` and
//!   `event-horizon-v2` run the first-party generators through the bounded [`SceneRuntime`],
//!   configured from the node's registry-validated parameters (the package crate owns the
//!   schema; nothing here re-parses documents).
//! * `image-source` and `video-source` run the shared stage-cached conversion
//!   ([`ascii_convert::ConversionPipeline`]) over rasters the host has already approved and
//!   decoded. The graph hands over only the manifest's opaque asset handle; the adapter asks the
//!   host's [`RasterAssets`] for it and never opens a file, socket or decoder itself.
//!
//! Generator state is a deterministic function of the execution time sequence: the simulation
//! advances an exact number of fixed steps per execution. A grid or seed change, a time that runs
//! backwards, or a forward jump beyond [`MAX_SOURCE_CATCH_UP_STEPS`] rebuilds the generator and
//! re-bases its clock at that time, so a seek never runs unbounded catch-up work.

use ascii_convert::{
    ConversionPipeline, ConversionSettings, DensityConversionError, GlyphTable, GridSizing,
    LinearRgb, MatcherMode, NormalizedRasterResources, PipelineError, PipelineRequest, SourceKey,
};
use ascii_core::{
    AlphaMode, AsciiFrame, Budget, CancellationToken, ColorDescription, Error, FrameMetadata,
    GlyphTableId, GridSize, MalformedReason, PixelFormat, RasterFrameView, RasterOrientation,
    UnsupportedReason,
};
use ascii_package::{EventHorizonQuality, EventHorizonSpin, Scene, SceneNode};

use crate::activation::{ProceduralNodeConfig, procedural_config};
use crate::executor::{FrameSourceProvider, SourceRequest};
use crate::nodes::{CharCell, CharFrame, node_id};
use crate::{
    ApprovedSnapshots, CubeWireframeConfig, CubeWireframeGenerator, EventHorizonConfig,
    EventHorizonGenerator, EventHorizonV2Config, EventHorizonV2Generator, MatrixRainConfig,
    MatrixRainGenerator, NoiseFieldConfig, NoiseFieldGenerator, SceneDimensions, SceneParameters,
    SceneResourceBudget, SceneRuntime, SceneViewport, StarfieldConfig, StarfieldGenerator, WaveFieldConfig,
    WaveFieldGenerator,
};

/// Largest forward jump, in fixed simulation steps, that is caught up exactly. Larger jumps
/// rebuild the generator at the new time instead of running the backlog.
pub const MAX_SOURCE_CATCH_UP_STEPS: u64 = 600;
/// Maximum bytes of decoded pixels an [`ApprovedRasterAssets`] store retains.
pub const MAX_APPROVED_RASTER_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum distinct approved assets in one store.
pub const MAX_APPROVED_ASSETS: usize = 64;
/// Maximum frames of one approved video asset.
pub const MAX_APPROVED_VIDEO_FRAMES: usize = 4_096;
/// Retained-byte ceiling of each raster node's conversion stage cache.
pub const RASTER_PIPELINE_RETAINED_BYTES: u64 = 64 * 1024 * 1024;

/// One decoded, host-approved raster: straight-alpha sRGB RGBA8, top-down, tightly packed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovedRaster {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    key: SourceKey,
}

impl ApprovedRaster {
    /// Validates the pixel buffer and derives its content identity.
    ///
    /// # Errors
    /// Empty dimensions or a buffer whose length is not `width * height * 4`.
    pub fn rgba8(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, Error> {
        if width == 0 || height == 0 {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }
        let expected = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|count| count.checked_mul(4))
            .ok_or(Error::SizeOverflow)?;
        if u64::try_from(pixels.len()).ok() != Some(expected) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let mut identity = Vec::new();
        identity
            .try_reserve_exact(pixels.len() + 8)
            .map_err(|_| Error::AllocationFailed)?;
        identity.extend_from_slice(&width.to_le_bytes());
        identity.extend_from_slice(&height.to_le_bytes());
        identity.extend_from_slice(&pixels);
        let key = SourceKey::from_content(&identity);
        Ok(Self {
            width,
            height,
            pixels,
            key,
        })
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Content identity used as the conversion cache's source key.
    #[must_use]
    pub const fn key(&self) -> SourceKey {
        self.key
    }

    /// Decoded bytes retained by this raster.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        u64::try_from(self.pixels.len()).unwrap_or(u64::MAX)
    }

    /// Borrowed view for the shared conversion path.
    #[must_use]
    pub fn view(&self) -> RasterFrameView<'_> {
        RasterFrameView::new(
            self.width,
            self.height,
            self.width as usize * 4,
            PixelFormat::rgba8(),
            ColorDescription::srgb(AlphaMode::Straight),
            RasterOrientation::TopDown,
            &self.pixels,
        )
    }
}

/// Which raster node asks for an asset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RasterKind {
    Image,
    Video,
}

/// Request for one approved raster.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RasterRequest<'a> {
    /// Manifest-declared, package-relative asset handle; never resolved against a filesystem
    /// by the graph.
    pub asset: &'a str,
    pub kind: RasterKind,
    /// Timeline position; video stores pick the frame shown at this time.
    pub time_millis: u64,
}

/// Host-approved decoded asset access.
///
/// Implementations serve only assets the host validated and decoded through its own approved
/// decoder (manifest declaration, size limits, decoder budgets). Unknown handles fail; they are
/// never interpreted as paths.
pub trait RasterAssets {
    /// Returns the approved raster for `request`.
    ///
    /// # Errors
    /// [`Error::Unsupported`] for handles the host did not approve, or the host's decode error.
    fn raster(&mut self, request: RasterRequest<'_>) -> Result<&ApprovedRaster, Error>;
}

/// No approved assets: every raster node fails as unsupported.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoRasterAssets;

impl RasterAssets for NoRasterAssets {
    fn raster(&mut self, _request: RasterRequest<'_>) -> Result<&ApprovedRaster, Error> {
        Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat))
    }
}

#[derive(Clone, Debug)]
enum ApprovedAsset {
    Image(ApprovedRaster),
    Video {
        /// `(display duration in ms, frame)` in presentation order.
        frames: Vec<(u32, ApprovedRaster)>,
        total_ms: u64,
    },
}

impl ApprovedAsset {
    fn bytes(&self) -> u64 {
        match self {
            Self::Image(raster) => raster.bytes(),
            Self::Video { frames, .. } => frames
                .iter()
                .map(|(_, raster)| raster.bytes())
                .fold(0, u64::saturating_add),
        }
    }
}

/// Bounded in-memory store of host-decoded assets, keyed by manifest asset handle.
#[derive(Clone, Debug)]
pub struct ApprovedRasterAssets {
    entries: Vec<(String, ApprovedAsset)>,
    retained_bytes: u64,
    max_bytes: u64,
}

impl Default for ApprovedRasterAssets {
    fn default() -> Self {
        Self::new(MAX_APPROVED_RASTER_BYTES)
    }
}

impl ApprovedRasterAssets {
    /// Empty store retaining at most `max_bytes` (capped at [`MAX_APPROVED_RASTER_BYTES`]).
    #[must_use]
    pub fn new(max_bytes: u64) -> Self {
        Self {
            entries: Vec::new(),
            retained_bytes: 0,
            max_bytes: max_bytes.min(MAX_APPROVED_RASTER_BYTES),
        }
    }

    /// Decoded bytes currently retained.
    #[must_use]
    pub const fn retained_bytes(&self) -> u64 {
        self.retained_bytes
    }

    /// Number of approved assets.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Approves a still image under `asset`, replacing any earlier entry.
    ///
    /// # Errors
    /// An invalid handle or a store that would exceed its asset or byte limit.
    pub fn approve_image(&mut self, asset: &str, raster: ApprovedRaster) -> Result<(), Error> {
        self.insert(asset, ApprovedAsset::Image(raster))
    }

    /// Approves a decoded video under `asset` as `(duration_ms, frame)` pairs.
    ///
    /// # Errors
    /// No frames, a zero duration, too many frames, mixed dimensions, or a store limit.
    pub fn approve_video(
        &mut self,
        asset: &str,
        frames: Vec<(u32, ApprovedRaster)>,
    ) -> Result<(), Error> {
        let Some((_, first)) = frames.first() else {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        };
        if frames.len() > MAX_APPROVED_VIDEO_FRAMES {
            return Err(Error::BudgetExceeded(ascii_core::BudgetKind::WorkUnits));
        }
        let (width, height) = (first.width, first.height);
        if frames.iter().any(|(duration, raster)| {
            *duration == 0 || raster.width != width || raster.height != height
        }) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let total_ms = frames
            .iter()
            .map(|(duration, _)| u64::from(*duration))
            .sum();
        self.insert(asset, ApprovedAsset::Video { frames, total_ms })
    }

    /// Withdraws one approval and releases its pixels. Returns whether it existed.
    pub fn revoke(&mut self, asset: &str) -> bool {
        let Some(index) = self.entries.iter().position(|(name, _)| name == asset) else {
            return false;
        };
        let (_, removed) = self.entries.remove(index);
        self.retained_bytes = self.retained_bytes.saturating_sub(removed.bytes());
        true
    }

    fn insert(&mut self, asset: &str, entry: ApprovedAsset) -> Result<(), Error> {
        if !valid_handle(asset) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let existing = self.entries.iter().position(|(name, _)| name == asset);
        let released = existing.map_or(0, |index| self.entries[index].1.bytes());
        let retained = self
            .retained_bytes
            .saturating_sub(released)
            .checked_add(entry.bytes())
            .ok_or(Error::SizeOverflow)?;
        if retained > self.max_bytes {
            return Err(Error::BudgetExceeded(ascii_core::BudgetKind::RasterBytes));
        }
        match existing {
            Some(index) => self.entries[index].1 = entry,
            None => {
                if self.entries.len() >= MAX_APPROVED_ASSETS {
                    return Err(Error::BudgetExceeded(ascii_core::BudgetKind::WorkUnits));
                }
                self.entries
                    .try_reserve(1)
                    .map_err(|_| Error::AllocationFailed)?;
                self.entries.push((asset.to_owned(), entry));
            }
        }
        self.retained_bytes = retained;
        Ok(())
    }
}

impl RasterAssets for ApprovedRasterAssets {
    fn raster(&mut self, request: RasterRequest<'_>) -> Result<&ApprovedRaster, Error> {
        let entry = self
            .entries
            .iter()
            .find(|(name, _)| name == request.asset)
            .map(|(_, entry)| entry)
            .ok_or(Error::Unsupported(UnsupportedReason::UnsupportedFormat))?;
        match (entry, request.kind) {
            (ApprovedAsset::Image(raster), RasterKind::Image) => Ok(raster),
            (ApprovedAsset::Video { frames, total_ms }, RasterKind::Video) => {
                // Loop the clip: the frame shown at `time % total`.
                let mut position = request.time_millis % (*total_ms).max(1);
                for (duration, raster) in frames {
                    let duration = u64::from(*duration);
                    if position < duration {
                        return Ok(raster);
                    }
                    position -= duration;
                }
                frames
                    .last()
                    .map(|(_, raster)| raster)
                    .ok_or(Error::Malformed(MalformedReason::EmptyDimensions))
            }
            // A still approved as video (or the reverse) is a manifest/node mismatch.
            _ => Err(Error::Malformed(MalformedReason::InvalidConfiguration)),
        }
    }
}

/// Package-relative handle: non-empty, relative, no parent traversal or drive/scheme prefix.
fn valid_handle(asset: &str) -> bool {
    !asset.is_empty()
        && asset.len() <= 1_024
        && !asset.starts_with(['/', '\\'])
        && !asset.contains(':')
        && !asset.contains('\0')
        && asset
            .split(['/', '\\'])
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Validated generator configuration for one source node.
#[derive(Clone, Copy, Debug, PartialEq)]
enum GeneratorConfig {
    MatrixRain(MatrixRainConfig),
    Starfield(StarfieldConfig),
    Waves(WaveFieldConfig),
    NoiseField(NoiseFieldConfig),
    CubeWireframe(CubeWireframeConfig),
    EventHorizon(EventHorizonConfig),
    EventHorizonV2(EventHorizonV2Config),
}

impl GeneratorConfig {
    fn for_node(node: &SceneNode) -> Result<Option<Self>, Error> {
        if let Some(config) = procedural_config(node).map_err(|_| invalid())? {
            return Ok(Some(match config {
                ProceduralNodeConfig::MatrixRain(config) => Self::MatrixRain(config),
                ProceduralNodeConfig::Starfield(config) => Self::Starfield(config),
                ProceduralNodeConfig::Waves(config) => Self::Waves(config),
                ProceduralNodeConfig::NoiseField(config) => Self::NoiseField(config),
            }));
        }
        Ok(Some(match node {
            SceneNode::CubeWireframe { params, .. } => {
                Self::CubeWireframe(CubeWireframeConfig::from_hex_rgba(
                    params.speed as f32,
                    params.scale as f32,
                    &params.color,
                )?)
            }
            SceneNode::EventHorizon { params, .. } => {
                Self::EventHorizon(EventHorizonConfig::from_portable(
                    params.speed,
                    params.inclination,
                    params.roll,
                    params.horizon,
                    params.disk_extent,
                    params.brightness,
                    params.stars,
                    params.twinkle,
                    &params.core_color,
                    &params.rim_color,
                )?)
            }
            SceneNode::EventHorizonV2 { params, .. } => {
                Self::EventHorizonV2(EventHorizonV2Config::from_portable(
                    params.speed,
                    params.inclination,
                    params.roll,
                    match params.spin {
                        EventHorizonSpin::Counterclockwise => "counterclockwise",
                        EventHorizonSpin::Clockwise => "clockwise",
                    },
                    params.horizon,
                    params.disk_inner,
                    params.disk_outer,
                    params.temperature,
                    params.beaming,
                    params.exposure,
                    params.stars,
                    params.twinkle,
                    match params.quality {
                        EventHorizonQuality::Low => "low",
                        EventHorizonQuality::Standard => "standard",
                        EventHorizonQuality::High => "high",
                    },
                )?)
            }
            _ => return Ok(None),
        }))
    }
}

/// One prepared generator runtime. Large generators are boxed.
enum GeneratorRuntime<'a> {
    MatrixRain(SceneRuntime<MatrixRainGenerator<'a>>),
    Starfield(Box<SceneRuntime<StarfieldGenerator<'a>>>),
    Waves(SceneRuntime<WaveFieldGenerator<'a>>),
    NoiseField(SceneRuntime<NoiseFieldGenerator<'a>>),
    CubeWireframe(SceneRuntime<CubeWireframeGenerator<'a>>),
    EventHorizon(Box<SceneRuntime<EventHorizonGenerator<'a>>>),
    EventHorizonV2(Box<SceneRuntime<EventHorizonV2Generator<'a>>>),
}

macro_rules! each_runtime {
    ($runtime:expr, $inner:ident => $body:expr) => {
        match $runtime {
            GeneratorRuntime::MatrixRain($inner) => $body,
            GeneratorRuntime::Starfield($inner) => $body,
            GeneratorRuntime::Waves($inner) => $body,
            GeneratorRuntime::NoiseField($inner) => $body,
            GeneratorRuntime::CubeWireframe($inner) => $body,
            GeneratorRuntime::EventHorizon($inner) => $body,
            GeneratorRuntime::EventHorizonV2($inner) => $body,
        }
    };
}

impl<'a> GeneratorRuntime<'a> {
    fn new(
        config: GeneratorConfig,
        node_id: &'a str,
        table: &'a GlyphTable,
        parameters: SceneParameters,
        dimensions: SceneDimensions,
        budget: &SceneResourceBudget,
    ) -> Result<Self, Error> {
        Ok(match config {
            GeneratorConfig::MatrixRain(config) => Self::MatrixRain(SceneRuntime::try_new(
                parameters,
                dimensions,
                MatrixRainGenerator::new(node_id, config, table),
                budget,
            )?),
            GeneratorConfig::Starfield(config) => Self::Starfield(Box::new(SceneRuntime::try_new(
                parameters,
                dimensions,
                StarfieldGenerator::new(node_id, config, table),
                budget,
            )?)),
            GeneratorConfig::Waves(config) => Self::Waves(SceneRuntime::try_new(
                parameters,
                dimensions,
                WaveFieldGenerator::new(table, config).with_node_id(node_id),
                budget,
            )?),
            GeneratorConfig::NoiseField(config) => Self::NoiseField(SceneRuntime::try_new(
                parameters,
                dimensions,
                NoiseFieldGenerator::new(table, config).with_node_id(node_id),
                budget,
            )?),
            GeneratorConfig::CubeWireframe(config) => Self::CubeWireframe(SceneRuntime::try_new(
                parameters,
                dimensions,
                CubeWireframeGenerator::new(table, config).with_node_id(node_id),
                budget,
            )?),
            GeneratorConfig::EventHorizon(config) => {
                Self::EventHorizon(Box::new(SceneRuntime::try_new(
                    parameters,
                    dimensions,
                    EventHorizonGenerator::new(table, config).with_node_id(node_id),
                    budget,
                )?))
            }
            GeneratorConfig::EventHorizonV2(config) => {
                Self::EventHorizonV2(Box::new(SceneRuntime::try_new(
                    parameters,
                    dimensions,
                    EventHorizonV2Generator::new(table, config).with_node_id(node_id),
                    budget,
                )?))
            }
        })
    }

    fn advance_steps(&mut self, steps: u64) -> Result<(), Error> {
        if steps == 0 {
            return Ok(());
        }
        // Graph sources never see pointer data: reactions are explicit graph nodes.
        each_runtime!(self, runtime => runtime
            .advance_exact_steps_with(steps, |_, _| ApprovedSnapshots::empty()))
    }

    fn render(
        &self,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        each_runtime!(self, runtime => runtime.render_ascii_frame(metadata, budget, cancellation))
    }
}

struct LiveGenerator<'a> {
    runtime: GeneratorRuntime<'a>,
    grid: GridSize,
    seed: u32,
    base_ms: u64,
    steps: u64,
}

enum SourceState<'a> {
    Generator {
        config: GeneratorConfig,
        live: Option<Box<LiveGenerator<'a>>>,
    },
    Raster {
        kind: RasterKind,
        pipeline: Box<ConversionPipeline>,
    },
}

struct SourceSlot<'a> {
    node_id: &'a str,
    kind: &'static str,
    state: SourceState<'a>,
}

/// Bundled source adapters for one scene; see the module documentation.
pub struct BundledSources<'a, A: RasterAssets = NoRasterAssets> {
    table: &'a GlyphTable,
    budget: SceneResourceBudget,
    viewport: Option<SceneViewport>,
    slots: Vec<SourceSlot<'a>>,
    assets: A,
}

impl<'a> BundledSources<'a, NoRasterAssets> {
    /// Adapters for the scene's generator nodes; raster nodes fail as unsupported.
    ///
    /// # Errors
    /// A source node whose parameters the generator constructors reject.
    pub fn generators_only(
        scene: &'a Scene,
        table: &'a GlyphTable,
        budget: SceneResourceBudget,
    ) -> Result<Self, Error> {
        Self::new(scene, table, budget, NoRasterAssets)
    }
}

impl<'a, A: RasterAssets> BundledSources<'a, A> {
    /// Prepares one adapter per source node of `scene`. Generators are allocated lazily, at
    /// the first execution's grid, inside `budget`.
    ///
    /// # Errors
    /// A source node whose parameters the generator constructors reject.
    pub fn new(
        scene: &'a Scene,
        table: &'a GlyphTable,
        budget: SceneResourceBudget,
        assets: A,
    ) -> Result<Self, Error> {
        let mut slots = Vec::new();
        for node in &scene.nodes {
            let state = match node {
                SceneNode::ImageSource { .. } => SourceState::Raster {
                    kind: RasterKind::Image,
                    pipeline: Box::new(raster_pipeline()),
                },
                SceneNode::VideoSource { .. } => SourceState::Raster {
                    kind: RasterKind::Video,
                    pipeline: Box::new(raster_pipeline()),
                },
                other => match GeneratorConfig::for_node(other)? {
                    Some(config) => SourceState::Generator { config, live: None },
                    None => continue,
                },
            };
            slots.try_reserve(1).map_err(|_| Error::AllocationFailed)?;
            slots.push(SourceSlot {
                node_id: node_id(node),
                kind: node.kind_name(),
                state,
            });
        }
        Ok(Self {
            table,
            budget,
            viewport: None,
            slots,
            assets,
        })
    }

    /// Attaches the physical presentation viewport the executed grid fills (MON-004), so every
    /// generator uses its hosted, aspect-correct layout instead of legacy cell space. A changed
    /// viewport releases the prepared generators; they rebuild at the next execution.
    pub fn set_viewport(&mut self, viewport: Option<SceneViewport>) {
        if self.viewport != viewport {
            self.viewport = viewport;
            for slot in &mut self.slots {
                if let SourceState::Generator { live, .. } = &mut slot.state {
                    *live = None;
                }
            }
        }
    }

    /// The attached presentation viewport, if any.
    #[must_use]
    pub const fn viewport(&self) -> Option<SceneViewport> {
        self.viewport
    }

    /// Number of source nodes with an adapter.
    #[must_use]
    pub fn source_count(&self) -> usize {
        self.slots.len()
    }

    /// Number of generators currently holding a prepared runtime.
    #[must_use]
    pub fn live_generators(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| matches!(slot.state, SourceState::Generator { live: Some(_), .. }))
            .count()
    }

    /// Bytes retained by raster conversion caches.
    #[must_use]
    pub fn raster_cache_bytes(&self) -> u64 {
        self.slots
            .iter()
            .map(|slot| match &slot.state {
                SourceState::Raster { pipeline, .. } => pipeline.retained_bytes(),
                SourceState::Generator { .. } => 0,
            })
            .fold(0, u64::saturating_add)
    }

    /// The approved asset store.
    pub fn assets_mut(&mut self) -> &mut A {
        &mut self.assets
    }

    /// Drops every prepared generator and conversion cache (privacy lock, invalidation).
    pub fn release(&mut self) {
        for slot in &mut self.slots {
            match &mut slot.state {
                SourceState::Generator { live, .. } => *live = None,
                SourceState::Raster { pipeline, .. } => pipeline.clear(),
            }
        }
    }

    fn render_generator(
        table: &'a GlyphTable,
        budget: &SceneResourceBudget,
        viewport: Option<SceneViewport>,
        node_id: &'a str,
        config: GeneratorConfig,
        live: &mut Option<Box<LiveGenerator<'a>>>,
        request: &SourceRequest<'_>,
    ) -> Result<CharFrame, Error> {
        let hz = u64::from(SceneParameters::DEFAULT.simulation_hz());
        let reusable = live.as_ref().and_then(|current| {
            if current.grid != request.grid
                || current.seed != request.seed
                || request.time_millis < current.base_ms
            {
                return None;
            }
            let target = (request.time_millis - current.base_ms).saturating_mul(hz) / 1_000;
            (target >= current.steps && target - current.steps <= MAX_SOURCE_CATCH_UP_STEPS)
                .then_some(target)
        });
        let target = if let Some(target) = reusable {
            target
        } else {
            // Release the old runtime before reserving the replacement.
            *live = None;
            let parameters = SceneParameters::new(
                request.seed,
                1.0,
                SceneParameters::DEFAULT.max_particles(),
                SceneParameters::DEFAULT.simulation_hz(),
                true,
            )?;
            let mut dimensions =
                SceneDimensions::new(request.grid.columns(), request.grid.rows())?;
            if let Some(viewport) = viewport {
                dimensions = dimensions.with_viewport(viewport)?;
            }
            *live = Some(Box::new(LiveGenerator {
                runtime: GeneratorRuntime::new(
                    config, node_id, table, parameters, dimensions, budget,
                )?,
                grid: request.grid,
                seed: request.seed,
                base_ms: request.time_millis,
                steps: 0,
            }));
            0
        };
        let current = live.as_mut().ok_or_else(invalid)?;
        if request.cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Err(error) = current.runtime.advance_steps(target - current.steps) {
            // A failed advance leaves the runtime at an unknown step: rebuild next time.
            *live = None;
            return Err(error);
        }
        current.steps = target;
        let metadata = FrameMetadata::new(
            GlyphTableId::new(*table.fingerprint()),
            current.steps,
            1,
            i64::try_from(request.time_millis.saturating_mul(1_000)).unwrap_or(i64::MAX),
            1_000_000 / hz,
        );
        let frame = current
            .runtime
            .render(metadata, request.budget, request.cancellation)?;
        char_frame(table, &frame, request.grid)
    }

    fn render_raster(
        table: &GlyphTable,
        assets: &mut A,
        kind: RasterKind,
        pipeline: &mut ConversionPipeline,
        request: &SourceRequest<'_>,
    ) -> Result<CharFrame, Error> {
        let asset = request.asset.ok_or_else(invalid)?;
        let raster = assets.raster(RasterRequest {
            asset,
            kind,
            time_millis: request.time_millis,
        })?;
        let width = request
            .grid
            .columns()
            .checked_mul(table.cell_width())
            .ok_or(Error::SizeOverflow)?;
        let height = request
            .grid
            .rows()
            .checked_mul(table.cell_height())
            .ok_or(Error::SizeOverflow)?;
        let settings = ConversionSettings::new(
            GridSizing::fixed_pixel_surface(width, height),
            FrameMetadata::new(
                GlyphTableId::new(*table.fingerprint()),
                request.time_millis,
                1,
                i64::try_from(request.time_millis.saturating_mul(1_000)).unwrap_or(i64::MAX),
                0,
            ),
            request.cancellation,
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        )?;
        let output = pipeline
            .convert(
                &PipelineRequest::new(raster.key(), settings, MatcherMode::Density),
                table,
                request.budget,
                |_| Ok::<_, Error>(raster.view()),
            )
            .map_err(|error| match error {
                PipelineError::Decode(error)
                | PipelineError::Conversion(DensityConversionError::Core(error)) => error,
                PipelineError::Conversion(_) => {
                    Error::Unsupported(UnsupportedReason::UnsupportedFormat)
                }
            })?;
        char_frame(table, output.frame(), request.grid)
    }
}

impl<A: RasterAssets> FrameSourceProvider for BundledSources<'_, A> {
    fn render(&mut self, request: SourceRequest<'_>) -> Result<CharFrame, Error> {
        let Self {
            table,
            budget,
            viewport,
            slots,
            assets,
        } = self;
        let slot = slots
            .iter_mut()
            .find(|slot| slot.node_id == request.node_id)
            .ok_or(Error::Unsupported(UnsupportedReason::UnsupportedFormat))?;
        // The program and the adapter must describe the same node.
        if slot.kind != request.kind {
            return Err(invalid());
        }
        let node_id = slot.node_id;
        match &mut slot.state {
            SourceState::Generator { config, live } => {
                Self::render_generator(table, budget, *viewport, node_id, *config, live, &request)
            }
            SourceState::Raster { kind, pipeline } => {
                Self::render_raster(table, assets, *kind, pipeline, &request)
            }
        }
    }
}

fn raster_pipeline() -> ConversionPipeline {
    ConversionPipeline::new(
        NormalizedRasterResources::new(RASTER_PIPELINE_RETAINED_BYTES),
        RASTER_PIPELINE_RETAINED_BYTES,
    )
}

/// Maps a renderer frame to the graph's character frame at exactly `grid`. A converter grid that
/// differs (it never should) is rejected rather than stretched.
fn char_frame(table: &GlyphTable, frame: &AsciiFrame, grid: GridSize) -> Result<CharFrame, Error> {
    if frame.size() != grid {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }
    let glyphs = table.glyphs();
    let mut cells = Vec::new();
    cells
        .try_reserve_exact(frame.cells().len())
        .map_err(|_| Error::AllocationFailed)?;
    for cell in frame.cells() {
        let glyph = usize::try_from(cell.glyph())
            .ok()
            .and_then(|index| glyphs.get(index))
            .ok_or_else(invalid)?;
        cells.push(CharCell {
            ch: glyph.character(),
            fg: cell.fg_srgba8(),
            bg: cell.bg_srgba8(),
        });
    }
    CharFrame::try_new(grid, cells)
}

fn invalid() -> Error {
    Error::Malformed(MalformedReason::InvalidConfiguration)
}
