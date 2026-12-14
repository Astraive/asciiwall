//! Persistent status (UIX-001).
//!
//! The status area shows the selected output, the active package and version, the real
//! playback state, the effective frame rate and profile, pause reasons, missing capabilities and
//! unsaved drafts (`docs/ui/information-architecture.md`, "Persistent status").
//!
//! Everything except the unsaved-draft line comes from a [`StatusReport`] the controller sends;
//! nothing the UI requested (an Apply, a resume) changes the status until the controller reports
//! it. A newer report replaces an older one by sequence number, so a late report cannot roll the
//! status back. [`StatusTone::Live`] is used only when the host reports a live surface that is
//! actually playing; preview-only hosts and static fallbacks get their own non-success wording.

use ascii_core::MonitorId;

use crate::editor::EditorModel;

/// Maximum pause reasons and missing capabilities kept from one report.
pub const MAX_STATUS_ITEMS: usize = 16;
/// Maximum bytes of any text field in a report.
pub const MAX_STATUS_TEXT_BYTES: usize = 128;

/// What the host can actually show on the selected output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostMode {
    /// A live wallpaper surface is attached to the output.
    Live,
    /// The host can render previews in the app only; nothing is drawn on the desktop.
    PreviewOnly,
    /// A static image fallback is on the desktop; nothing animates.
    StaticFallback,
    /// The host has not reported a surface for this output, or lost it.
    Unavailable,
}

/// Playback as the controller reports it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Playback {
    Playing,
    Paused,
    Stopped,
}

/// Why playback is paused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PauseReason {
    /// The user selected Pause.
    User,
    /// A full-screen application covers the output.
    FullScreen,
    /// Running on battery with the battery rule enabled.
    Battery,
    /// The session is locked (always pauses in v1).
    SessionLocked,
    /// A named rule paused playback.
    Rule(String),
}

impl PauseReason {
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::User => "paused by you".to_owned(),
            Self::FullScreen => "a full-screen app is open".to_owned(),
            Self::Battery => "running on battery".to_owned(),
            Self::SessionLocked => "the session is locked".to_owned(),
            Self::Rule(rule) => format!("rule `{rule}`"),
        }
    }
}

/// Package or content and its version.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActiveContent {
    pub name: String,
    pub version: String,
}

/// A candidate being prepared while the last valid wallpaper stays visible.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Candidate {
    pub content: ActiveContent,
    pub phase: String,
}

/// One controller status report for the selected output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StatusReport {
    pub output: MonitorId,
    /// Display name of the output (for example "Display 1 (1920×1080)").
    pub output_label: String,
    /// What is on screen now; `None` when nothing is assigned.
    pub active: Option<ActiveContent>,
    pub host: HostMode,
    pub playback: Playback,
    pub pause_reasons: Vec<PauseReason>,
    /// Measured presented frames per second; `None` until measured.
    pub effective_fps: Option<u32>,
    /// Effective performance profile name.
    pub profile: String,
    /// Explanations of capabilities the active content needs but the host lacks.
    pub missing_capabilities: Vec<String>,
    /// A candidate being prepared, if any.
    pub candidate: Option<Candidate>,
}

/// Overall tone of the status area.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StatusTone {
    /// A live surface is playing. The only "running" tone.
    Live,
    /// Paused or stopped by a known reason.
    Paused,
    /// Preview-only host, static fallback or no surface: not live.
    Limited,
    /// No report from the controller yet.
    Waiting,
}

/// A labelled status line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StatusField {
    pub label: &'static str,
    pub value: String,
}

/// Rendered persistent status.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StatusView {
    pub tone: StatusTone,
    pub headline: String,
    pub fields: Vec<StatusField>,
}

impl StatusView {
    /// Value of a field by label.
    #[must_use]
    pub fn field(&self, label: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|field| field.label == label)
            .map(|field| field.value.as_str())
    }
}

/// Holds the last controller report.
#[derive(Clone, Debug, Default)]
pub struct StatusModel {
    sequence: Option<u64>,
    report: Option<StatusReport>,
}

impl StatusModel {
    /// Accepts a controller report if it is newer than the last one. Text fields are bounded
    /// and stripped of control characters; lists are capped at [`MAX_STATUS_ITEMS`].
    pub fn report(&mut self, sequence: u64, mut report: StatusReport) -> bool {
        if self.sequence.is_some_and(|last| sequence <= last) {
            return false;
        }
        report.output_label = clean(&report.output_label);
        report.profile = clean(&report.profile);
        if let Some(active) = report.active.as_mut() {
            clean_content(active);
        }
        if let Some(candidate) = report.candidate.as_mut() {
            clean_content(&mut candidate.content);
            candidate.phase = clean(&candidate.phase);
        }
        report.pause_reasons.truncate(MAX_STATUS_ITEMS);
        for reason in &mut report.pause_reasons {
            if let PauseReason::Rule(rule) = reason {
                *rule = clean(rule);
            }
        }
        report.missing_capabilities.truncate(MAX_STATUS_ITEMS);
        for missing in &mut report.missing_capabilities {
            *missing = clean(missing);
        }
        self.sequence = Some(sequence);
        self.report = Some(report);
        true
    }

