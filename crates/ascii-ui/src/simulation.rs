//! Preview-local simulated pointer, click and example-window input.
//!
//! The editor demonstrates reactions with input that exists only inside the preview canvas. The
//! values are fed to the shared scene engine through the same [`ApprovedSnapshots`] type the
//! desktop runtime uses, but they never come from, or ask for, OS observation: this crate has no
//! dependency on `ascii-platform`, and nothing here can request consent, hooks or window
//! geometry. Every surface showing simulated input must display [`SIMULATION_NOTICE`], because a
//! working simulation is not evidence that the current host can supply the same signals.

use ascii_scene::{
    ApprovedSnapshots, MAX_APPROVED_BUTTON_EVENTS, NormalizedButtonEvent, NormalizedPoint,
    NormalizedRect, SnapshotCandidates, SnapshotCapabilities,
};

/// Label shown next to the preview whenever simulated input is active.
pub const SIMULATION_NOTICE: &str = "Simulated in the preview only. This does not show that \
     this computer can provide pointer, click or window positions to the wallpaper.";

/// Where interaction input came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InteractionOrigin {
    /// Synthesized by the preview canvas; never observed from the OS.
    PreviewSimulation,
}

/// Default example window: centered, half the canvas wide and tall (Q0.16 units).
const DEFAULT_WINDOW: (u16, u16, u16, u16) = (16_384, 16_384, 32_768, 32_768);

/// Simulated preview-local input state.
#[derive(Clone, Debug)]
pub struct SimulatedInteraction {
    cursor: Option<NormalizedPoint>,
    buttons: Vec<NormalizedButtonEvent>,
    window: [NormalizedRect; 1],
    drag_offset: Option<(i32, i32)>,
}

impl Default for SimulatedInteraction {
    fn default() -> Self {
        Self::new()
    }
}

impl SimulatedInteraction {
    #[must_use]
    pub fn new() -> Self {
        let (x, y, width, height) = DEFAULT_WINDOW;
        Self {
            cursor: None,
            buttons: Vec::new(),
            window: [NormalizedRect::new(x, y, width, height)
                .unwrap_or_else(|| unreachable!("default example window fits the canvas"))],
            drag_offset: None,
        }
    }

    #[must_use]
    pub const fn origin(&self) -> InteractionOrigin {
        InteractionOrigin::PreviewSimulation
    }

    #[must_use]
    pub const fn notice(&self) -> &'static str {
        SIMULATION_NOTICE
    }

    /// Moves the local cursor within the preview canvas (Q0.16 canvas coordinates).
    pub fn move_cursor(&mut self, point: NormalizedPoint) {
        self.cursor = Some(point);
        if self.drag_offset.is_some() {
            self.drag_to(point);
        }
    }

    /// The cursor left the preview canvas.
    pub fn leave_canvas(&mut self) {
        self.cursor = None;
        self.drag_offset = None;
    }

    #[must_use]
    pub const fn cursor(&self) -> Option<NormalizedPoint> {
        self.cursor
    }

    /// Records a local click; the oldest events are dropped beyond the engine's per-snapshot cap.
    pub fn click(&mut self, button: u8) {
        for pressed in [true, false] {
            if self.buttons.len() >= MAX_APPROVED_BUTTON_EVENTS {
                self.buttons.remove(0);
            }
            self.buttons
                .push(NormalizedButtonEvent::new(button, pressed));
        }
    }

    /// Clears click events after the scene consumed a step.
    pub fn clear_clicks(&mut self) {
        self.buttons.clear();
    }

    #[must_use]
    pub fn clicks(&self) -> &[NormalizedButtonEvent] {
        &self.buttons
    }

    #[must_use]
    pub const fn example_window(&self) -> NormalizedRect {
        self.window[0]
    }

    /// Starts dragging the example window if `point` is inside it.
    pub fn begin_drag(&mut self, point: NormalizedPoint) -> bool {
        let window = self.window[0];
        let inside = point.x_q16() >= window.x_q16()
            && u32::from(point.x_q16())
                <= u32::from(window.x_q16()) + u32::from(window.width_q16())
            && point.y_q16() >= window.y_q16()
            && u32::from(point.y_q16())
                <= u32::from(window.y_q16()) + u32::from(window.height_q16());
        self.drag_offset = inside.then(|| {
            (
                i32::from(point.x_q16()) - i32::from(window.x_q16()),
                i32::from(point.y_q16()) - i32::from(window.y_q16()),
            )
        });
        self.cursor = Some(point);
        inside
    }

    /// Ends a drag.
    pub fn end_drag(&mut self) {
        self.drag_offset = None;
    }

    fn drag_to(&mut self, point: NormalizedPoint) {
        let Some((offset_x, offset_y)) = self.drag_offset else {
            return;
        };
        let window = self.window[0];
        let clamp = |position: i32, offset: i32, extent: u16| -> u16 {
            let max = i32::from(u16::MAX) - i32::from(extent);
            u16::try_from((position - offset).clamp(0, max)).unwrap_or(0)
        };
        let x = clamp(i32::from(point.x_q16()), offset_x, window.width_q16());
        let y = clamp(i32::from(point.y_q16()), offset_y, window.height_q16());
        if let Some(moved) = NormalizedRect::new(x, y, window.width_q16(), window.height_q16()) {
            self.window[0] = moved;
        }
    }

    /// Snapshots for the shared scene engine. The preview grants itself only its own synthesized
    /// signals; battery and every OS-sourced signal stay absent.
    #[must_use]
    pub fn snapshots(&self) -> ApprovedSnapshots<'_> {
        ApprovedSnapshots::filter(
            SnapshotCapabilities::new(true, true, true, false),
            SnapshotCandidates::new(self.cursor, Some(&self.buttons), Some(&self.window), None),
        )
    }
}
