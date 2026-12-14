use ascii_core::{
    AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata, MalformedReason,
};

use crate::clock_typography::ClockTypographyGenerator;
use crate::cube_wireframe::CubeWireframeGenerator;
use crate::descriptor::ResourceEstimate;
use crate::event_horizon::EventHorizonGenerator;
use crate::event_horizon_v2::EventHorizonV2Generator;
use crate::fire::FireGenerator;
use crate::generator::{ParticleFieldGenerator, SceneGenerator, SceneRuntime};
use crate::matrix_rain::MatrixRainGenerator;
use crate::noise_field::NoiseFieldGenerator;
use crate::params::{MAX_SIMULATION_WORK_UNITS, SceneDimensions, SceneParameters};
use crate::particle_garden::ParticleGardenGenerator;
use crate::resource::SceneResourceBudget;
use crate::snapshots::{
    ApprovedSnapshots, NormalizedButtonEvent, NormalizedPoint, SignalKind, SnapshotCandidates,
    SnapshotCapabilities,
};
use crate::solid::SolidGenerator;
use crate::starfield::StarfieldGenerator;
use crate::waves::WaveFieldGenerator;

pub const MAX_RECORDED_EVENTS: usize = 65_536;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordedEventKind {
    PointerPosition(NormalizedPoint),
    PointerButton { button: u8, pressed: bool },
}

impl RecordedEventKind {
    #[must_use]
    pub const fn signal_kind(self) -> SignalKind {
        match self {
            Self::PointerPosition(_) => SignalKind::PointerPosition,
            Self::PointerButton { .. } => SignalKind::PointerButtons,
        }
    }
}

/// One normalized synthetic event at a fixed simulation step, not a live OS event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecordedEvent {
    step_index: u64,
    kind: RecordedEventKind,
}

impl RecordedEvent {
    #[must_use]
    pub const fn new(step_index: u64, kind: RecordedEventKind) -> Self {
        Self { step_index, kind }
    }

    #[must_use]
    pub const fn step_index(self) -> u64 {
        self.step_index
    }

    #[must_use]
    pub const fn kind(self) -> RecordedEventKind {
        self.kind
    }
}

/// Caller-supplied normalized events or an explicit no-input fallback.
#[derive(Clone, Copy, Debug)]
pub enum ExportSignalTrack<'a> {
    Recorded(&'a [RecordedEvent]),
    IdleFallback,
}

impl<'a> ExportSignalTrack<'a> {
    fn events(self) -> &'a [RecordedEvent] {
        match self {
            Self::Recorded(events) => events,
            Self::IdleFallback => &[],
        }
    }
}

/// Complete caller-supplied identity and timeline inputs for deterministic scene export.
#[derive(Clone, Copy, Debug)]
pub struct ExportContext<'a> {
    parameters: SceneParameters,
    selected_start_timestamp_unix_ms: i64,
    settings_fingerprint: [u8; 32],
    font_identity: [u8; 32],
    signal_track: ExportSignalTrack<'a>,
}

/// Exact fixed-step character output with caller inputs and the producing generator descriptor.
pub struct ExportedFrame<'a, G: SceneGenerator = ParticleFieldGenerator<'static>> {
    selected_start_timestamp_unix_ms: i64,
    settings_fingerprint: [u8; 32],
    font_identity: [u8; 32],
    generator_descriptor: &'static crate::descriptor::GeneratorDescriptor,
    step_index: u64,
    signal_track: ExportSignalTrack<'a>,
    replay: ReplayCursor,
    work_per_step: u64,
    runtime: SceneRuntime<G>,
}

impl<'a, G: SceneGenerator> ExportedFrame<'a, G> {
    #[must_use]
    pub const fn parameters(&self) -> SceneParameters {
        self.runtime.parameters()
    }

    #[must_use]
    pub const fn seed_le_bytes(&self) -> [u8; 4] {
        self.runtime.parameters().seed().to_le_bytes()
    }

    #[must_use]
    pub const fn selected_start_timestamp_unix_ms(&self) -> i64 {
        self.selected_start_timestamp_unix_ms
    }

    #[must_use]
    pub const fn settings_fingerprint(&self) -> [u8; 32] {
        self.settings_fingerprint
    }

    #[must_use]
    pub const fn font_identity(&self) -> [u8; 32] {
        self.font_identity
    }

