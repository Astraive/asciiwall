//! First-party deterministic scene generation and bounded fixed-step simulation.
//!
//! The crate owns no files, native handles, network clients, package evaluators, or operating
//! system queries. Host adapters provide already-normalized snapshots after capability filtering.
#![forbid(unsafe_code)]

mod activation;
mod bundled_sources;
mod calibration;
mod clock_typography;
mod coverage_index;
mod cube_wireframe;
mod descriptor;
mod determinism;
mod effects;
mod event_horizon;
mod event_horizon_v2;
mod executor;
mod export;
mod fire;
mod generator;
mod graph;
mod host_profile;
mod layout_document;
mod live;
mod matrix_rain;
mod nodes;
mod noise_field;
mod overlay_layout;
mod params;
mod particle_garden;
mod particle_system;
mod player;
mod pointer;
mod program_field;
mod program_layer;
mod reaction_nodes;
mod resource;
mod simulation;
mod snapshots;
mod solid;
mod starfield;
pub mod style;
mod viewport;
mod waves;

pub use activation::{
    ActivatedNode, ActivatedOverlayNode, ActivatedProgramNode, ActivationError,
    ProceduralNodeConfig, ProgramActivationOptions, ProgramLayer, activate_from_scene,
    activate_overlay_from_scene, activate_procedural_node, activate_program_from_scene,
    scene_style_tree,
};
pub use calibration::{CalibrationDiagnostics, render_calibration};
pub use host_profile::{
    ACTIVATABLE_EXTENSION_KINDS, HostSupport, SCENE_FEATURE, SUPPORTED_PACKAGE_FORMATS,
    engine_features, engine_host_profile, supported_scene_versions,
};

pub use clock_typography::{
    CLOCK_TYPOGRAPHY_DESCRIPTOR, CLOCK_TYPOGRAPHY_MAX_SCALE, CLOCK_TYPOGRAPHY_MAX_TEXT_SCALARS,
    CLOCK_TYPOGRAPHY_MAX_TIMESTAMP_MS, CLOCK_TYPOGRAPHY_NODE_ID, CLOCK_TYPOGRAPHY_PRESETS,
    CLOCK_TYPOGRAPHY_UTC_OFFSET_MINUTES, ClockAlignment, ClockFormat, ClockLocale,
    ClockTypographyConfig, ClockTypographyGenerator, ClockTypographyPresetDescriptor,
};

pub use cube_wireframe::{
    CUBE_WIREFRAME_DESCRIPTOR, CUBE_WIREFRAME_NODE_ID, CUBE_WIREFRAME_PRESETS, CubeWireframeConfig,
    CubeWireframeControls, CubeWireframeGenerator, CubeWireframePresetDescriptor,
};

