//! Offline first-run flow (UIX-001).
//!
//! First launch explains local operation, selects a built-in safe scene, previews it, lets the
//! user pick a display and applies (`docs/ui/information-architecture.md`, "Main flows"). The
//! flow drives the shared [`EditorModel`] through `dispatch`, so it emits only the editor's own
//! preview and output-targeted Apply commands: no account, network consent, observer grant,
//! global-input prompt or download exists on this path. Ordinary choices use the scene's
//! default preset; the effective values stay inspectable in Settings.
//!
//! The flow finishes as live only when the controller has committed the assignment *and* the
//! status report shows a live, playing surface on that output. A preview-only host or a static
//! fallback finishes with its own outcome and never claims live success.

use ascii_core::MonitorId;

use crate::editor::{EditorAction, EditorError, EditorModel, Notice, SwitchChoice, UiCommand};
use crate::errors::UserError;
use crate::status::{HostMode, Playback, StatusReport};

/// Explanation shown on the first page.
pub const LOCAL_OPERATION_NOTICE: &str = "AsciiWall runs entirely on this computer. You do not \
     need an account, network access, or permission to watch your keyboard or mouse, and \
     nothing is downloaded. Pick a built-in scene, preview it, choose a display and apply it.";

/// A built-in scene that needs no observer, network or file access.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BuiltInScene {
    /// Content reference the controller resolves to a bundled scene.
    pub content: &'static str,
    pub title: &'static str,
}

/// Built-in scenes offered on first run. None of them reacts to input or needs a capability
/// beyond drawing the wallpaper; the first is preselected.
pub const SAFE_BUILT_IN_SCENES: [BuiltInScene; 4] = [
    BuiltInScene {
        content: "builtin:particles",
        title: "Particles",
    },
    BuiltInScene {
        content: "builtin:starfield",
        title: "Starfield",
    },
    BuiltInScene {
        content: "builtin:wave",
        title: "Wave",
    },
    BuiltInScene {
        content: "builtin:noise",
        title: "Noise",
    },
];

/// Current first-run step.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FirstRunStep {
    /// Local-operation explanation.
    Welcome,
    ChooseScene,
    /// A preview has been requested or shown.
    Preview,
    ChooseDisplay,
    /// Apply sent; waiting for the controller.
    Applying,
    Finished(FirstRunOutcome),
}

/// How first run ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FirstRunOutcome {
    /// The controller committed the scene and reports it live and playing.
    Live { output: MonitorId },
    /// Committed, but the host shows a preview only, a static fallback, or no surface yet.
    AppliedNotLive { output: MonitorId, host: HostMode },
    /// Apply failed; the previous desktop stays.
    Failed(UserError),
}

impl FirstRunOutcome {
    /// Final message.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Live { .. } => "Your wallpaper is running on the selected display.".to_owned(),
            Self::AppliedNotLive { host, .. } => match host {
                HostMode::PreviewOnly => "Saved. This system can only show a preview inside \
                     AsciiWall, so nothing is on the desktop."
                    .to_owned(),
                HostMode::StaticFallback => "Saved. The desktop shows a still image because \
                     animation is not available right now."
                    .to_owned(),
                HostMode::Unavailable | HostMode::Live => "Saved. The wallpaper is not showing \
                     yet; AsciiWall keeps trying and the status area shows why."
                    .to_owned(),
            },
            Self::Failed(error) => error.message(),
        }
    }
}

/// Why a first-run step was refused.
#[derive(Clone, Debug, PartialEq)]
pub enum FirstRunError {
    /// The action does not belong to the current step.
    WrongStep,
    UnknownScene,
    /// No display is connected yet.
    NoDisplay,
    Editor(EditorError),
}

impl From<EditorError> for FirstRunError {
    fn from(error: EditorError) -> Self {
        Self::Editor(error)
    }
}

/// The first-run state machine.
#[derive(Clone, Debug)]
pub struct FirstRun {
    step: FirstRunStep,
    scene: usize,
    output: Option<MonitorId>,
    ticket: Option<u64>,
}

impl Default for FirstRun {
    fn default() -> Self {
        Self::new()
    }
}

