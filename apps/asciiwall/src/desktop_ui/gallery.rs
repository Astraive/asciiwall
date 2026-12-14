//! The desktop Gallery (QA-124 EC-116 and EC-117): the scenes this desktop can show, as still
//! ASCII thumbnails rendered by the real scene engine, with at most one bounded animated
//! preview, and each scene's requested versus effective reactions.
//!
//! [`Gallery`] (from `ascii-ui`) decides what to decode and whether a preview may play; this
//! host performs the work it asks for through a [`ThumbnailSource`], one decode per tick so a
//! long list never blocks the window, and answers every ticket.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ascii_config::{Registry, SettingLayers, SettingSource, SettingValue, resolve_settings};
use ascii_ui::access_policy::AccessibilityPolicy;
use ascii_ui::accessibility::model::ControlClass;
use ascii_ui::capability::HostCapabilities;
use ascii_ui::gallery::{Gallery, GalleryCommand, GalleryItem, ThumbnailDisplay};
use ascii_ui::reaction::{Reaction, ReactionStatus, reaction_constraints};

use super::plan::{AsciiThumbnail, ListEntry, PagePlan, PlannedControl, WidgetKind};
use super::{SceneEntry, ThumbnailSource, UiEvent};

/// Still thumbnail grid.
pub const THUMBNAIL_COLUMNS: usize = 48;
pub const THUMBNAIL_ROWS: usize = 12;
/// Scene time the still is taken at, so the scene has developed past its first frame.
pub const STILL_AT: Duration = Duration::from_millis(1500);
/// Entries the native list shows at once (the gallery viewport).
pub const VISIBLE_ENTRIES: usize = 4;

pub const LIST_ID: &str = "gallery.list";
pub const APPLY_ID: &str = "gallery.apply";
pub const PREVIEW_ID: &str = "gallery.preview";
pub const STOP_ID: &str = "gallery.stop-preview";
pub const GRANT_ID: &str = "gallery.allow-pointer";

/// What a gallery event asks the desktop to do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GalleryRequest {
    None,
    /// Show this scene package on every display.
    ApplyScene(String),
    /// Toggle global pointer observation (the same consent as the controls window button).
    TogglePointerObservation,
}

struct Preview {
    index: usize,
    started: Instant,
    last_frame: Instant,
    max_fps: u32,
    max_duration: Duration,
    frame: Option<Arc<AsciiThumbnail>>,
}

/// The Gallery page host.
pub struct GalleryHost {
    scenes: Vec<SceneEntry>,
    gallery: Gallery,
    stills: Vec<Option<Arc<AsciiThumbnail>>>,
    pending: std::collections::VecDeque<(u64, usize)>,
    selected: usize,
    preview: Option<Preview>,
    message: Option<String>,
    /// Decodes performed (for budget evidence).
    decodes: u64,
}

impl GalleryHost {
    pub fn new(scenes: Vec<SceneEntry>) -> Result<Self, String> {
        if scenes.is_empty() {
            return Err("the gallery needs at least one scene".to_owned());
        }
        let items = scenes
            .iter()
            .map(|scene| GalleryItem {
                id: scene.package.clone(),
                title: scene.title.clone(),
                animated: true,
            })
            .collect();
        let gallery = Gallery::new(items).map_err(|error| error.to_string())?;
        let count = scenes.len();
        let mut host = Self {
            scenes,
            gallery,
            stills: vec![None; count],
            pending: std::collections::VecDeque::new(),
            selected: 0,
            preview: None,
            message: None,
            decodes: 0,
        };
        let commands = host.gallery.set_viewport(0, VISIBLE_ENTRIES.min(count));
        host.run(commands);
        Ok(host)
    }

    #[must_use]
    pub fn gallery(&self) -> &Gallery {
        &self.gallery
    }

    #[must_use]
    pub const fn decodes(&self) -> u64 {
        self.decodes
    }