    /// Identifies the first-party implementation that produced this frame.
    #[must_use]
    pub const fn generator_descriptor(&self) -> &'static crate::descriptor::GeneratorDescriptor {
        self.generator_descriptor
    }

    #[must_use]
    pub const fn step_index(&self) -> u64 {
        self.step_index
    }

    #[must_use]
    pub const fn signal_track(&self) -> ExportSignalTrack<'a> {
        self.signal_track
    }

    #[must_use]
    pub fn cells(&self) -> &[char] {
        self.runtime.frame()
    }

    #[must_use]
    pub const fn resource_estimate(&self) -> ResourceEstimate {
        self.runtime.resource_estimate()
    }
}

impl ExportedFrame<'_, MatrixRainGenerator<'_>> {
    /// Renders the exact exported step as a color-preserving ASCII frame without replaying it.
    ///
    /// Frame metadata must agree with the font identity selected for export and the actual
    /// immutable table. Export identity and step information remain on this `ExportedFrame`.
    pub fn render_ascii_frame(
        &self,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        if metadata.glyph_table_id().as_bytes() != &self.font_identity {
            return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
        }
        self.runtime
            .render_ascii_frame(metadata, budget, cancellation)
    }
}

impl ExportedFrame<'_, NoiseFieldGenerator<'_>> {
    /// Snapshots the exact exported field without replaying or advancing it.
    ///
    /// The metadata must name both the selected export font and the generator's glyph table.
    pub fn render_ascii_frame(
        &self,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        if metadata.glyph_table_id().as_bytes() != &self.font_identity {
            return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
        }
        self.runtime
            .render_ascii_frame(metadata, budget, cancellation)
    }
}

impl ExportedFrame<'_, FireGenerator<'_>> {
    /// Snapshots the exact exported fire step without replaying or advancing it.
    ///
    /// Metadata must identify both the selected export font and the generator's glyph table.
    pub fn render_ascii_frame(
        &self,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        if metadata.glyph_table_id().as_bytes() != &self.font_identity {
            return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
        }
        self.runtime
            .render_ascii_frame(metadata, budget, cancellation)
    }
}

impl ExportedFrame<'_, ClockTypographyGenerator<'_>> {
    /// Snapshots the exact exported text or clock without replaying or advancing it.
    ///
    /// Metadata must identify both the selected export font and the generator's glyph table.
    pub fn render_ascii_frame(
        &self,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        if metadata.glyph_table_id().as_bytes() != &self.font_identity {
            return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
        }
        self.runtime
            .render_ascii_frame(metadata, budget, cancellation)
    }
}

impl ExportedFrame<'_, SolidGenerator<'_>> {
    /// Snapshots the exact exported solid fill without replaying or advancing it.
    ///
    /// Metadata must identify both the selected export font and the generator's glyph table.
    pub fn render_ascii_frame(
        &self,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        if metadata.glyph_table_id().as_bytes() != &self.font_identity {
            return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
        }
        self.runtime
            .render_ascii_frame(metadata, budget, cancellation)
    }
}

impl ExportedFrame<'_, WaveFieldGenerator<'_>> {
    /// Snapshots the exact exported wave without replaying or advancing it.
    ///
    /// Metadata must identify both the selected export font and the generator's glyph table.
    pub fn render_ascii_frame(
        &self,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        if metadata.glyph_table_id().as_bytes() != &self.font_identity {
            return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
        }
        self.runtime
            .render_ascii_frame(metadata, budget, cancellation)
    }
}

impl ExportedFrame<'_, CubeWireframeGenerator<'_>> {
    /// Snapshots the exact exported wireframe step without replaying or advancing it.
    ///
    /// Metadata must identify both the selected export font and the generator's glyph table.
    pub fn render_ascii_frame(
        &self,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        if metadata.glyph_table_id().as_bytes() != &self.font_identity {
            return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
        }
        self.runtime
            .render_ascii_frame(metadata, budget, cancellation)
    }
}

impl ExportedFrame<'_, EventHorizonGenerator<'_>> {
    /// Snapshots the exact exported Event Horizon step without replaying or advancing it.
    ///
    /// Metadata must identify both the selected export font and the generator's glyph table.
    pub fn render_ascii_frame(
        &self,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        if metadata.glyph_table_id().as_bytes() != &self.font_identity {
            return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
        }
        self.runtime
            .render_ascii_frame(metadata, budget, cancellation)
    }
}

impl ExportedFrame<'_, EventHorizonV2Generator<'_>> {
    /// Snapshots the exact exported Event Horizon v2 step without replaying or advancing it.
    ///
    /// Metadata must identify both the selected export font and the generator's glyph table.
    pub fn render_ascii_frame(
        &self,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        if metadata.glyph_table_id().as_bytes() != &self.font_identity {
            return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
        }
        self.runtime
            .render_ascii_frame(metadata, budget, cancellation)
    }
}

