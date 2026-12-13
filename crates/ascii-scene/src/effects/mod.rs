//! First-party bounded character-frame effect operators.

mod bloom;
mod cell_displacement;
mod click_reactions;
mod color_waves;
pub(crate) mod composite;
mod density_modulation;
mod glitch;
mod glyph_color;
mod glyph_substitution;
mod particle_overlay;
mod pixel_noise;
mod pointer_reactions;
mod scanlines;
pub mod trails;
mod vignette;
mod window_reactions;

pub use bloom::{
    BLOOM_BYTES_PER_PIXEL, BLOOM_DESCRIPTOR, BLOOM_PRESETS, BLOOM_THRESHOLD, BloomCapability,
    BloomConfig, BloomDescriptor, BloomDisposition, BloomPlan, BloomPresetDescriptor, BloomState,
    DEFAULT_BLOOM_STRENGTH, MAX_BLOOM_DIMENSION, MAX_BLOOM_LEVELS, MAX_BLOOM_STRENGTH,
};
pub use cell_displacement::{
    CELL_DISPLACEMENT_BYTES_PER_CELL, CELL_DISPLACEMENT_DESCRIPTOR, CELL_DISPLACEMENT_MAX_OFFSET,
    CELL_DISPLACEMENT_PRESETS, CellDisplacementConfig, CellDisplacementDescriptor,
    CellDisplacementPresetDescriptor, apply_cell_displacement, displacement_at,
};
pub use click_reactions::{
    CLICK_REACTIONS_BYTES_PER_CELL, CLICK_REACTIONS_DESCRIPTOR, CLICK_REACTIONS_PRESETS,
    ClickEvent, ClickMode, ClickReactionStats, ClickReactions, ClickReactionsConfig,
    ClickReactionsDescriptor, ClickReactionsParams, ClickReactionsPresetDescriptor,
    MAX_ACTIVE_LIMIT, MAX_BURST_PARTICLES, MAX_GLOBAL_PARTICLES, MIN_BURST_PARTICLES,
    REDUCED_MOTION_MAX_DURATION_MS, REDUCED_MOTION_MAX_STRENGTH_MILLI,
};
pub use color_waves::{
    COLOR_WAVES_BYTES_PER_CELL, COLOR_WAVES_DESCRIPTOR, COLOR_WAVES_MAX_FREQUENCY,
    COLOR_WAVES_MAX_SPEED, COLOR_WAVES_PRESETS, ColorWavesConfig, ColorWavesDescriptor,
    ColorWavesPresetDescriptor, MAX_PALETTE_COLORS, apply_color_waves, wave_time_ms,
};
pub use composite::{
    COMPOSITE_PRESETS, COMPOSITE_RESET, CompositePresetDescriptor, GLYPH_COVERAGE_THRESHOLD,
    OPACITY_ONE_Q8, composite_cell, composite_frames, opacity_to_q8,
};
pub use density_modulation::{
    DENSITY_DEFAULT_RAMP, DENSITY_MODULATION_BYTES_PER_CELL, DENSITY_MODULATION_DESCRIPTOR,
    DENSITY_MODULATION_PRESETS, DENSITY_TABLE_MAX_GLYPHS, DensityModulationConfig,
    DensityModulationDescriptor, DensityModulationPresetDescriptor, DensityTable,
    apply_density_modulation,
};
pub use glitch::{
    GLITCH_BYTES_PER_CELL, GLITCH_DESCRIPTOR, GLITCH_GLYPHS, GLITCH_PRESETS, GlitchBurst,
    GlitchConfig, GlitchDescriptor, GlitchPresetDescriptor, INTERVAL_MAX_MS, INTERVAL_MIN_MS,
    MAX_AFFECTED_CELLS, MAX_BURST_MS, MAX_DISPLACEMENT_CELLS, active_burst, apply_glitch,
    burst_for_slot, burst_len_ms,
};
pub use glyph_color::{
    GLYPH_COLOR_BYTES_PER_CELL, GLYPH_COLOR_DESCRIPTOR, GLYPH_COLOR_PRESETS, GlyphColorConfig,
    GlyphColorDescriptor, GlyphColorPresetDescriptor, apply_glyph_color,
};
pub use glyph_substitution::{
    GLYPH_SUBSTITUTION_BYTES_PER_CELL, GLYPH_SUBSTITUTION_DESCRIPTOR, GLYPH_SUBSTITUTION_PRESETS,
    GlyphSubstitutionConfig, GlyphSubstitutionDescriptor, GlyphSubstitutionLookup,
    GlyphSubstitutionPresetDescriptor, MAX_REPLACEMENT_GLYPHS, SUBSTITUTION_STEPS_PER_SECOND,
    apply_glyph_substitution, substitution_step,
};
pub use particle_overlay::{
    MAX_DRIFT_CELLS_PER_SECOND, MAX_EMISSION_PER_SECOND, MAX_LIFETIME_MS, MAX_PARTICLE_GLYPHS,
    MIN_LIFETIME_MS, OverlayParticle, PARTICLE_OVERLAY_BYTES_PER_CELL,
    PARTICLE_OVERLAY_BYTES_PER_PARTICLE, PARTICLE_OVERLAY_DESCRIPTOR, PARTICLE_OVERLAY_PRESETS,
    ParticleOverlayConfig, ParticleOverlayDescriptor, ParticleOverlayLookup,
    ParticleOverlayPresetDescriptor, apply_particle_overlay, live_particles,
};
pub use pixel_noise::{
    NOISE_STEPS_PER_SECOND, NoiseRecord, PIXEL_NOISE_BYTES_PER_CELL, PIXEL_NOISE_DESCRIPTOR,
    PIXEL_NOISE_MAX_STRENGTH_MILLI, PIXEL_NOISE_PRESETS, PixelNoiseConfig, PixelNoiseDescriptor,
    PixelNoisePresetDescriptor, ScreenshotNoise, apply_pixel_noise, noise_step, screenshot_noise,
};
pub use pointer_reactions::{
    MAX_CATCHUP_TICKS, POINTER_REACTIONS_BYTES_PER_CELL, POINTER_REACTIONS_DESCRIPTOR,
    POINTER_REACTIONS_MAX_OFFSET, POINTER_REACTIONS_MAX_RADIUS, POINTER_REACTIONS_MAX_REVEAL_MS,
    POINTER_REACTIONS_MAX_SIM_HZ, POINTER_REACTIONS_MAX_SMOOTHING_MS,
    POINTER_REACTIONS_MAX_STRENGTH, POINTER_REACTIONS_MIN_RADIUS, POINTER_REACTIONS_PRESETS,
    POINTER_REACTIONS_REVEAL_MASK_BYTES_PER_CELL, PointerReactionMode, PointerReactionState,
    PointerReactionsConfig, PointerReactionsDescriptor, PointerReactionsParams,
    PointerReactionsPresetDescriptor, PointerReactionsStats, ReactionSample,
};
pub use scanlines::{
    SCANLINES_DESCRIPTOR, SCANLINES_MAX_DPI_SCALE_PERCENT, SCANLINES_MAX_STRENGTH,
    SCANLINES_PRESETS, ScanlinesConfig, ScanlinesDescriptor, ScanlinesPresetDescriptor,
    apply_scanlines,
};
pub use vignette::{
    MAX_VIGNETTE_DIMENSION, MAX_VIGNETTE_PIXELS, VIGNETTE_BYTES_PER_PIXEL, VIGNETTE_DESCRIPTOR,
    VIGNETTE_GENTLE_STRENGTH, VIGNETTE_INNER_RADIUS, VIGNETTE_PRESETS, VignetteConfig,
    VignetteDescriptor, VignettePresetDescriptor, apply_vignette, apply_vignette_in_place,
};
pub use window_reactions::{
    LifecycleKind, WINDOW_REACTIONS_DESCRIPTOR, WINDOW_REACTIONS_FORCE_CLAMP,
    WINDOW_REACTIONS_MAX_BYTES_PER_CELL, WINDOW_REACTIONS_MAX_COORDINATE,
    WINDOW_REACTIONS_MAX_DECAY_MS, WINDOW_REACTIONS_MAX_EVENTS_PER_STEP,
    WINDOW_REACTIONS_MAX_MARGIN_CELLS, WINDOW_REACTIONS_MAX_RIPPLES,
    WINDOW_REACTIONS_MAX_STRENGTH_MILLI, WINDOW_REACTIONS_MAX_WINDOWS, WINDOW_REACTIONS_PRESETS,
    WindowFeed, WindowLifecycleEvent, WindowMode, WindowObstacle, WindowReactions,
    WindowReactionsConfig, WindowReactionsDescriptor, WindowReactionsPresetDescriptor,
    WindowReactionsStats, WindowRect, WindowStepInput,
};