impl FirstRun {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            step: FirstRunStep::Welcome,
            scene: 0,
            output: None,
            ticket: None,
        }
    }

    #[must_use]
    pub const fn step(&self) -> &FirstRunStep {
        &self.step
    }

    /// The selected built-in scene.
    #[must_use]
    pub const fn scene(&self) -> BuiltInScene {
        SAFE_BUILT_IN_SCENES[self.scene]
    }

    /// Leaves the explanation page.
    pub fn begin(&mut self) -> Result<(), FirstRunError> {
        self.expect(&[FirstRunStep::Welcome])?;
        self.step = FirstRunStep::ChooseScene;
        Ok(())
    }

    /// Picks a built-in scene by index into [`SAFE_BUILT_IN_SCENES`].
    pub fn choose_scene(&mut self, index: usize) -> Result<(), FirstRunError> {
        self.expect(&[FirstRunStep::ChooseScene, FirstRunStep::Preview])?;
        if index >= SAFE_BUILT_IN_SCENES.len() {
            return Err(FirstRunError::UnknownScene);
        }
        self.scene = index;
        self.step = FirstRunStep::ChooseScene;
        Ok(())
    }

    /// Stages the scene on the editor's selected display and requests a preview.
    pub fn preview(&mut self, editor: &mut EditorModel) -> Result<Vec<UiCommand>, FirstRunError> {
        self.expect(&[FirstRunStep::ChooseScene, FirstRunStep::Preview])?;
        let output = editor.selected().ok_or(FirstRunError::NoDisplay)?;
        let commands = self.stage(editor)?;
        self.output = Some(output);
        self.step = FirstRunStep::Preview;
        Ok(commands)
    }

    /// Continues from the preview to the display choice.
    pub fn confirm_preview(&mut self) -> Result<(), FirstRunError> {
        self.expect(&[FirstRunStep::Preview])?;
        self.step = FirstRunStep::ChooseDisplay;
        Ok(())
    }

    /// Chooses the display. Moving the staged scene to another display drops the first-run
    /// draft on the previous one (it was never applied) and previews again on the new one.
    pub fn choose_display(
        &mut self,
        editor: &mut EditorModel,
        output: MonitorId,
    ) -> Result<Vec<UiCommand>, FirstRunError> {
        self.expect(&[FirstRunStep::ChooseDisplay])?;
        if editor.selected() == Some(output) {
            self.output = Some(output);
            return Ok(Vec::new());
        }
        let mut commands = editor.dispatch(EditorAction::SelectOutput(output))?;
        if editor.prompt().is_some() {
            commands.extend(editor.dispatch(EditorAction::ResolveSwitch(SwitchChoice::Discard))?);
        }
        commands.extend(self.stage(editor)?);
        self.output = Some(output);
        Ok(commands)
    }

    /// Applies the scene to the chosen display.
    pub fn apply(&mut self, editor: &mut EditorModel) -> Result<Vec<UiCommand>, FirstRunError> {
        self.expect(&[FirstRunStep::ChooseDisplay])?;
        let output = self.output.ok_or(FirstRunError::NoDisplay)?;
        if editor.selected() != Some(output) {
            return Err(FirstRunError::WrongStep);
        }
        let commands = editor.dispatch(EditorAction::Apply)?;
        self.ticket = commands.iter().find_map(|command| match command {
            UiCommand::ApplyAssignment(request) => Some(request.ticket),
            _ => None,
        });
        self.step = FirstRunStep::Applying;
        Ok(commands)
    }

    /// Re-evaluates the outcome from controller truth: the editor's saved assignment (after the
    /// controller's `ApplyFinished`) and the latest status report.
    pub fn observe(&mut self, editor: &EditorModel, status: Option<&StatusReport>) {
        if !matches!(
            self.step,
            FirstRunStep::Applying | FirstRunStep::Finished(FirstRunOutcome::AppliedNotLive { .. })
        ) {
            return;
        }
        let Some(output) = self.output else {
            return;
        };
        if self.ticket.is_some() && editor.apply_in_flight() == self.ticket {
            return;
        }
        let committed = editor
            .saved(output)
            .is_some_and(|saved| saved.content == self.scene().content);
        if !committed {
            let failure = editor
                .notices()
                .iter()
                .rev()
                .find_map(|notice| match notice {
                    Notice::ApplyFailed {
                        output: failed,
                        failure,
                    } if *failed == output => Some(failure),
                    _ => None,
                });
            if let Some(failure) = failure {
                self.step = FirstRunStep::Finished(FirstRunOutcome::Failed(
                    UserError::from_apply_failure(failure),
                ));
            }
            return;
        }
        let host = status
            .filter(|report| report.output == output)
            .map_or(HostMode::Unavailable, |report| report.host);
        let playing = status.is_some_and(|report| {
            report.output == output
                && report.playback == Playback::Playing
                && report.pause_reasons.is_empty()
                && report.active.is_some()
        });
        self.step = FirstRunStep::Finished(if host == HostMode::Live && playing {
            FirstRunOutcome::Live { output }
        } else {
            FirstRunOutcome::AppliedNotLive { output, host }
        });
    }

    fn stage(&self, editor: &mut EditorModel) -> Result<Vec<UiCommand>, FirstRunError> {
        let scene = self.scene().content.to_owned();
        let mut commands = editor.dispatch(EditorAction::Import(scene))?;
        commands.extend(editor.dispatch(EditorAction::Preview)?);
        Ok(commands)
    }

    fn expect(&self, steps: &[FirstRunStep]) -> Result<(), FirstRunError> {
        if steps.contains(&self.step) {
            Ok(())
        } else {
            Err(FirstRunError::WrongStep)
        }
    }
}