impl ExportedFrame<'_, ParticleGardenGenerator<'_>> {
    /// Snapshots the exact exported particle-garden step as a color-preserving ASCII frame.
    ///
    /// The metadata's glyph-table identity must match the selected export identity and the
    /// immutable table; this does not replay the simulation.
    pub fn render_ascii_frame(
        &self,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        if metadata.glyph_table_id().as_bytes() != &self.font_identity {
            return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
        }
        self.runtime
            .render_ascii_frame(metadata, budget, cancellation)
    }
}

impl ExportedFrame<'_, StarfieldGenerator<'_>> {
    /// Advances the prepared export to a later absolute fixed step without restarting replay.
    ///
    /// Each call preflights only the new simulation steps, the unconsumed event bound, and one
    /// character-grid refresh against the unchanged export work ceiling. Split longer timelines
    /// across calls; the event cursor and last approved pointer position persist between them.
    /// Repeating the current step is a no-op. A rejected target leaves state and output unchanged.
    pub fn advance_to_step(&mut self, step_index: u64) -> Result<(), Error> {
        let steps = step_index
            .checked_sub(self.step_index)
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
        if steps != 0 && self.work_per_step != 0 {
            let events = self.signal_track.events();
            let fixed_work = self.runtime.dimensions().cell_count() as u64
                + u64::from(self.runtime.parameters().max_particles())
                + (events.len() - self.replay.next_event) as u64;
            validate_export_work(fixed_work, steps, self.work_per_step)?;
            self.replay.advance(&mut self.runtime, events, steps)?;
        }
        self.step_index = step_index;
        Ok(())
    }

    /// Snapshots the exact exported starfield step as a color-preserving ASCII frame.
    ///
    /// The metadata's glyph-table identity must match both the selected export identity and the
    /// immutable table used for projection. This does not replay the simulation.
    pub fn render_ascii_frame(
        &self,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        if metadata.glyph_table_id().as_bytes() != &self.font_identity {
            return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
        }
        self.runtime
            .render_ascii_frame(metadata, budget, cancellation)
    }
}

impl<'a> ExportContext<'a> {
    /// Requires a selected timestamp and fixed identities; no clock or asset lookup is performed.
    pub fn new(
        parameters: SceneParameters,
        selected_start_timestamp_unix_ms: i64,
        settings_fingerprint: [u8; 32],
        font_identity: [u8; 32],
        signal_track: ExportSignalTrack<'a>,
    ) -> Result<Self, Error> {
        if let ExportSignalTrack::Recorded(events) = signal_track {
            if events.len() > MAX_RECORDED_EVENTS {
                return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
            }
            if events
                .windows(2)
                .any(|pair| pair[0].step_index > pair[1].step_index)
            {
                return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
            }
        }
        Ok(Self {
            parameters,
            selected_start_timestamp_unix_ms,
            settings_fingerprint,
            font_identity,
            signal_track,
        })
    }

    #[must_use]
    pub const fn parameters(self) -> SceneParameters {
        self.parameters
    }

    #[must_use]
    pub const fn seed_le_bytes(self) -> [u8; 4] {
        self.parameters.seed().to_le_bytes()
    }

    #[must_use]
    pub const fn selected_start_timestamp_unix_ms(self) -> i64 {
        self.selected_start_timestamp_unix_ms
    }

    #[must_use]
    pub const fn simulation_hz(self) -> u16 {
        self.parameters.simulation_hz()
    }

    #[must_use]
    pub const fn settings_fingerprint(self) -> [u8; 32] {
        self.settings_fingerprint
    }

    #[must_use]
    pub const fn font_identity(self) -> [u8; 32] {
        self.font_identity
    }