    /// The last accepted report.
    #[must_use]
    pub const fn last(&self) -> Option<&StatusReport> {
        self.report.as_ref()
    }

    /// Builds the status view from controller truth plus the editor's unsaved state.
    #[must_use]
    pub fn view(&self, editor: &EditorModel) -> StatusView {
        let unsaved = editor.unapplied_explanation();
        let Some(report) = &self.report else {
            let mut fields = Vec::new();
            if let Some(unsaved) = unsaved {
                fields.push(StatusField {
                    label: "Unsaved",
                    value: unsaved,
                });
            }
            return StatusView {
                tone: StatusTone::Waiting,
                headline: "Waiting for the wallpaper host to report.".to_owned(),
                fields,
            };
        };
        let (tone, headline) = headline(report);
        let mut fields = vec![
            StatusField {
                label: "Display",
                value: report.output_label.clone(),
            },
            StatusField {
                label: "Content",
                value: report.active.as_ref().map_or_else(
                    || "Nothing assigned".to_owned(),
                    |active| format!("{} {}", active.name, active.version),
                ),
            },
            StatusField {
                label: "Playback",
                value: playback_label(report),
            },
            StatusField {
                label: "Frame rate",
                value: match (report.host, report.playback, report.effective_fps) {
                    (HostMode::Live, Playback::Playing, Some(fps)) => {
                        format!("{fps} fps ({} profile)", report.profile)
                    }
                    (HostMode::Live, Playback::Playing, None) => {
                        format!("not measured yet ({} profile)", report.profile)
                    }
                    _ => format!("0 fps, not animating ({} profile)", report.profile),
                },
            },
        ];
        if !report.pause_reasons.is_empty() {
            fields.push(StatusField {
                label: "Paused because",
                value: join(report.pause_reasons.iter().map(PauseReason::label)),
            });
        }
        if !report.missing_capabilities.is_empty() {
            fields.push(StatusField {
                label: "Missing",
                value: join(report.missing_capabilities.iter().cloned()),
            });
        }
        if let Some(candidate) = &report.candidate {
            let current = report.active.as_ref().map_or_else(
                || "The desktop".to_owned(),
                |active| format!("{} {}", active.name, active.version),
            );
            fields.push(StatusField {
                label: "Preparing",
                value: format!(
                    "{} {}: {}. {current} stays on screen until it is ready.",
                    candidate.content.name, candidate.content.version, candidate.phase
                ),
            });
        }
        if let Some(unsaved) = unsaved {
            fields.push(StatusField {
                label: "Unsaved",
                value: unsaved,
            });
        }
        StatusView {
            tone,
            headline,
            fields,
        }
    }
}

fn headline(report: &StatusReport) -> (StatusTone, String) {
    match report.host {
        HostMode::PreviewOnly => (
            StatusTone::Limited,
            "Preview only: this system cannot show a live wallpaper, so nothing is on the \
             desktop."
                .to_owned(),
        ),
        HostMode::StaticFallback => (
            StatusTone::Limited,
            "Static image: a still fallback is on the desktop and nothing is animating.".to_owned(),
        ),
        HostMode::Unavailable => (
            StatusTone::Limited,
            "Not showing: the wallpaper surface for this display is unavailable.".to_owned(),
        ),
        HostMode::Live => match (report.playback, &report.active) {
            (_, None) => (
                StatusTone::Paused,
                "Nothing assigned to this display yet.".to_owned(),
            ),
            (Playback::Playing, Some(_)) if report.pause_reasons.is_empty() => {
                (StatusTone::Live, "Running live on this display.".to_owned())
            }
            (Playback::Stopped, Some(_)) => (StatusTone::Paused, "Stopped.".to_owned()),
            (Playback::Playing | Playback::Paused, Some(_)) => (
                StatusTone::Paused,
                if report.pause_reasons.is_empty() {
                    "Paused.".to_owned()
                } else {
                    format!(
                        "Paused: {}.",
                        join(report.pause_reasons.iter().map(PauseReason::label))
                    )
                },
            ),
        },
    }
}

fn playback_label(report: &StatusReport) -> String {
    match (report.host, report.playback) {
        (HostMode::PreviewOnly, _) => "Preview only (not on the desktop)".to_owned(),
        (HostMode::StaticFallback, _) => "Static fallback (not animating)".to_owned(),
        (HostMode::Unavailable, _) => "Not showing".to_owned(),
        (HostMode::Live, Playback::Playing) if report.pause_reasons.is_empty() => {
            "Playing".to_owned()
        }
        (HostMode::Live, Playback::Stopped) => "Stopped".to_owned(),
        (HostMode::Live, _) => "Paused".to_owned(),
    }
}

fn join(items: impl Iterator<Item = String>) -> String {
    items.collect::<Vec<_>>().join("; ")
}

fn clean_content(content: &mut ActiveContent) {
    content.name = clean(&content.name);
    content.version = clean(&content.version);
}

fn clean(text: &str) -> String {
    let mut cleaned = String::new();
    for character in text.chars() {
        let character = if character.is_control() {
            ' '
        } else {
            character
        };
        if cleaned.len() + character.len_utf8() > MAX_STATUS_TEXT_BYTES {
            break;
        }
        cleaned.push(character);
    }
    cleaned
}
