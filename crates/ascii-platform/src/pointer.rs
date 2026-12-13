//! Consent-gated, bounded pointer interaction normalization.
//!
//! Only normalized scene positions and known button transitions are retained. Host coordinates are
//! consumed immediately through the current output topology and are never logged or stored.

use ascii_core::coordinates::{DesktopLogicalPoint, TopologySnapshot};
use ascii_core::{Generation, MonitorId};

use crate::Confidence;

/// Maximum button transitions retained between simulation-step drains.
pub const MAX_POINTER_TRANSITIONS: usize = 32;

/// Bounded normalized scene location in Q0.16 coordinates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PointerLocation {
    x_q16: u16,
    y_q16: u16,
}

impl PointerLocation {
    #[must_use]
    pub const fn new(x_q16: u16, y_q16: u16) -> Self {
        Self { x_q16, y_q16 }
    }

    #[must_use]
    pub const fn x_q16(self) -> u16 {
        self.x_q16
    }

    #[must_use]
    pub const fn y_q16(self) -> u16 {
        self.y_q16
    }
}

/// Known passive mouse button; unknown/native-specific values are never retained.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum PointerButton {
    Left = 1,
    Right = 2,
    Middle = 4,
    Auxiliary1 = 8,
    Auxiliary2 = 16,
}

const BUTTONS: [PointerButton; 5] = [
    PointerButton::Left,
    PointerButton::Right,
    PointerButton::Middle,
    PointerButton::Auxiliary1,
    PointerButton::Auxiliary2,
];

/// Event kinds exposed by the interaction consumer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PointerEventKind {
    PointerMoved,
    ButtonPressed,
    ButtonReleased,
    PointerEnteredOutput,
    PointerLeftOutput,
    FeedUnavailable,
}

/// Distinguishes consented system input from a synthetic editor-local preview.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PointerInputSource {
    GlobalObserver,
    PreviewOnly,
}

/// Privacy-minimal interaction event. Position is always normalized scene-space data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PointerEvent {
    pub kind: PointerEventKind,
    pub observed_at_ms: u64,
    pub output: Option<MonitorId>,
    pub position: Option<PointerLocation>,
    pub button: Option<PointerButton>,
    pub confidence: Confidence,
    pub source: PointerInputSource,
}

/// One simulation-step snapshot. Motion is latest-only; button changes retain arrival order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PointerStep {
    pub position: Option<PointerLocation>,
    pub output: Option<MonitorId>,
    pub motion_event: Option<PointerEvent>,
    pub transitions: [Option<PointerEvent>; MAX_POINTER_TRANSITIONS],
    pub transition_count: usize,
    pub preview_only: bool,
}

/// Bounded reducer for consented global input and synthetic preview input.
pub struct PointerInteraction {
    global_enabled: bool,
    preview_only: bool,
    barrier_ms: u64,
    preview_barrier_ms: u64,
    output: Option<MonitorId>,
    position: Option<PointerLocation>,
    latest_motion: Option<PointerEvent>,
    transitions: [Option<PointerEvent>; MAX_POINTER_TRANSITIONS],
    transition_count: usize,
    buttons: u8,
    last_event_ms: u64,
    preview_last_event_ms: u64,
}

impl Default for PointerInteraction {
    fn default() -> Self {
        Self::new()
    }
}