    fn run(&mut self, commands: Vec<GalleryCommand>) {
        for command in commands {
            match command {
                GalleryCommand::DecodeStill { ticket, id } => {
                    if let Some(index) = self.index_of(&id) {
                        self.pending.push_back((ticket, index));
                    }
                }
                GalleryCommand::CancelDecode { ticket } => {
                    self.pending.retain(|(queued, _)| *queued != ticket);
                }
                GalleryCommand::StartPreview {
                    id,
                    max_fps,
                    max_duration_ms,
                } => {
                    if let Some(index) = self.index_of(&id) {
                        let now = Instant::now();
                        self.preview = Some(Preview {
                            index,
                            started: now,
                            last_frame: now,
                            max_fps: max_fps.max(1),
                            max_duration: Duration::from_millis(u64::from(max_duration_ms)),
                            frame: None,
                        });
                    }
                }
                GalleryCommand::StopPreview { .. } => self.preview = None,
            }
        }
    }

    fn index_of(&self, id: &str) -> Option<usize> {
        self.scenes.iter().position(|scene| scene.package == id)
    }

    /// Bounded background work: at most one still decode and one preview frame per call.
    /// Returns whether anything visible changed.
    pub fn tick(&mut self, now: Instant, source: &dyn ThumbnailSource) -> bool {
        let mut changed = false;
        if let Some((ticket, index)) = self.pending.pop_front() {
            let result = source.still(
                &self.scenes[index].package,
                THUMBNAIL_COLUMNS,
                THUMBNAIL_ROWS,
                STILL_AT,
            );
            self.decodes += 1;
            let succeeded = result.is_ok();
            if let Ok(still) = result {
                self.stills[index] = Some(Arc::new(still));
            }
            let commands = self.gallery.thumbnail_ready(ticket, succeeded);
            self.run(commands);
            changed = true;
        }
        if let Some(preview) = self.preview.as_mut() {
            let elapsed = now.saturating_duration_since(preview.started);
            if elapsed >= preview.max_duration {
                let commands = self.gallery.stop_preview();
                self.run(commands);
                self.preview = None;
                self.message =
                    Some("The preview finished; thumbnails are still images again.".to_owned());
                return true;
            }
            let interval = Duration::from_secs(1) / preview.max_fps;
            if preview.frame.is_none()
                || now.saturating_duration_since(preview.last_frame) >= interval
            {
                preview.last_frame = now;
                if let Ok(frame) = source.still(
                    &self.scenes[preview.index].package,
                    THUMBNAIL_COLUMNS,
                    THUMBNAIL_ROWS,
                    STILL_AT + elapsed,
                ) {
                    preview.frame = Some(Arc::new(frame));
                    changed = true;
                }
            }
        }
        changed
    }

    /// Accessibility policy changed: a preview stops when motion is no longer allowed.
    pub fn policy_changed(&mut self, policy: &AccessibilityPolicy) {
        let commands = self.gallery.policy_changed(policy);
        self.run(commands);
    }

