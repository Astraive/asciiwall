use ascii_core::{
    AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata, MalformedReason,
};

use crate::descriptor::ResourceEstimate;
use crate::generator::{ParticleFieldGenerator, SceneGenerator, SceneRuntime};
use crate::matrix_rain::MatrixRainGenerator;
use crate::params::{MAX_SIMULATION_WORK_UNITS, SceneDimensions, SceneParameters};
use crate::resource::SceneResourceBudget;
use crate::snapshots::{
    ApprovedSnapshots, NormalizedButtonEvent, NormalizedPoint, SignalKind, SnapshotCandidates,
    SnapshotCapabilities,
};
use crate::starfield::StarfieldGenerator;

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

/// Complete caller-supplied identity and timeline inputs for deterministic scene export.
#[derive(Clone, Copy, Debug)]
pub struct ExportContext<'a> {
    parameters: SceneParameters,
    selected_start_timestamp_unix_ms: i64,
    settings_fingerprint: [u8; 32],
    font_identity: [u8; 32],
    signal_track: ExportSignalTrack<'a>,
}

/// Exact fixed-step character output paired with its caller-selected export identity.
pub struct ExportedFrame<'a, G: SceneGenerator = ParticleFieldGenerator<'static>> {
    selected_start_timestamp_unix_ms: i64,
    settings_fingerprint: [u8; 32],
    font_identity: [u8; 32],
    step_index: u64,
    signal_track: ExportSignalTrack<'a>,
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

impl ExportedFrame<'_, StarfieldGenerator<'_>> {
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
        if !generator.descriptor().deterministic_export {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        validate_signal_track(generator.descriptor(), self.signal_track)?;
        let event_count = match self.signal_track {
            ExportSignalTrack::Recorded(events) => events.len(),
            ExportSignalTrack::IdleFallback => 0,
        };

        let simulation_steps = if self.parameters.is_static() || generator.is_static() {
            0
        } else {
            step_index
        };
        let particle_count = u64::from(self.parameters.max_particles());
        let render_passes = if simulation_steps == 0 { 1_u64 } else { 2 };
        let particle_passes = render_passes.checked_add(1).ok_or(Error::SizeOverflow)?;
        let render_work = u64::try_from(dimensions.cell_count())
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(render_passes)
            .ok_or(Error::SizeOverflow)?;
        let particle_work = particle_count
            .checked_mul(particle_passes)
            .ok_or(Error::SizeOverflow)?;
        let step_work = simulation_steps
            .checked_mul(particle_count.max(1))
            .ok_or(Error::SizeOverflow)?;
        // Exact export performs one fixed step per advance. Charge the generator's checked
        // single-step bound for each step; the interactive catch-up multiplier is not applicable.
        let generator_work_per_step =
            generator.additional_work_units_per_advance(dimensions, &self.parameters, 1)?;
        let generator_work = simulation_steps
            .checked_mul(generator_work_per_step)
            .ok_or(Error::SizeOverflow)?;
        let event_work = u64::try_from(event_count)
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(2)
            .ok_or(Error::SizeOverflow)?;
        let work_units = render_work
            .checked_add(particle_work)
            .and_then(|work| work.checked_add(step_work))
            .and_then(|work| work.checked_add(generator_work))
            .and_then(|work| work.checked_add(event_work))
            .ok_or(Error::SizeOverflow)?;
        if work_units > MAX_SIMULATION_WORK_UNITS {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }

        let mut runtime = SceneRuntime::try_new(self.parameters, dimensions, generator, budget)?;
        let events: &[RecordedEvent] = match self.signal_track {
            ExportSignalTrack::Recorded(events) => events,
            ExportSignalTrack::IdleFallback => &[],
        };
        let mut next_event = 0;
        let mut pointer_position: Option<NormalizedPoint> = None;
        let capabilities = SnapshotCapabilities::new(true, true, false, false);
        runtime.advance_exact_steps_with(step_index, |current_step, button_buffer| {
            let mut button_count = 0;
            while let Some(event) = events.get(next_event) {
                if event.step_index() > current_step {
                    break;
                }
                match event.kind() {
                    RecordedEventKind::PointerPosition(position) => {
                        pointer_position = Some(position);
                    }
                    RecordedEventKind::PointerButton { button, pressed } => {
                        if button_count < button_buffer.len() {
                            button_buffer[button_count] =
                                NormalizedButtonEvent::new(button, pressed);
                            button_count += 1;
                        }
                    }
                }
                next_event += 1;
            }
            ApprovedSnapshots::filter(
                capabilities,
                SnapshotCandidates::new(
                    pointer_position,
                    Some(&button_buffer[..button_count]),
                    None,
                    None,
                ),
            )
        })?;
        Ok(ExportedFrame {
            selected_start_timestamp_unix_ms: self.selected_start_timestamp_unix_ms,
            settings_fingerprint: self.settings_fingerprint,
            font_identity: self.font_identity,
            step_index,
            signal_track: self.signal_track,
            runtime,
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