impl PointerInteraction {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            global_enabled: false,
            preview_only: false,
            barrier_ms: 0,
            preview_barrier_ms: 0,
            output: None,
            position: None,
            latest_motion: None,
            transitions: [None; MAX_POINTER_TRANSITIONS],
            transition_count: 0,
            buttons: 0,
            last_event_ms: 0,
            preview_last_event_ms: 0,
        }
    }

    /// Start a fresh global-feed clock epoch or revoke the feed at a monotonic boundary.
    pub fn set_global_enabled(&mut self, enabled: bool, barrier_ms: u64) {
        if enabled {
            self.begin_global_epoch(barrier_ms);
            self.global_enabled = true;
        } else {
            self.unavailable(barrier_ms, PointerInputSource::GlobalObserver);
            self.global_enabled = false;
        }
        self.preview_only = false;
    }

    fn begin_global_epoch(&mut self, barrier_ms: u64) {
        self.barrier_ms = barrier_ms;
        self.last_event_ms = barrier_ms;
        self.clear_interaction();
    }

    /// Reset interaction state at a lifecycle boundary.
    pub fn clear(&mut self, barrier_ms: u64) {
        self.barrier_ms = self.barrier_ms.max(barrier_ms);
        self.last_event_ms = self.last_event_ms.max(self.barrier_ms);
        self.clear_interaction();
    }

    fn clear_interaction(&mut self) {
        self.clear_spatial();
        self.transitions.fill(None);
        self.transition_count = 0;
        self.buttons = 0;
    }

    fn clear_spatial(&mut self) {
        self.output = None;
        self.position = None;
        self.latest_motion = None;
        self.preview_only = false;
    }

    fn source_barrier(&self, source: PointerInputSource) -> u64 {
        match source {
            PointerInputSource::GlobalObserver => self.barrier_ms,
            PointerInputSource::PreviewOnly => self.preview_barrier_ms,
        }
    }

    fn source_last_event(&self, source: PointerInputSource) -> u64 {
        match source {
            PointerInputSource::GlobalObserver => self.last_event_ms,
            PointerInputSource::PreviewOnly => self.preview_last_event_ms,
        }
    }

    fn set_source_time(&mut self, source: PointerInputSource, time_ms: u64) {
        match source {
            PointerInputSource::GlobalObserver => self.last_event_ms = time_ms,
            PointerInputSource::PreviewOnly => self.preview_last_event_ms = time_ms,
        }
    }

    /// Consume one absolute host point by coordinates, deliberately ignoring host adapter display IDs.
    /// Missing, stale, or unmappable samples clear interaction and never create a scene position.
    pub fn observe_global_position<const N: usize>(
        &mut self,
        observed_at_ms: u64,
        x: i32,
        y: i32,
        confidence: Confidence,
        topology: &TopologySnapshot<N>,
        current_generation: Generation,
    ) -> bool {
        if !self.global_enabled {
            return false;
        }
        if observed_at_ms < self.barrier_ms {
            return false;
        }
        if !topology.generation().is_current(current_generation) {
            self.unavailable(observed_at_ms, PointerInputSource::GlobalObserver);
            return false;
        }
        let Ok(point) = DesktopLogicalPoint::new(f64::from(x), f64::from(y)) else {
            self.unavailable(observed_at_ms, PointerInputSource::GlobalObserver);
            return false;
        };
        let Ok(route) = topology.route_desktop_point(point, current_generation) else {
            self.unavailable(observed_at_ms, PointerInputSource::GlobalObserver);
            return false;
        };
        let Some(output) = route.outputs().next() else {
            self.unavailable(observed_at_ms, PointerInputSource::GlobalObserver);
            return false;
        };
        let Ok(transform) = topology.output_transform(output, current_generation) else {
            self.unavailable(observed_at_ms, PointerInputSource::GlobalObserver);
            return false;
        };
        let Ok(scene) = transform.desktop_to_scene(current_generation, point) else {
            self.unavailable(observed_at_ms, PointerInputSource::GlobalObserver);
            return false;
        };
        self.accept_position(
            observed_at_ms,
            output,
            PointerLocation::new(q16(scene.x()), q16(scene.y())),
            confidence,
            PointerInputSource::GlobalObserver,
        )
    }

    /// Inject normalized editor-local preview input without enabling global observation.
    pub fn preview_position(
        &mut self,
        observed_at_ms: u64,
        output: MonitorId,
        position: PointerLocation,
    ) -> bool {
        if self.global_enabled
            || observed_at_ms < self.preview_barrier_ms
            || observed_at_ms < self.preview_last_event_ms
        {
            return false;
        }
        self.accept_position(
            observed_at_ms,
            output,
            position,
            Confidence::High,
            PointerInputSource::PreviewOnly,
        )
    }

    /// Reconcile the current known button state, recovering missed releases on the next sample.
    pub fn observe_buttons(
        &mut self,
        observed_at_ms: u64,
        buttons: u8,
        confidence: Confidence,
        source: PointerInputSource,
    ) -> bool {
        if (source == PointerInputSource::GlobalObserver && !self.global_enabled)
            || (source == PointerInputSource::PreviewOnly && self.global_enabled)
            || observed_at_ms < self.source_barrier(source)
            || observed_at_ms < self.source_last_event(source)
            || buttons & !0x1f != 0
        {
            return false;
        }
        for button in BUTTONS {
            let mask = button as u8;
            let before = self.buttons & mask != 0;
            let after = buttons & mask != 0;
            if before != after {
                let kind = if after {
                    PointerEventKind::ButtonPressed
                } else {
                    PointerEventKind::ButtonReleased
                };
                if !self.push_transition(PointerEvent {
                    kind,
                    observed_at_ms,
                    output: self.output,
                    position: self.position,
                    button: Some(button),
                    confidence,
                    source,
                }) {
                    self.unavailable(observed_at_ms, source);
                    return false;
                }
            }
        }
        self.buttons = buttons;
        self.set_source_time(source, observed_at_ms);
        true
    }

    /// Discard uncertain button history without clearing a position from a healthy feed.
    pub fn forget_buttons(&mut self) {
        self.buttons = 0;
        let mut kept = 0;
        for index in 0..self.transition_count {
            let event = self.transitions[index];
            if event.is_some_and(|event| event.button.is_none()) {
                self.transitions[kept] = event;
                kept += 1;
            }
        }
        self.transitions[kept..self.transition_count].fill(None);
        self.transition_count = kept;
    }

    /// Marks the feed unavailable and removes all stale spatial/button state.
    pub fn unavailable(&mut self, observed_at_ms: u64, source: PointerInputSource) {
        let observed_at_ms = observed_at_ms
            .max(self.source_last_event(source))
            .max(self.source_barrier(source));
        self.clear_interaction();
        match source {
            PointerInputSource::GlobalObserver => {
                self.barrier_ms = observed_at_ms;
                self.last_event_ms = observed_at_ms;
            }
            PointerInputSource::PreviewOnly => {
                self.preview_barrier_ms = observed_at_ms;
                self.preview_last_event_ms = observed_at_ms;
            }
        }
        self.latest_motion = Some(PointerEvent {
            kind: PointerEventKind::FeedUnavailable,
            observed_at_ms,
            output: None,
            position: None,
            button: None,
            confidence: Confidence::Unknown,
            source,
        });
    }
    /// Copy the current input state without consuming transitions, for a pending simulation step.
    #[must_use]
    pub fn pending_step(&self) -> PointerStep {
        let mut transitions = [None; MAX_POINTER_TRANSITIONS];
        transitions[..self.transition_count]
            .copy_from_slice(&self.transitions[..self.transition_count]);
        PointerStep {
            position: self.position,
            output: self.output,
            motion_event: self.latest_motion,
            transitions,
            transition_count: self.transition_count,
            preview_only: self.preview_only,
        }
    }

    /// Consume retained transitions only after the scene has performed a simulation step.
    pub fn consume_step(&mut self) {
        self.transition_count = 0;
        self.transitions.fill(None);
        self.latest_motion = None;
    }

    /// Drain once per simulation step; repeated host motion never increases simulation frequency.
    pub fn take_step(&mut self) -> PointerStep {
        let step = self.pending_step();
        self.consume_step();
        step
    }

    #[must_use]
    pub const fn global_enabled(&self) -> bool {
        self.global_enabled
    }

    fn accept_position(
        &mut self,
        observed_at_ms: u64,
        output: MonitorId,
        position: PointerLocation,
        confidence: Confidence,
        source: PointerInputSource,
    ) -> bool {
        if observed_at_ms < self.source_last_event(source) {
            return false;
        }
        let teleported = self.output == Some(output)
            && self
                .position
                .is_some_and(|previous| is_teleport(previous, position));
        if teleported {
            let left = PointerEvent {
                kind: PointerEventKind::PointerLeftOutput,
                observed_at_ms,
                output: Some(output),
                position: None,
                button: None,
                confidence,
                source,
            };
            if !self.push_transition(left) {
                self.unavailable(observed_at_ms, source);
                return false;
            }
            self.output = None;
            self.position = None;
        }
        if let Some(previous) = self.output
            && previous != output
        {
            if !self.push_transition(PointerEvent {
                kind: PointerEventKind::PointerLeftOutput,
                observed_at_ms,
                output: Some(previous),
                position: None,
                button: None,
                confidence,
                source,
            }) {
                self.unavailable(observed_at_ms, source);
                return false;
            }
            self.output = None;
            self.position = None;
        }
        if self.output != Some(output)
            && !self.push_transition(PointerEvent {
                kind: PointerEventKind::PointerEnteredOutput,
                observed_at_ms,
                output: Some(output),
                position: Some(position),
                button: None,
                confidence,
                source,
            })
        {
            self.unavailable(observed_at_ms, source);
            return false;
        }
        self.output = Some(output);
        self.position = Some(position);
        self.preview_only = source == PointerInputSource::PreviewOnly;
        self.latest_motion = Some(PointerEvent {
            kind: PointerEventKind::PointerMoved,
            observed_at_ms,
            output: Some(output),
            position: Some(position),
            button: None,
            confidence,
            source,
        });
        self.set_source_time(source, observed_at_ms);
        true
    }
    fn push_transition(&mut self, event: PointerEvent) -> bool {
        if self.transition_count == MAX_POINTER_TRANSITIONS {
            return false;
        }
        self.transitions[self.transition_count] = Some(event);
        self.transition_count += 1;
        true
    }
}