    #[must_use]
    pub const fn signal_track(self) -> ExportSignalTrack<'a> {
        self.signal_track
    }
    /// Replays the built-in particle field's normalized pointer-position events. Events are applied
    /// before their indexed step; same-step events retain input order, step-zero events apply before
    /// the first update, and later events are ignored for this frame. An explicit idle fallback or
    /// an empty recorded track performs no synthetic interaction.
    pub fn execute_frame(
        self,
        dimensions: SceneDimensions,
        step_index: u64,
        budget: &SceneResourceBudget,
    ) -> Result<ExportedFrame<'a>, Error> {
        self.execute_frame_with(
            dimensions,
            step_index,
            budget,
            ParticleFieldGenerator::default(),
        )
    }

    /// The generator must retain any required immutable inputs (such as MatrixRain's glyph table)
    /// for the lifetime of the returned frame. Recorded events are accepted only when that
    /// generator declares the corresponding signal; pointer position persists, while button events
    /// are presented only at their indexed step and subject to the approved-snapshot event bound.
    pub fn execute_frame_with<G: SceneGenerator>(
        self,
        dimensions: SceneDimensions,
        step_index: u64,
        budget: &SceneResourceBudget,
        generator: G,
    ) -> Result<ExportedFrame<'a, G>, Error> {
        let generator_descriptor = generator.descriptor();
        if !generator_descriptor.deterministic_export {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        validate_signal_track(generator_descriptor, self.signal_track)?;
        let events = self.signal_track.events();
        let particle_count = u64::from(
            self.parameters
                .max_particles()
                .min(generator.descriptor().limits.max_particles),
        );
        let is_static = self.parameters.is_static() || generator.is_static();
        let simulation_steps = if is_static { 0 } else { step_index };
        let export_work = generator.additional_export_work_units(dimensions, simulation_steps)?;
        let work_per_step = if is_static {
            0
        } else if export_work.is_some() {
            particle_count.max(1)
        } else {
            // Each exact replay iteration applies a single step, not an interactive catch-up.
            generator
                .additional_work_units_per_advance(dimensions, &self.parameters, 1)?
                .checked_add(particle_count.max(1))
                .ok_or(Error::SizeOverflow)?
        };
        let advances = step_index != 0 && work_per_step != 0;
        let render_passes = 1 + u64::from(advances);
        // Grid, particle and event counts are already bounded. Charge initialization, rendering
        // and both the validation and possible replay of the complete immutable event track.
        let fixed_work = ((dimensions.cell_count() as u64 + particle_count) * render_passes
            + particle_count
            + 2 * events.len() as u64)
            .checked_add(export_work.unwrap_or(0))
            .ok_or(Error::SizeOverflow)?;
        validate_export_work(fixed_work, step_index, work_per_step)?;

        let mut runtime = SceneRuntime::try_new(self.parameters, dimensions, generator, budget)?;
        let mut replay = ReplayCursor::default();
        if advances {
            replay.advance(&mut runtime, events, step_index)?;
        }
        Ok(ExportedFrame {
            selected_start_timestamp_unix_ms: self.selected_start_timestamp_unix_ms,
            settings_fingerprint: self.settings_fingerprint,
            font_identity: self.font_identity,
            generator_descriptor,
            step_index,
            signal_track: self.signal_track,
            replay,
            work_per_step,
            runtime,
        })
    }
}

fn validate_export_work(fixed_work: u64, steps: u64, work_per_step: u64) -> Result<(), Error> {
    let work = steps
        .checked_mul(work_per_step)
        .and_then(|step_work| fixed_work.checked_add(step_work))
        .ok_or(Error::SizeOverflow)?;
    if work > MAX_SIMULATION_WORK_UNITS {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }
    Ok(())
}

#[derive(Default)]
struct ReplayCursor {
    next_event: usize,
    pointer_position: Option<NormalizedPoint>,
}

impl ReplayCursor {
    fn advance<G: SceneGenerator>(
        &mut self,
        runtime: &mut SceneRuntime<G>,
        events: &[RecordedEvent],
        steps: u64,
    ) -> Result<(), Error> {
        let capabilities = SnapshotCapabilities::new(true, true, false, false);
        runtime.advance_exact_steps_with(steps, |current_step, button_buffer| {
            let mut button_count = 0;
            while let Some(event) = events.get(self.next_event) {
                if event.step_index() > current_step {
                    break;
                }
                match event.kind() {
                    RecordedEventKind::PointerPosition(position) => {
                        self.pointer_position = Some(position);
                    }
                    RecordedEventKind::PointerButton { button, pressed } => {
                        if button_count < button_buffer.len() {
                            button_buffer[button_count] =
                                NormalizedButtonEvent::new(button, pressed);
                            button_count += 1;
                        }
                    }
                }
                self.next_event += 1;
            }
            ApprovedSnapshots::filter(
                capabilities,
                SnapshotCandidates::new(
                    self.pointer_position,
                    Some(&button_buffer[..button_count]),
                    None,
                    None,
                ),
            )
        })
    }
}

fn validate_signal_track(
    descriptor: &'static crate::descriptor::GeneratorDescriptor,
    track: ExportSignalTrack<'_>,
) -> Result<(), Error> {
    let ExportSignalTrack::Recorded(events) = track else {
        return Ok(());
    };
    for event in events {
        if !descriptor
            .supported_signals
            .contains(&event.kind.signal_kind())
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
    }
    Ok(())
}