    fn reactions(
        &self,
        registry: &Registry,
        capabilities: &HostCapabilities,
        index: usize,
    ) -> Vec<ReactionStatus> {
        let mut layers = SettingLayers::default();
        for (reaction, value) in &self.scenes[index].reactions {
            if let Ok(key) = ascii_config::SettingKey::new(reaction.key()) {
                layers.set(SettingSource::Package, key, SettingValue::text(value));
            }
        }
        resolve_settings(registry, &layers, &reaction_constraints(capabilities))
            .map(|effective| {
                Reaction::ALL
                    .into_iter()
                    .filter_map(|reaction| ReactionStatus::of(reaction, &effective, capabilities))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The native plan.
    #[must_use]
    pub fn plan(
        &self,
        registry: &Registry,
        capabilities: &HostCapabilities,
        policy: Option<&AccessibilityPolicy>,
        current_scene: &str,
    ) -> PagePlan {
        let entries: Vec<ListEntry> = self
            .scenes
            .iter()
            .enumerate()
            .map(|(index, scene)| {
                let state = match self.gallery.display(index) {
                    Some(ThumbnailDisplay::Playing { .. }) => "playing a short preview",
                    Some(ThumbnailDisplay::Failed) => "thumbnail unavailable",
                    Some(ThumbnailDisplay::Still) => "animated wallpaper, shown as a still image",
                    _ => "still image not loaded yet",
                };
                let mut text = format!("{}, {state}", scene.title);
                if scene.package == current_scene {
                    text.push_str(", current wallpaper");
                }
                let thumbnail = match self.gallery.display(index) {
                    Some(ThumbnailDisplay::Playing { .. }) => self
                        .preview
                        .as_ref()
                        .filter(|preview| preview.index == index)
                        .and_then(|preview| preview.frame.clone())
                        .or_else(|| self.stills[index].clone()),
                    Some(ThumbnailDisplay::Still) => self.stills[index].clone(),
                    _ => None,
                };
                ListEntry {
                    id: format!("gallery.{}", scene.package),
                    text,
                    thumbnail,
                }
            })
            .collect();
        let mut controls = vec![
            PlannedControl::heading("gallery.title", "Gallery"),
            PlannedControl::text(
                "gallery.intro",
                "Scenes this desktop can show. Thumbnails are still images by default; an \
                 animated preview plays only when Preview motion is on in Accessibility \
                 settings, one at a time and for a few seconds.",
            ),
        ];
        let mut list = PlannedControl::from_node(
            &ascii_ui::accessibility::model::AccessNode::new(
                LIST_ID,
                ControlClass::ListItem,
                "Scenes",
                0,
            ),
            WidgetKind::List {
                entries,
                selected: Some(self.selected),
            },
        );
        list.focus_order = Some(0);
        list.help = None;
        controls.push(list);
        let selected = &self.scenes[self.selected];
        controls.push(PlannedControl::heading(
            "gallery.selected",
            &format!("{} reactions", selected.title),
        ));
        let statuses = self.reactions(registry, capabilities, self.selected);
        let mut grant = false;
        for status in &statuses {
            let node = status.access_node();
            let mut control = PlannedControl::from_node(&node, WidgetKind::Status);
            control.value = format!(
                "requested {}; {}",
                status.requested,
                status.effective_label()
            );
            control.help = Some(status.explanation());
            grant |= status.grant_offer().is_some();
            controls.push(control);
        }
        let motion_off = policy.is_none_or(|policy| !policy.preview_motion_effective());
        let playing = self.preview.is_some();
        controls.push(PlannedControl::button(
            PREVIEW_ID,
            &format!("Play preview of {}", selected.title),
            0,
            if playing {
                Some("A preview is already playing; stop it first.".to_owned())
            } else if motion_off {
                Some(ascii_ui::gallery::GalleryError::MotionOff.to_string())
            } else {
                None
            },
        ));
        controls.push(PlannedControl::button(
            STOP_ID,
            "Stop preview",
            0,
            (!playing).then(|| "No preview is playing.".to_owned()),
        ));
        if grant {
            controls.push(PlannedControl::button(
                GRANT_ID,
                "Allow global pointer and mouse buttons",
                0,
                None,
            ));
            controls.push(PlannedControl::text(
                "gallery.grant-help",
                "Allowing observation is the same choice as the Enable button in the controls \
                 window. Only pointer position and mouse buttons are observed; no keyboard, \
                 screenshots or input injection.",
            ));
        }
        if let Some(message) = &self.message {
            controls.push(PlannedControl::status("gallery.status", "Gallery", message));
        }
        let applied = selected.package == current_scene;
        let mut plan = PagePlan {
            title: "AsciiWall Gallery".to_owned(),
            controls,
            actions: vec![PlannedControl::button(
                APPLY_ID,
                &format!("Show {} on all displays", selected.title),
                0,
                applied.then(|| format!("{} is already the current wallpaper.", selected.title)),
            )],
            private_titles: Vec::new(),
        };
        plan.renumber_focus(1);
        plan
    }

    /// Applies one native event.
    pub fn handle(
        &mut self,
        event: &UiEvent,
        policy: Option<&AccessibilityPolicy>,
    ) -> GalleryRequest {
        match event {
            UiEvent::ListSelect(id, index) if id == LIST_ID => {
                if *index < self.scenes.len() && *index != self.selected {
                    self.selected = *index;
                    // Focus moved to another entry: a playing preview stops.
                    let commands = self.gallery.stop_preview();
                    self.run(commands);
                }
                GalleryRequest::None
            }
            UiEvent::ListViewport(id, first, visible) if id == LIST_ID => {
                let commands = self
                    .gallery
                    .set_viewport(*first, (*visible).clamp(1, VISIBLE_ENTRIES * 4));
                self.run(commands);
                GalleryRequest::None
            }
            UiEvent::ListActivate(id, index) if id == LIST_ID => {
                self.selected = (*index).min(self.scenes.len() - 1);
                GalleryRequest::ApplyScene(self.scenes[self.selected].package.clone())
            }
            UiEvent::Activate(id) => match id.as_str() {
                APPLY_ID => GalleryRequest::ApplyScene(self.scenes[self.selected].package.clone()),
                PREVIEW_ID => {
                    let id = self.scenes[self.selected].package.clone();
                    let result = match policy {
                        Some(policy) => self.gallery.request_preview(&id, policy),
                        None => Err(ascii_ui::gallery::GalleryError::MotionOff),
                    };
                    match result {
                        Ok(commands) => {
                            self.message = None;
                            self.run(commands);
                        }
                        Err(error) => self.message = Some(error.to_string()),
                    }
                    GalleryRequest::None
                }
                STOP_ID => {
                    let commands = self.gallery.stop_preview();
                    self.run(commands);
                    GalleryRequest::None
                }
                GRANT_ID => GalleryRequest::TogglePointerObservation,
                _ => GalleryRequest::None,
            },
            _ => GalleryRequest::None,
        }
    }

    /// The scene apply finished.
    pub fn scene_result(&mut self, package: &str, success: bool) {
        let title = self
            .scenes
            .iter()
            .find(|scene| scene.package == package)
            .map_or_else(|| package.to_owned(), |scene| scene.title.clone());
        self.message = Some(if success {
            format!("{title} is now shown on every display.")
        } else {
            format!("{title} could not be shown; the previous wallpaper stays.")
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests_support::{FakeThumbnails, capabilities, policy, scenes};
    use super::*;
    use ascii_config::standard_registry;
    use ascii_ui::capability::CapabilityState;

    #[test]
    fn many_animated_entries_start_as_bounded_still_decodes_and_never_play_by_default() {
        let source = FakeThumbnails::default();
        let mut host = GalleryHost::new(scenes(40)).unwrap();
        assert!(host.gallery().work().decodes_in_flight <= ascii_ui::gallery::MAX_THUMBNAIL_JOBS);
        let now = Instant::now();
        for _ in 0..200 {
            host.tick(now, &source);
            assert!(
                host.gallery().work().decodes_in_flight <= ascii_ui::gallery::MAX_THUMBNAIL_JOBS
            );
            assert_eq!(host.gallery().work().previews_playing, 0);
        }
        // Only the visible window plus the prefetch were decoded, not all 40 entries.
        let expected = (VISIBLE_ENTRIES + ascii_ui::gallery::THUMBNAIL_PREFETCH) as u64;
        assert_eq!(host.decodes(), expected);
        assert_eq!(source.calls(), expected as usize);
        let registry = standard_registry().unwrap();
        let caps = capabilities(CapabilityState::PermissionRequired);
        let off = policy(false, false);
        let plan = host.plan(&registry, &caps, Some(&off), "scene.0");
        plan.validate().unwrap();
        let WidgetKind::List { entries, .. } = &plan.find(LIST_ID).unwrap().kind else {
            panic!("list");
        };
        assert!(entries[0].text.contains("shown as a still image"));
        assert!(entries[0].text.contains("current wallpaper"));
        assert!(entries[0].thumbnail.is_some());
        assert!(
            entries[30].thumbnail.is_none(),
            "outside the window: placeholder"
        );
        let preview = plan.find(PREVIEW_ID).unwrap();
        assert!(!preview.enabled);
        assert!(preview.help.as_deref().unwrap().contains("Preview motion"));
        // Scrolling cancels decodes that left the window and schedules the new window.
        host.handle(&UiEvent::ListViewport(LIST_ID.into(), 30, 4), Some(&off));
        for _ in 0..50 {
            host.tick(now, &source);
        }
        assert!(host.decodes() > expected);
        assert_eq!(host.gallery().work().decodes_in_flight, 0);
    }

    #[test]
    fn opted_in_preview_is_single_bounded_and_stops_after_its_duration() {
        let source = FakeThumbnails::default();
        let mut host = GalleryHost::new(scenes(6)).unwrap();
        let on = policy(true, false);
        let start = Instant::now();
        assert_eq!(
            host.handle(&UiEvent::Activate(PREVIEW_ID.into()), Some(&on)),
            GalleryRequest::None
        );
        assert_eq!(host.gallery().work().previews_playing, 1);
        host.tick(start, &source);
        // Selecting another entry stops it (focus moved away).
        host.handle(&UiEvent::ListSelect(LIST_ID.into(), 1), Some(&on));
        assert_eq!(host.gallery().work().previews_playing, 0);
        host.handle(&UiEvent::Activate(PREVIEW_ID.into()), Some(&on));
        assert_eq!(host.gallery().work().previews_playing, 1);
        let calls = source.calls();
        // Frames are limited to the policy's frame rate and stop after the duration.
        let mut now = Instant::now();
        let end = now + Duration::from_secs(60);
        while now < end && host.gallery().work().previews_playing == 1 {
            host.tick(now, &source);
            now += Duration::from_millis(10);
        }
        assert_eq!(
            host.gallery().work().previews_playing,
            0,
            "stopped by duration"
        );
        let frames = source.calls() - calls;
        let max_fps = ascii_ui::access_policy::PREVIEW_MOTION_MAX_FPS as usize;
        let max_seconds =
            ascii_ui::access_policy::PREVIEW_MOTION_MAX_DURATION_MS as usize / 1000 + 1;
        assert!(frames <= max_fps * max_seconds + 8, "{frames} frames");
        // Reduced motion holds previews off.
        let reduced = policy(true, true);
        host.handle(&UiEvent::Activate(PREVIEW_ID.into()), Some(&reduced));
        assert_eq!(host.gallery().work().previews_playing, 0);
    }

    #[test]
    fn unsupported_reaction_shows_requested_and_effective_and_offers_the_grant() {
        let registry = standard_registry().unwrap();
        let mut host = GalleryHost::new(scenes(2)).unwrap();
        let denied = capabilities(CapabilityState::PermissionRequired);
        let plan = host.plan(&registry, &denied, None, "scene.0");
        plan.validate().unwrap();
        let pointer = plan.find("reaction.pointer").unwrap();
        assert_eq!(pointer.kind, WidgetKind::Status);
        assert!(
            pointer.value.contains("requested reveal"),
            "{}",
            pointer.value
        );
        assert!(
            pointer
                .value
                .contains("Not running (needs pointer-position)")
        );
        assert!(
            pointer
                .help
                .as_deref()
                .unwrap()
                .contains("Your request is kept")
        );
        assert!(plan.find(GRANT_ID).is_some(), "grant offered separately");
        assert_eq!(
            host.handle(&UiEvent::Activate(GRANT_ID.into()), None),
            GalleryRequest::TogglePointerObservation
        );
        let live = capabilities(CapabilityState::Available);
        let plan = host.plan(&registry, &live, None, "scene.0");
        assert!(
            plan.find("reaction.pointer")
                .unwrap()
                .value
                .contains("Live: reveal")
        );
        assert!(plan.find(GRANT_ID).is_none());
        assert!(!plan.find(APPLY_ID).unwrap().enabled, "already current");
        assert_eq!(
            host.handle(&UiEvent::ListActivate(LIST_ID.into(), 1), None),
            GalleryRequest::ApplyScene("scene.1".into())
        );
    }
}