/// Position evidence carried by a raw host pointer sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HostPointerPosition {
    /// Absolute signed desktop logical coordinates (for example a sampled cursor position).
    Absolute { x: f64, y: f64 },
    /// Relative device motion only (for example raw mouse deltas). It never implies a global
    /// cursor position and is not converted into one.
    RelativeOnly { dx: i32, dy: i32 },
    /// No position was observed.
    Unknown,
}

/// Raw host pointer event kinds before normalization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostPointerKind {
    Moved,
    ButtonPressed,
    ButtonReleased,
    EnteredOutput,
    LeftOutput,
    FeedUnavailable,
}

/// One host pointer sample stamped with the topology generation it was captured under.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HostPointerEvent {
    pub kind: HostPointerKind,
    pub observed_at_ms: u64,
    /// Topology generation the adapter used when it captured the sample.
    pub generation: Generation,
    /// Output the adapter attributed the sample to, when known.
    pub output: Option<MonitorId>,
    pub position: HostPointerPosition,
    pub button: Option<PointerButton>,
    pub confidence: Confidence,
    pub source: PointerInputSource,
}

/// Normalizes one host event through one output transform.
///
/// Returns `None` (never a guessed location) when the event's generation differs from the
/// transform's, the event names another output, a motion/enter event has no absolute position
/// (relative raw motion is not a global cursor position) or maps outside the output's content,
/// or a button event lacks its button. Button and leave events with unknown or unmappable
/// positions keep `position: None` instead of inventing a scene location.
#[must_use]
pub fn normalize_pointer(
    event: HostPointerEvent,
    transform: &ascii_core::coordinates::OutputTransform,
) -> Option<PointerEvent> {
    let generation = transform.generation();
    if event.generation != generation {
        return None;
    }
    let output = transform.monitor_id();
    if event.output.is_some_and(|reported| reported != output) {
        return None;
    }
    let mapped = match event.position {
        HostPointerPosition::Absolute { x, y } => DesktopLogicalPoint::new(x, y)
            .ok()
            .and_then(|point| transform.desktop_to_scene(generation, point).ok())
            .map(|scene| PointerLocation::new(q16(scene.x()), q16(scene.y()))),
        HostPointerPosition::RelativeOnly { .. } | HostPointerPosition::Unknown => None,
    };
    let kind = match event.kind {
        HostPointerKind::Moved => {
            mapped?;
            PointerEventKind::PointerMoved
        }
        HostPointerKind::EnteredOutput => {
            mapped?;
            PointerEventKind::PointerEnteredOutput
        }
        HostPointerKind::ButtonPressed => {
            event.button?;
            PointerEventKind::ButtonPressed
        }
        HostPointerKind::ButtonReleased => {
            event.button?;
            PointerEventKind::ButtonReleased
        }
        HostPointerKind::LeftOutput => PointerEventKind::PointerLeftOutput,
        HostPointerKind::FeedUnavailable => {
            return Some(PointerEvent {
                kind: PointerEventKind::FeedUnavailable,
                observed_at_ms: event.observed_at_ms,
                output: None,
                position: None,
                button: None,
                confidence: Confidence::Unknown,
                source: event.source,
            });
        }
    };
    Some(PointerEvent {
        kind,
        observed_at_ms: event.observed_at_ms,
        output: Some(output),
        position: if kind == PointerEventKind::PointerLeftOutput {
            None
        } else {
            mapped
        },
        button: match kind {
            PointerEventKind::ButtonPressed | PointerEventKind::ButtonReleased => event.button,
            _ => None,
        },
        confidence: event.confidence,
        source: event.source,
    })
}

