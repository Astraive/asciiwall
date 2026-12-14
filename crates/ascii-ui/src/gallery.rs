//! Gallery thumbnails with static-by-default display and bounded preview work (QA-124 EC-116).
//!
//! [`Gallery`] holds the Library grid's entries and decides which still thumbnails to decode and
//! whether one entry may play a bounded animated preview:
//!
//! * Every entry, animated or not, is drawn as a still image by default. Motion needs the
//!   `accessibility.preview-motion` opt-in to be effective *and* an explicit per-item request;
//!   [`crate::access_policy::thumbnail_motion`] decides it and bounds it to one preview at a time,
//!   capped in frame rate and duration.
//! * Still decodes are requested only for the visible window plus a small prefetch, with at most
//!   [`MAX_THUMBNAIL_JOBS`] in flight however many entries exist. Scrolling cancels decodes that
//!   left the window, and stops a preview whose entry scrolled away.
//! * Every request carries a ticket; a completion for a cancelled or unknown ticket is ignored.
//!
//! The model emits [`GalleryCommand`]s for the host's decoder and never decodes anything itself.

use std::fmt;

use crate::access_policy::{AccessibilityPolicy, ThumbnailMotion, thumbnail_motion};
use crate::accessibility::model::{AccessNode, ControlClass, UiAccessibilityModel};

/// Maximum entries one gallery holds.
pub const MAX_GALLERY_ENTRIES: usize = 4096;
/// Maximum still-thumbnail decodes in flight.
pub const MAX_THUMBNAIL_JOBS: usize = 4;
/// Entries past the visible window whose stills are prefetched.
pub const THUMBNAIL_PREFETCH: usize = 8;
/// Maximum visible entries a viewport may report.
pub const MAX_VISIBLE_ENTRIES: usize = 256;
/// Maximum bytes of an entry id or title.
pub const MAX_ENTRY_TEXT_BYTES: usize = 256;

/// One gallery entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GalleryItem {
    /// Stable library id (not a path).
    pub id: String,
    /// Display title.
    pub title: String,
    /// Whether the wallpaper is animated (it is still drawn as a still by default).
    pub animated: bool,
}

/// Still-thumbnail state of one entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Thumbnail {
    /// Nothing decoded yet; a neutral placeholder is drawn.
    Placeholder,
    Decoding {
        ticket: u64,
    },
    Still,
    /// Decoding failed; a placeholder with an explanation is drawn.
    Failed,
}

/// What the grid draws for an entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThumbnailDisplay {
    Placeholder,
    Still,
    Failed,
    /// A bounded animated preview the user asked for.
    Playing {
        max_fps: u32,
        max_duration_ms: u32,
    },
}

/// Work the host must do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GalleryCommand {
    DecodeStill {
        ticket: u64,
        id: String,
    },
    CancelDecode {
        ticket: u64,
    },
    StartPreview {
        id: String,
        max_fps: u32,
        max_duration_ms: u32,
    },
    StopPreview {
        id: String,
    },
}

/// Current preview work, for budgets and tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GalleryWork {
    pub decodes_in_flight: usize,
    pub previews_playing: usize,
}

/// Why a gallery could not be built or a preview could not start.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GalleryError {
    TooManyEntries,
    InvalidEntry,
    DuplicateId(String),
    UnknownEntry(String),
    /// The entry is not animated; there is nothing to preview.
    NotAnimated,
    /// The entry is not in the visible window.
    NotVisible,
    /// Preview motion is off (the default), held off by reduced motion or safe startup.
    MotionOff,
}

impl fmt::Display for GalleryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyEntries => write!(formatter, "more than {MAX_GALLERY_ENTRIES} entries"),
            Self::InvalidEntry => formatter.write_str("entry id or title is invalid"),
            Self::DuplicateId(id) => write!(formatter, "duplicate entry {id}"),
            Self::UnknownEntry(id) => write!(formatter, "unknown entry {id}"),
            Self::NotAnimated => formatter.write_str("this wallpaper is not animated"),
            Self::NotVisible => formatter.write_str("this entry is not visible"),
            Self::MotionOff => formatter.write_str(
                "Animated previews are off. Turn on Preview motion in Accessibility settings to \
                 play one at a time.",
            ),
        }
    }
}