pub use bundled_sources::{
    ApprovedRaster, ApprovedRasterAssets, BundledSources, MAX_APPROVED_ASSETS,
    MAX_APPROVED_RASTER_BYTES, MAX_APPROVED_VIDEO_FRAMES, MAX_SOURCE_CATCH_UP_STEPS,
    NoRasterAssets, RASTER_PIPELINE_RETAINED_BYTES, RasterAssets, RasterKind, RasterRequest,
};
pub use descriptor::{
    GENERATOR_DESCRIPTOR, GeneratorDescriptor, GeneratorLimits, MotionPolicy, ParameterDefault,
    ParameterDescriptor, ParameterKind, PresetDescriptor, PresetMotion, ResourceEstimate,
    ResourceEstimatePolicy,
};
pub use determinism::{
    MAX_NODE_ID_BYTES, PRNG_ALGORITHM, RandomStream, SEED_DERIVATION, derive_effect_seed,
    derive_node_seed,
};
pub use effects::trails::{
    DEFAULT_TRAIL_DECAY, MAX_DECAY_STEPS, MAX_POINTER_TRAIL_CAPACITY, MAX_POINTER_TRAIL_CELLS,
    MAX_POINTER_TRAIL_LIFETIME_MS, MAX_TRAIL_DECAY, PointerTrail, PointerTrailConfig,
    TRAIL_STEPS_PER_SECOND, TrailConfig, TrailState, TrailTag, millis_for_step, step_at,
};
pub use effects::{
    BLOOM_BYTES_PER_PIXEL, BLOOM_DESCRIPTOR, BLOOM_PRESETS, BLOOM_THRESHOLD, BloomCapability,
    BloomConfig, BloomDescriptor, BloomDisposition, BloomPlan, BloomPresetDescriptor, BloomState,
    CELL_DISPLACEMENT_BYTES_PER_CELL, CELL_DISPLACEMENT_DESCRIPTOR, CELL_DISPLACEMENT_MAX_OFFSET,
    CELL_DISPLACEMENT_PRESETS, COMPOSITE_PRESETS, COMPOSITE_RESET, CellDisplacementConfig,
    CellDisplacementDescriptor, CellDisplacementPresetDescriptor, CompositePresetDescriptor,
    DEFAULT_BLOOM_STRENGTH, GLITCH_BYTES_PER_CELL, GLITCH_DESCRIPTOR, GLITCH_GLYPHS,
    GLITCH_PRESETS, GLYPH_COLOR_BYTES_PER_CELL, GLYPH_COLOR_DESCRIPTOR, GLYPH_COLOR_PRESETS,
    GLYPH_COVERAGE_THRESHOLD, GlitchBurst, GlitchConfig, GlitchDescriptor, GlitchPresetDescriptor,
    GlyphColorConfig, GlyphColorDescriptor, GlyphColorPresetDescriptor, INTERVAL_MAX_MS,
    INTERVAL_MIN_MS, MAX_AFFECTED_CELLS, MAX_BLOOM_DIMENSION, MAX_BLOOM_LEVELS, MAX_BLOOM_STRENGTH,
    MAX_BURST_MS, MAX_DISPLACEMENT_CELLS, MAX_VIGNETTE_DIMENSION, MAX_VIGNETTE_PIXELS,
    OPACITY_ONE_Q8, SCANLINES_DESCRIPTOR, SCANLINES_MAX_DPI_SCALE_PERCENT, SCANLINES_MAX_STRENGTH,
    SCANLINES_PRESETS, ScanlinesConfig, ScanlinesDescriptor, ScanlinesPresetDescriptor,
    VIGNETTE_BYTES_PER_PIXEL, VIGNETTE_DESCRIPTOR, VIGNETTE_GENTLE_STRENGTH, VIGNETTE_INNER_RADIUS,
    VIGNETTE_PRESETS, VignetteConfig, VignetteDescriptor, VignettePresetDescriptor, active_burst,
    apply_cell_displacement, apply_glitch, apply_glyph_color, apply_scanlines, apply_vignette,
    apply_vignette_in_place, burst_for_slot, burst_len_ms, composite_cell, composite_frames,
    displacement_at, opacity_to_q8,
};
pub use effects::{
    CLICK_REACTIONS_BYTES_PER_CELL, CLICK_REACTIONS_DESCRIPTOR, CLICK_REACTIONS_PRESETS,
    ClickEvent, ClickMode, ClickReactionStats, ClickReactions, ClickReactionsConfig,
    ClickReactionsDescriptor, ClickReactionsParams, ClickReactionsPresetDescriptor,
    MAX_ACTIVE_LIMIT, MAX_BURST_PARTICLES, MAX_GLOBAL_PARTICLES, MIN_BURST_PARTICLES,
    REDUCED_MOTION_MAX_DURATION_MS, REDUCED_MOTION_MAX_STRENGTH_MILLI,
};
pub use effects::{
    COLOR_WAVES_BYTES_PER_CELL, COLOR_WAVES_DESCRIPTOR, COLOR_WAVES_MAX_FREQUENCY,
    COLOR_WAVES_MAX_SPEED, COLOR_WAVES_PRESETS, ColorWavesConfig, ColorWavesDescriptor,
    ColorWavesPresetDescriptor, MAX_PALETTE_COLORS, apply_color_waves, wave_time_ms,
};
pub use effects::{
    DENSITY_DEFAULT_RAMP, DENSITY_MODULATION_BYTES_PER_CELL, DENSITY_MODULATION_DESCRIPTOR,
    DENSITY_MODULATION_PRESETS, DENSITY_TABLE_MAX_GLYPHS, DensityModulationConfig,
    DensityModulationDescriptor, DensityModulationPresetDescriptor, DensityTable,
    GLYPH_SUBSTITUTION_BYTES_PER_CELL, GLYPH_SUBSTITUTION_DESCRIPTOR, GLYPH_SUBSTITUTION_PRESETS,
    GlyphSubstitutionConfig, GlyphSubstitutionDescriptor, GlyphSubstitutionLookup,
    GlyphSubstitutionPresetDescriptor, MAX_REPLACEMENT_GLYPHS, NOISE_STEPS_PER_SECOND, NoiseRecord,
    PIXEL_NOISE_BYTES_PER_CELL, PIXEL_NOISE_DESCRIPTOR, PIXEL_NOISE_MAX_STRENGTH_MILLI,
    PIXEL_NOISE_PRESETS, PixelNoiseConfig, PixelNoiseDescriptor, PixelNoisePresetDescriptor,
    SUBSTITUTION_STEPS_PER_SECOND, ScreenshotNoise, apply_density_modulation,
    apply_glyph_substitution, apply_pixel_noise, noise_step, screenshot_noise, substitution_step,
};
pub use effects::{
    LifecycleKind, WINDOW_REACTIONS_DESCRIPTOR, WINDOW_REACTIONS_FORCE_CLAMP,
    WINDOW_REACTIONS_MAX_BYTES_PER_CELL, WINDOW_REACTIONS_MAX_COORDINATE,
    WINDOW_REACTIONS_MAX_DECAY_MS, WINDOW_REACTIONS_MAX_EVENTS_PER_STEP,
    WINDOW_REACTIONS_MAX_MARGIN_CELLS, WINDOW_REACTIONS_MAX_RIPPLES,
    WINDOW_REACTIONS_MAX_STRENGTH_MILLI, WINDOW_REACTIONS_MAX_WINDOWS, WINDOW_REACTIONS_PRESETS,
    WindowFeed, WindowLifecycleEvent, WindowMode, WindowObstacle, WindowReactions,
    WindowReactionsConfig, WindowReactionsDescriptor, WindowReactionsPresetDescriptor,
    WindowReactionsStats, WindowRect, WindowStepInput,
};
pub use effects::{
    MAX_CATCHUP_TICKS, POINTER_REACTIONS_BYTES_PER_CELL, POINTER_REACTIONS_DESCRIPTOR,
    POINTER_REACTIONS_MAX_OFFSET, POINTER_REACTIONS_MAX_RADIUS, POINTER_REACTIONS_MAX_REVEAL_MS,
    POINTER_REACTIONS_MAX_SIM_HZ, POINTER_REACTIONS_MAX_SMOOTHING_MS,
    POINTER_REACTIONS_MAX_STRENGTH, POINTER_REACTIONS_MIN_RADIUS, POINTER_REACTIONS_PRESETS,
    POINTER_REACTIONS_REVEAL_MASK_BYTES_PER_CELL, PointerReactionMode, PointerReactionState,
    PointerReactionsConfig, PointerReactionsDescriptor, PointerReactionsParams,
    PointerReactionsPresetDescriptor, PointerReactionsStats, ReactionSample,
};
pub use effects::{
    MAX_DRIFT_CELLS_PER_SECOND, MAX_EMISSION_PER_SECOND, MAX_LIFETIME_MS, MAX_PARTICLE_GLYPHS,
    MIN_LIFETIME_MS, OverlayParticle, PARTICLE_OVERLAY_BYTES_PER_CELL,
    PARTICLE_OVERLAY_BYTES_PER_PARTICLE, PARTICLE_OVERLAY_DESCRIPTOR, PARTICLE_OVERLAY_PRESETS,
    ParticleOverlayConfig, ParticleOverlayDescriptor, ParticleOverlayLookup,
    ParticleOverlayPresetDescriptor, apply_particle_overlay, live_particles,
};
pub use event_horizon::{
    EVENT_HORIZON_CELL_RECORD_BYTES, EVENT_HORIZON_DESCRIPTOR, EVENT_HORIZON_NODE_ID,
    EVENT_HORIZON_PRESETS, EventHorizonConfig, EventHorizonGenerator, EventHorizonPresetDescriptor,
};
pub use event_horizon_v2::{
    EVENT_HORIZON_V2_CELL_RECORD_BYTES, EVENT_HORIZON_V2_CRITICAL_IMPACT,
    EVENT_HORIZON_V2_DESCRIPTOR, EVENT_HORIZON_V2_LUT_BYTES, EVENT_HORIZON_V2_LUT_COLUMNS,
    EVENT_HORIZON_V2_LUT_ROWS, EVENT_HORIZON_V2_MAX_PREPARE_SAMPLES, EVENT_HORIZON_V2_NODE_ID,
    EVENT_HORIZON_V2_PRESETS, EventHorizonQuality, EventHorizonSpin, EventHorizonV2Config,
    EventHorizonV2Generator, EventHorizonV2Params, EventHorizonV2PresetDescriptor,
};
pub use executor::{
    ExecutionContext, FrameSourceProvider, NoSources, SceneExecutor, SourceRequest,
};
pub use export::{
    ExportContext, ExportSignalTrack, ExportedFrame, MAX_RECORDED_EVENTS, RecordedEvent,
    RecordedEventKind,
};
pub use fire::{
    FIRE_ALGORITHM, FIRE_COOLING_STEP_MAX, FIRE_DESCRIPTOR, FIRE_FUEL_ZERO_DECAY,
    FIRE_FUEL_ZERO_QUIET_STEPS, FIRE_HEAT_MAX, FIRE_NODE_ID, FIRE_PRESETS, FIRE_STILL_SETTLE_STEPS,
    FIRE_VISIBLE_HEAT, FireConfig, FireGenerator, FirePresetDescriptor,
};
pub use generator::{ParticleFieldGenerator, STARFIELD_NODE_ID, SceneGenerator, SceneRuntime};
pub use graph::{
    CacheContext, CompileDiagnostic, CompiledNode, CostEstimate, FitFailure, SceneDocument,
    SceneProgram, compile_scene, compile_scene_diagnosed, compile_scene_with_registry,
};
pub use layout_document::{
    DocumentLayout, OwnedBreakpoint, OwnedBreakpoints, OwnedOverride, document_layout,
};
pub use live::{LIVE_REPERTOIRE, LiveScene, LiveSceneKind, LiveSource};
pub use matrix_rain::{
    MATRIX_RAIN_DESCRIPTOR, MATRIX_RAIN_PRESETS, MatrixRainConfig, MatrixRainGenerator,
    MatrixRainPresetDescriptor,
};
pub use nodes::{CharCell, CharFrame, NodeOp};
pub use noise_field::{
    NOISE_ALGORITHM, NOISE_FIELD_DESCRIPTOR, NOISE_FIELD_NODE_ID, NOISE_FIELD_PRESETS,
    NoiseFieldConfig, NoiseFieldGenerator, NoiseFieldPresetDescriptor, TerrainControls,
};
pub use overlay_layout::{
    OVERLAY_LAYOUT_DESCRIPTOR, OverlayClock, OverlayLayoutGenerator, WidgetBox, distribute,
    draw as draw_overlay, lay_out as lay_out_overlay,
};
pub use params::{
    MAX_CATCH_UP_STEPS, MAX_GRID_CELLS, MAX_GRID_DIMENSION, MAX_PARTICLES,
    MAX_RUNTIME_RESOURCE_BYTES, MAX_SIMULATION_WORK_UNITS, SceneDimensions, SceneParameters,
};
pub use particle_garden::{
    MAX_COLLISION_ITERATIONS, MAX_OBSTACLE_RECTANGLES, OBSTACLE_FIELD_COLUMNS, OBSTACLE_FIELD_ROWS,
    PARTICLE_GARDEN_DESCRIPTOR, PARTICLE_GARDEN_NODE_ID, PARTICLE_GARDEN_PRESETS,
    ParticleGardenConfig, ParticleGardenControls, ParticleGardenGenerator,
    ParticleGardenPresetDescriptor, ParticleView,
};
pub use particle_system::{
    PARTICLE_SYSTEM_DESCRIPTOR, ParticleSystemGenerator, ParticleSystemPrograms,
};
pub use player::{PLAYER_HZ, PlayerError, PlayerOptions, ScenePlayer};
pub use pointer::{
    MAX_STEP_BUTTON_EVENTS, MAX_TRAIL_POINTS, PointerFeed, PointerInput, PointerReactionConfig,
    PointerReactionError, PointerReactionStats, PointerReactionStep, PointerReactions, TrailReset,
};
pub use program_field::{PROGRAM_FIELD_DESCRIPTOR, ProgramFieldGenerator};
pub use program_layer::{
    DEFAULT_BACKGROUND, DEFAULT_FOREGROUND, PROGRAM_LAYER_LAYOUT, ProgramFault,
};
pub use reaction_nodes::{
    CLICK_RIPPLE_COOLDOWN_MS, CLICK_RIPPLE_MAX_ACTIVE, ClickFeed, PointerFeedSample,
    ReactionConfig, ReactionFeedKind, ReactionFeeds, WINDOW_AVOID_DECAY_MS, WindowFeedSample,
};
pub use resource::{GeneratorPreparationPermit, SceneResourceBudget};
pub use simulation::{AdvanceReport, FixedStepContext, SimulationLimits};
pub use snapshots::{
    ApprovedSnapshots, BatterySnapshot, MAX_APPROVED_BUTTON_EVENTS, NormalizedButtonEvent,
    NormalizedPoint, NormalizedRect, SignalKind, SnapshotCandidates, SnapshotCapabilities,
};
pub use solid::{
    SOLID_DESCRIPTOR, SOLID_NODE_ID, SOLID_PRESETS, SolidConfig, SolidGenerator,
    SolidPresetDescriptor,
};
pub use starfield::{
    STARFIELD_DESCRIPTOR, STARFIELD_PRESETS, StarfieldConfig, StarfieldGenerator,
    StarfieldPresetDescriptor,
};
pub use viewport::{
    Anchor, AnchorPosition, Axis, Breakpoint, Breakpoints, ContrastPreference, FitPolicy, Fluid,
    Insets, Layout, Length, MAX_CELL_ASPECT, MAX_SCALE_PERCENT, MAX_VIEWPORT_EXTENT,
    MIN_CELL_ASPECT, MIN_SCALE_PERCENT, MediaPreferences, MediaQuery, ObjectFit, Orientation,
    ParamOverride, RangeCmp, RectPx, SceneLayoutPolicy, SceneViewport, ViewportMetrics,
    ViewportUnit, WorldFrame, place_in,
};
pub use waves::{
    WAVE_FIELD_DESCRIPTOR, WAVE_FIELD_NODE_ID, WAVE_FIELD_PRESETS, WaveFieldConfig,
    WaveFieldGenerator, WaveFieldPresetDescriptor,
};

pub use ascii_core::Error;