fn is_teleport(previous: PointerLocation, next: PointerLocation) -> bool {
    let dx = u64::from(previous.x_q16.abs_diff(next.x_q16));
    let dy = u64::from(previous.y_q16.abs_diff(next.y_q16));
    dx * dx + dy * dy > 32_768_u64 * 32_768
}

fn q16(value: f64) -> u16 {
    (value.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16
}

#[cfg(test)]
mod tests {
    use super::*;
    use ascii_core::coordinates::{
        CharacterGrid, DesktopLogicalRect, DisplayRoutingMode, FitMode, FittedContent,
        OutputGeometry, OutputRotation, OutputScale, SceneRect, SurfaceRect, TopologySnapshot,
    };

    fn topology(generation: Generation) -> TopologySnapshot<2> {
        let make = |id, left| {
            let desktop = DesktopLogicalRect::new(f64::from(left), 0.0, 100.0, 100.0).unwrap();
            let surface = SurfaceRect::new(0.0, 0.0, 100.0, 100.0).unwrap();
            let scene = SceneRect::new(0.0, 0.0, 1.0, 1.0).unwrap();
            let fitted = FittedContent::new(surface, scene, FitMode::Stretch).unwrap();
            OutputGeometry::new(
                MonitorId::new([id; 16]).unwrap(),
                desktop,
                OutputScale::new(1.0, 1.0).unwrap(),
                OutputRotation::None,
                fitted,
                CharacterGrid::new(100, 100).unwrap(),
            )
            .unwrap()
        };
        TopologySnapshot::new(
            generation,
            DisplayRoutingMode::PerDisplay,
            &[make(1, 0), make(2, 100)],
        )
        .unwrap()
    }

    #[test]
    fn thousand_hz_motion_coalesces_to_last_position_per_step() {
        let generation = Generation::from_value(4);
        let topology = topology(generation);
        let mut pointer = PointerInteraction::new();
        pointer.set_global_enabled(true, 10);
        // Exercise a high-rate local-motion path without triggering teleport detection.
        for tick in 10..=1009 {
            assert!(pointer.observe_global_position(
                tick,
                50 + (tick % 5) as i32,
                50,
                Confidence::High,
                &topology,
                generation,
            ));
        }
        let step = pointer.take_step();
        assert_eq!(
            step.position,
            Some(PointerLocation::new(q16(54.0 / 100.0), q16(0.5)))
        );
        assert!(step.transition_count <= 2);
        assert!(pointer.take_step().transition_count == 0);
    }

    #[test]
    fn output_change_keeps_held_button_state_and_stale_generation_never_maps() {
        let generation = Generation::from_value(3);
        let topology = topology(generation);
        let mut pointer = PointerInteraction::new();
        pointer.set_global_enabled(true, 0);
        assert!(pointer.observe_global_position(
            1,
            50,
            50,
            Confidence::High,
            &topology,
            generation
        ));
        assert!(pointer.observe_buttons(
            1,
            1,
            Confidence::High,
            PointerInputSource::GlobalObserver
        ));
        assert!(pointer.observe_global_position(
            2,
            150,
            50,
            Confidence::High,
            &topology,
            generation
        ));
        let step = pointer.take_step();
        assert_eq!(step.transition_count, 4);
        assert_eq!(
            step.transitions[1].unwrap().kind,
            PointerEventKind::ButtonPressed
        );
        assert_eq!(
            step.transitions[2].unwrap().kind,
            PointerEventKind::PointerLeftOutput
        );
        assert_eq!(
            step.transitions[3].unwrap().kind,
            PointerEventKind::PointerEnteredOutput
        );
        assert!(!pointer.observe_global_position(
            3,
            50,
            50,
            Confidence::High,
            &topology,
            Generation::from_value(4)
        ));
        assert_eq!(pointer.take_step().position, None);
    }

    #[test]
    fn stale_barrier_and_unknown_desktop_position_do_not_map_to_scene() {
        let generation = Generation::from_value(8);
        let topology = topology(generation);
        let mut pointer = PointerInteraction::new();
        pointer.set_global_enabled(true, 10);
        assert!(!pointer.observe_global_position(
            9,
            50,
            50,
            Confidence::High,
            &topology,
            generation,
        ));
        assert_eq!(pointer.take_step().position, None);
        assert!(!pointer.observe_global_position(
            11,
            250,
            50,
            Confidence::High,
            &topology,
            generation,
        ));
        let step = pointer.take_step();
        assert_eq!(step.position, None);
        assert_eq!(
            step.motion_event.unwrap().kind,
            PointerEventKind::FeedUnavailable,
        );
    }

    #[test]
    fn same_output_teleport_resets_spatial_state_but_preserves_button_edges() {
        let mut pointer = PointerInteraction::new();
        let output = MonitorId::new([1; 16]).unwrap();
        assert!(pointer.preview_position(1, output, PointerLocation::new(0, 0)));
        assert!(pointer.observe_buttons(
            1,
            PointerButton::Left as u8,
            Confidence::High,
            PointerInputSource::PreviewOnly,
        ));
        assert!(pointer.preview_position(2, output, PointerLocation::new(u16::MAX, u16::MAX)));
        let step = pointer.take_step();
        assert_eq!(
            step.position,
            Some(PointerLocation::new(u16::MAX, u16::MAX))
        );
        assert_eq!(step.transition_count, 4);
        assert_eq!(
            step.transitions[1].unwrap().kind,
            PointerEventKind::ButtonPressed
        );
        assert_eq!(
            step.transitions[2].unwrap().kind,
            PointerEventKind::PointerLeftOutput
        );
        assert_eq!(
            step.transitions[3].unwrap().kind,
            PointerEventKind::PointerEnteredOutput
        );
        assert!(pointer.observe_buttons(3, 0, Confidence::High, PointerInputSource::PreviewOnly));
        let release = pointer.take_step();
        assert_eq!(release.transition_count, 1);
        assert_eq!(
            release.transitions[0].unwrap().kind,
            PointerEventKind::ButtonReleased
        );
    }

    #[test]
    fn preview_is_available_without_consent_but_rejected_during_global_observation() {
        let mut pointer = PointerInteraction::new();
        pointer.set_global_enabled(true, 0);
        assert!(!pointer.preview_position(
            1,
            MonitorId::new([1; 16]).unwrap(),
            PointerLocation::new(1, 2)
        ));
        pointer.set_global_enabled(false, 2);
        assert!(!pointer.observe_global_position(
            3,
            50,
            50,
            Confidence::High,
            &topology(Generation::INITIAL),
            Generation::INITIAL
        ));
        assert!(pointer.preview_position(
            3,
            MonitorId::new([1; 16]).unwrap(),
            PointerLocation::new(100, 200)
        ));
        let step = pointer.take_step();
        assert!(step.preview_only);
        assert_eq!(step.position, Some(PointerLocation::new(100, 200)));
        assert!(!pointer.global_enabled());
    }

    #[test]
    fn preview_button_edges_are_isolated_from_global_observation() {
        let mut pointer = PointerInteraction::new();
        pointer.set_global_enabled(true, 0);
        assert!(!pointer.observe_buttons(
            1,
            PointerButton::Left as u8,
            Confidence::High,
            PointerInputSource::PreviewOnly,
        ));
        assert_eq!(pointer.pending_step().transition_count, 0);
        pointer.set_global_enabled(false, 2);
        assert!(pointer.observe_buttons(
            3,
            PointerButton::Left as u8,
            Confidence::High,
            PointerInputSource::PreviewOnly,
        ));
        let step = pointer.take_step();
        assert_eq!(step.transition_count, 1);
        assert_eq!(
            step.transitions[0].unwrap().source,
            PointerInputSource::PreviewOnly
        );
        assert_eq!(
            step.transitions[0].unwrap().kind,
            PointerEventKind::ButtonPressed
        );
    }

    #[test]
    fn preview_clock_remains_independent_after_high_timestamp_global_revocation() {
        let generation = Generation::from_value(3);
        let topology = topology(generation);
        let output = MonitorId::new([1; 16]).unwrap();
        let mut pointer = PointerInteraction::new();
        pointer.set_global_enabled(true, 10_000);
        assert!(pointer.observe_global_position(
            10_001,
            50,
            50,
            Confidence::High,
            &topology,
            generation,
        ));
        assert!(pointer.observe_buttons(
            10_001,
            PointerButton::Left as u8,
            Confidence::High,
            PointerInputSource::GlobalObserver,
        ));
        pointer.set_global_enabled(false, 20_000);
        assert!(pointer.preview_position(1, output, PointerLocation::new(123, 456)));
        assert!(pointer.observe_buttons(
            2,
            PointerButton::Left as u8,
            Confidence::High,
            PointerInputSource::PreviewOnly,
        ));
        assert!(!pointer.preview_position(0, output, PointerLocation::new(7, 8)));
        assert!(!pointer.observe_buttons(1, 0, Confidence::High, PointerInputSource::PreviewOnly,));
        let step = pointer.take_step();
        assert!(step.preview_only);
        assert_eq!(step.position, Some(PointerLocation::new(123, 456)));
        assert_eq!(
            step.transitions[1].unwrap().source,
            PointerInputSource::PreviewOnly
        );
        assert_eq!(
            step.transitions[1].unwrap().kind,
            PointerEventKind::ButtonPressed
        );
    }

    #[test]
    fn global_reenable_starts_new_clock_epoch_without_resetting_preview_clock() {
        let generation = Generation::from_value(3);
        let topology = topology(generation);
        let output = MonitorId::new([1; 16]).unwrap();
        let mut pointer = PointerInteraction::new();
        pointer.set_global_enabled(true, 20_000);
        assert!(pointer.observe_global_position(
            20_001,
            50,
            50,
            Confidence::High,
            &topology,
            generation,
        ));
        assert!(pointer.observe_buttons(
            20_001,
            PointerButton::Left as u8,
            Confidence::High,
            PointerInputSource::GlobalObserver,
        ));
        pointer.set_global_enabled(false, 30_000);
        assert!(pointer.preview_position(1, output, PointerLocation::new(123, 456)));
        assert!(pointer.observe_buttons(
            2,
            PointerButton::Left as u8,
            Confidence::High,
            PointerInputSource::PreviewOnly,
        ));
        pointer.take_step();
        pointer.set_global_enabled(true, 1);
        assert!(pointer.observe_global_position(
            2,
            50,
            50,
            Confidence::High,
            &topology,
            generation,
        ));
        assert!(pointer.observe_buttons(
            2,
            PointerButton::Left as u8,
            Confidence::High,
            PointerInputSource::GlobalObserver,
        ));
        let step = pointer.take_step();
        assert!(step.position.is_some());
        assert_eq!(
            step.transitions[1].unwrap().source,
            PointerInputSource::GlobalObserver
        );
        assert_eq!(
            step.transitions[1].unwrap().kind,
            PointerEventKind::ButtonPressed
        );
        pointer.set_global_enabled(false, 3);
        assert!(!pointer.preview_position(0, output, PointerLocation::new(7, 8)));
        assert!(pointer.preview_position(2, output, PointerLocation::new(123, 456)));
    }

    #[test]
    fn ordered_button_events_are_bounded_and_missing_releases_reconcile() {
        let mut pointer = PointerInteraction::new();
        pointer.set_global_enabled(true, 0);
        assert!(pointer.observe_buttons(
            1,
            1,
            Confidence::High,
            PointerInputSource::GlobalObserver
        ));
        assert!(pointer.observe_buttons(
            2,
            0,
            Confidence::High,
            PointerInputSource::GlobalObserver
        ));
        let step = pointer.take_step();
        assert_eq!(step.transition_count, 2);
        assert_eq!(
            step.transitions[0].unwrap().kind,
            PointerEventKind::ButtonPressed
        );
        assert_eq!(
            step.transitions[1].unwrap().kind,
            PointerEventKind::ButtonReleased
        );
        for tick in 3..30 {
            let bits = if tick % 2 == 1 { 1 } else { 0 };
            let _ = pointer.observe_buttons(
                tick,
                bits,
                Confidence::High,
                PointerInputSource::GlobalObserver,
            );
        }
        pointer.observe_buttons(30, 0, Confidence::High, PointerInputSource::GlobalObserver);
        assert_eq!(pointer.take_step().transition_count, 28);
    }

    #[test]
    fn transition_queue_overflow_clears_state_instead_of_reordering_edges() {
        let mut pointer = PointerInteraction::new();
        pointer.set_global_enabled(true, 0);
        for tick in 1..=MAX_POINTER_TRANSITIONS as u64 + 1 {
            let buttons = (tick % 2) as u8;
            let _ = pointer.observe_buttons(
                tick,
                buttons,
                Confidence::High,
                PointerInputSource::GlobalObserver,
            );
        }
        let step = pointer.take_step();
        assert_eq!(step.position, None);
        assert_eq!(step.transition_count, 0);
        assert_eq!(
            step.motion_event.map(|event| event.kind),
            Some(PointerEventKind::FeedUnavailable),
        );
    }

    #[test]
    fn feed_reset_clears_pointer_trail_and_button_state() {
        let generation = Generation::INITIAL;
        let topology = topology(generation);
        let mut pointer = PointerInteraction::new();
        pointer.set_global_enabled(true, 0);
        pointer.observe_global_position(1, 50, 50, Confidence::High, &topology, generation);
        pointer.observe_buttons(1, 1, Confidence::High, PointerInputSource::GlobalObserver);
        pointer.unavailable(2, PointerInputSource::GlobalObserver);
        let step = pointer.take_step();
        assert_eq!(step.position, None);
        assert_eq!(
            step.motion_event.map(|event| event.kind),
            Some(PointerEventKind::FeedUnavailable),
        );
    }
}