impl std::error::Error for GalleryError {}

/// The gallery model.
#[derive(Clone, Debug)]
pub struct Gallery {
    items: Vec<GalleryItem>,
    thumbnails: Vec<Thumbnail>,
    first: usize,
    visible: usize,
    next_ticket: u64,
    playing: Option<usize>,
}

impl Gallery {
    /// Builds a gallery; nothing is decoded until a viewport is set.
    pub fn new(items: Vec<GalleryItem>) -> Result<Self, GalleryError> {
        if items.len() > MAX_GALLERY_ENTRIES {
            return Err(GalleryError::TooManyEntries);
        }
        let mut seen = std::collections::BTreeSet::new();
        for item in &items {
            let valid = |text: &str| {
                !text.trim().is_empty()
                    && text.len() <= MAX_ENTRY_TEXT_BYTES
                    && !text.chars().any(char::is_control)
            };
            if !valid(&item.id) || !valid(&item.title) {
                return Err(GalleryError::InvalidEntry);
            }
            if !seen.insert(item.id.as_str()) {
                return Err(GalleryError::DuplicateId(item.id.clone()));
            }
        }
        Ok(Self {
            thumbnails: vec![Thumbnail::Placeholder; items.len()],
            items,
            first: 0,
            visible: 0,
            next_ticket: 1,
            playing: None,
        })
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    #[must_use]
    pub fn items(&self) -> &[GalleryItem] {
        &self.items
    }

    /// Reports the visible window; returns cancellations, preview stops and new decodes.
    pub fn set_viewport(&mut self, first: usize, visible: usize) -> Vec<GalleryCommand> {
        self.first = first.min(self.items.len());
        self.visible = visible.min(MAX_VISIBLE_ENTRIES);
        let mut commands = Vec::new();
        let window = self.window();
        for index in 0..self.items.len() {
            if let Thumbnail::Decoding { ticket } = self.thumbnails[index]
                && !window.contains(&index)
            {
                self.thumbnails[index] = Thumbnail::Placeholder;
                commands.push(GalleryCommand::CancelDecode { ticket });
            }
        }
        if let Some(index) = self.playing
            && !self.visible_range().contains(&index)
        {
            self.playing = None;
            commands.push(GalleryCommand::StopPreview {
                id: self.items[index].id.clone(),
            });
        }
        commands.extend(self.schedule());
        commands
    }

    /// A still decode finished. Unknown or cancelled tickets are ignored.
    pub fn thumbnail_ready(&mut self, ticket: u64, succeeded: bool) -> Vec<GalleryCommand> {
        let Some(index) = self
            .thumbnails
            .iter()
            .position(|state| *state == Thumbnail::Decoding { ticket })
        else {
            return Vec::new();
        };
        self.thumbnails[index] = if succeeded {
            Thumbnail::Still
        } else {
            Thumbnail::Failed
        };
        self.schedule()
    }

    /// The user asked to play `id` (hover or focus plus play). Allowed only for a visible,
    /// animated entry while preview motion is effective; any other playing preview stops first,
    /// so at most one plays.
    pub fn request_preview(
        &mut self,
        id: &str,
        policy: &AccessibilityPolicy,
    ) -> Result<Vec<GalleryCommand>, GalleryError> {
        let index = self.index_of(id)?;
        if !self.items[index].animated {
            return Err(GalleryError::NotAnimated);
        }
        if !self.visible_range().contains(&index) {
            return Err(GalleryError::NotVisible);
        }
        if self.playing == Some(index) {
            return Ok(Vec::new());
        }
        let mut commands = Vec::new();
        // Any other preview is stopped below, so this one would be the only one playing.
        let ThumbnailMotion::Bounded {
            max_fps,
            max_duration_ms,
            ..
        } = thumbnail_motion(policy, true, 0)
        else {
            return Err(GalleryError::MotionOff);
        };
        if let Some(previous) = self.playing.take() {
            commands.push(GalleryCommand::StopPreview {
                id: self.items[previous].id.clone(),
            });
        }
        self.playing = Some(index);
        commands.push(GalleryCommand::StartPreview {
            id: id.to_owned(),
            max_fps,
            max_duration_ms,
        });
        Ok(commands)
    }

    /// Stops the playing preview (pointer left, focus moved, duration elapsed).
    pub fn stop_preview(&mut self) -> Vec<GalleryCommand> {
        self.playing
            .take()
            .map(|index| GalleryCommand::StopPreview {
                id: self.items[index].id.clone(),
            })
            .into_iter()
            .collect()
    }

    /// Re-applies the accessibility policy: if preview motion stopped being effective (for
    /// example reduced motion turned on), the playing preview stops.
    pub fn policy_changed(&mut self, policy: &AccessibilityPolicy) -> Vec<GalleryCommand> {
        if policy.preview_motion_effective() {
            Vec::new()
        } else {
            self.stop_preview()
        }
    }

    /// What the grid draws for entry `index`.
    #[must_use]
    pub fn display(&self, index: usize) -> Option<ThumbnailDisplay> {
        let state = self.thumbnails.get(index)?;
        if self.playing == Some(index) {
            return Some(ThumbnailDisplay::Playing {
                max_fps: crate::access_policy::PREVIEW_MOTION_MAX_FPS,
                max_duration_ms: crate::access_policy::PREVIEW_MOTION_MAX_DURATION_MS,
            });
        }
        Some(match state {
            Thumbnail::Placeholder | Thumbnail::Decoding { .. } => ThumbnailDisplay::Placeholder,
            Thumbnail::Still => ThumbnailDisplay::Still,
            Thumbnail::Failed => ThumbnailDisplay::Failed,
        })
    }

    #[must_use]
    pub fn thumbnail(&self, index: usize) -> Option<Thumbnail> {
        self.thumbnails.get(index).copied()
    }

    /// Current decode and preview work.
    #[must_use]
    pub fn work(&self) -> GalleryWork {
        GalleryWork {
            decodes_in_flight: self
                .thumbnails
                .iter()
                .filter(|state| matches!(state, Thumbnail::Decoding { .. }))
                .count(),
            previews_playing: usize::from(self.playing.is_some()),
        }
    }

    /// Accessible list items for the visible window; the still/playing state is stated in text.
    #[must_use]
    pub fn accessibility_model(&self, first_order: u32) -> UiAccessibilityModel {
        let mut model = UiAccessibilityModel::default();
        for (offset, index) in self.visible_range().enumerate() {
            let item = &self.items[index];
            let state = match self.display(index) {
                Some(ThumbnailDisplay::Playing { .. }) => "playing a short preview",
                Some(ThumbnailDisplay::Failed) => "thumbnail unavailable",
                _ if item.animated => "animated wallpaper, shown as a still image",
                _ => "still wallpaper",
            };
            let order = first_order.saturating_add(u32::try_from(offset).unwrap_or(u32::MAX));
            let mut node = AccessNode::new(
                &format!("gallery.{}", item.id),
                ControlClass::ListItem,
                &format!("{}, {state}", item.title),
                order,
            );
            node.state_text = Some(state.to_owned());
            model.nodes.push(node);
        }
        model
    }

    fn visible_range(&self) -> std::ops::Range<usize> {
        self.first..(self.first + self.visible).min(self.items.len())
    }

    fn window(&self) -> std::ops::Range<usize> {
        let end = (self.first + self.visible + THUMBNAIL_PREFETCH).min(self.items.len());
        if self.visible == 0 {
            self.first..self.first
        } else {
            self.first..end
        }
    }

    fn schedule(&mut self) -> Vec<GalleryCommand> {
        let mut commands = Vec::new();
        let mut in_flight = self.work().decodes_in_flight;
        for index in self.window() {
            if in_flight >= MAX_THUMBNAIL_JOBS {
                break;
            }
            if self.thumbnails[index] == Thumbnail::Placeholder {
                let ticket = self.next_ticket;
                self.next_ticket += 1;
                self.thumbnails[index] = Thumbnail::Decoding { ticket };
                in_flight += 1;
                commands.push(GalleryCommand::DecodeStill {
                    ticket,
                    id: self.items[index].id.clone(),
                });
            }
        }
        commands
    }

    fn index_of(&self, id: &str) -> Result<usize, GalleryError> {
        self.items
            .iter()
            .position(|item| item.id == id)
            .ok_or_else(|| GalleryError::UnknownEntry(id.to_owned()))
    }
}
