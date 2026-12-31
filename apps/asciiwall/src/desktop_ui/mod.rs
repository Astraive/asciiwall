//! Desktop pages built on `ascii-ui`: Settings (CFG-010..016), the editor panel (UIX-002) and
//! the Gallery with thumbnails and reaction status (QA-124), rendered as native Win32 windows
//! with keyboard-complete focus order, standard accessibility names and roles, high contrast
//! and per-monitor DPI plus the user's UI scale (ACC-001, ACC-002).
//!
//! [`UiPages`] owns the page models and their windows. The controls window opens pages
//! ([`UiPages::open`]), pumps their messages, hands scene requests from the editor and gallery
//! to the wallpaper loop ([`UiPages::take_scene_request`]) and reports each switch back
//! ([`UiPages::scene_result`]). The tray (UIX-001) can open pages through the same entry point.

// The page, window and plan accessors that only the native receipts read are part of this
// module's inspection surface; the desktop binary itself does not call them.
#![cfg_attr(not(test), allow(dead_code))]

pub mod editor;
pub mod gallery;
pub mod native;
pub mod plan;
pub mod settings;

#[cfg(test)]
mod native_tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ascii_config::{Registry, standard_registry};
use ascii_core::MonitorId;
use ascii_ui::access_policy::{
    AccessibilityPolicy, Base, ControlState, SystemSignals, chrome_theme, state_cues,
};
use ascii_ui::capability::{
    CapabilityConfidence, CapabilityFact, CapabilityScope, CapabilityState, HostCapabilities,
};
use ascii_ui::reaction::Reaction;
use ascii_ui::settings_page::PageContext;

use self::editor::{EditorHost, EditorRequest};
use self::gallery::{GalleryHost, GalleryRequest};
use self::plan::{AsciiThumbnail, PagePlan, Palette, PlannedControl};
use self::settings::{SettingsFile, SettingsHost, SettingsOutcome};

/// One scene the desktop can show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneEntry {
    /// Package id accepted by `wallpaper apply` (for example `scene.matrix`).
    pub package: String,
    pub title: String,
    /// Reactions the scene requests, as `interaction.*.mode` values.
    pub reactions: Vec<(Reaction, String)>,
}

/// Renders still ASCII frames of a scene (the gallery thumbnails and editor previews).
pub trait ThumbnailSource {
    /// A `columns` x `rows` still of `package` after `at` of scene time.
    fn still(
        &self,
        package: &str,
        columns: usize,
        rows: usize,
        at: Duration,
    ) -> Result<AsciiThumbnail, String>;
}

/// A native input, already mapped to the planned control's stable id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiEvent {
    /// A push button (or Enter on it).
    Activate(String),
    Toggle(String, bool),
    Choose(String, usize),
    /// A trackbar moved to a position.
    Slide(String, i32),
    /// An up-down buddy stepped (+1 up, -1 down).
    Step(String, i32),
    /// An entry's text was committed (Enter or focus left).
    Commit(String, String),
    ListSelect(String, usize),
    ListActivate(String, usize),
    /// The visible window of a list: first index and visible count.
    ListViewport(String, usize, usize),
    /// A local keyboard chord such as `Ctrl+Z`.
    Shortcut(&'static str),
    Escape,
}

impl UiEvent {
    /// The control id the event targets.
    #[must_use]
    pub fn target(&self) -> Option<&str> {
        match self {
            Self::Activate(id)
            | Self::Toggle(id, _)
            | Self::Choose(id, _)
            | Self::Slide(id, _)
            | Self::Step(id, _)
            | Self::Commit(id, _)
            | Self::ListSelect(id, _)
            | Self::ListActivate(id, _)
            | Self::ListViewport(id, _, _) => Some(id),
            Self::Shortcut(_) | Self::Escape => None,
        }
    }
}

/// Which page.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum PageKind {
    Settings,
    Editor,
    Gallery,
}

impl PageKind {
    pub const ALL: [Self; 3] = [Self::Settings, Self::Editor, Self::Gallery];

    /// Label of the button that opens the page.
    #[must_use]
    pub const fn open_label(self) -> &'static str {
        match self {
            Self::Settings => "Settings",
            Self::Editor => "Editor",
            Self::Gallery => "Gallery",
        }
    }
}

/// Rendering environment shared by every page window.
#[derive(Clone, Debug, PartialEq)]
pub struct Environment {
    pub palette: Palette,
    /// `accessibility.ui-scale`; multiplied by each monitor's DPI factor.
    pub ui_scale: f64,
    /// Focus outline width in logical pixels (thicker in high contrast).
    pub focus_outline: u8,
    pub high_contrast: bool,
    /// The OS high-contrast theme is on: system colours are used.
    pub system_high_contrast: bool,
    pub reduced_motion: bool,
}

impl Default for Environment {
    fn default() -> Self {
        Self {
            palette: Palette::LIGHT,
            ui_scale: 1.0,
            focus_outline: state_cues(ControlState::Focused, false).outline_px,
            high_contrast: false,
            system_high_contrast: false,
            reduced_motion: false,
        }
    }
}

/// Computes the environment from the settings, the OS signals and the system colours.
#[must_use]
pub fn environment(
    policy: Option<&AccessibilityPolicy>,
    ui_theme: &str,
    signals: SystemSignals,
    system_palette: Palette,
) -> Environment {
    let system_high_contrast =
        signals.high_contrast == ascii_ui::access_policy::SystemSignal::Active;
    let Some(policy) = policy else {
        return Environment {
            palette: if system_high_contrast {
                system_palette
            } else {
                Palette::LIGHT
            },
            system_high_contrast,
            ..Environment::default()
        };
    };
    let high_contrast = policy.high_contrast().effective();
    let (theme, _fell_back) = chrome_theme(ui_theme, signals.dark_theme, policy);
    let palette = if high_contrast && system_high_contrast {
        system_palette
    } else if high_contrast {
        Palette::HIGH_CONTRAST
    } else if theme.base == Base::Dark {
        Palette::DARK
    } else {
        Palette::LIGHT
    };
    Environment {
        palette,
        ui_scale: policy.ui_scale(),
        focus_outline: state_cues(ControlState::Focused, high_contrast).outline_px,
        high_contrast,
        system_high_contrast: high_contrast && system_high_contrast,
        reduced_motion: policy.reduced_motion().effective(),
    }
}

/// Host capability facts this desktop reports to the pages.
#[must_use]
pub fn desktop_capabilities(pointer_observation: bool) -> HostCapabilities {
    let pointer = if pointer_observation {
        CapabilityState::Available
    } else {
        CapabilityState::PermissionRequired
    };
    let mut capabilities = HostCapabilities::default();
    for (feature, state, confidence) in [
        ("pointer-position", pointer, CapabilityConfidence::High),
        ("pointer-buttons", pointer, CapabilityConfidence::High),
        // The desktop observes session lock and unlock.
        (
            "lock-state",
            CapabilityState::Available,
            CapabilityConfidence::High,
        ),
        // Not observed by this desktop build.
        (
            "window-rectangles",
            CapabilityState::Unsupported,
            CapabilityConfidence::Medium,
        ),
        (
            "battery-state",
            CapabilityState::Unknown,
            CapabilityConfidence::Unknown,
        ),
        (
            "window-state",
            CapabilityState::Unknown,
            CapabilityConfidence::Unknown,
        ),
    ] {
        if let Some(fact) =
            CapabilityFact::new(feature, state, confidence, CapabilityScope::Session)
        {
            let _ = capabilities.insert(fact);
        }
    }
    capabilities
}

/// What started a scene switch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Origin {
    Editor(u64),
    Gallery,
}

/// Inputs the controls window supplies.
pub struct UiContext {
    pub settings_path: PathBuf,
    pub scenes: Vec<SceneEntry>,
    pub thumbnails: Box<dyn ThumbnailSource>,
    pub current_scene: String,
    /// Whether windows are shown (tests keep them hidden).
    pub visible: bool,
}

/// Page models, their windows and the shared state between them.
pub struct UiPages {
    registry: Arc<Registry>,
    store: Result<SettingsFile, String>,
    settings: Option<SettingsHost>,
    editor: EditorHost,
    gallery: Option<GalleryHost>,
    thumbnails: Box<dyn ThumbnailSource>,
    windows: Vec<(PageKind, native::PageWindow)>,
    visible: bool,
    pointer_observation: bool,
    capabilities: HostCapabilities,
    policy: Option<AccessibilityPolicy>,
    env: Environment,
    current_scene: String,
    scene_revision: u64,
    queued: Option<(String, Origin)>,
    in_flight: Option<(String, Origin)>,
    pointer_toggle: bool,
    last_poll: Instant,
    env_dirty: bool,
    dirty: [bool; 3],
}

const SETTINGS_POLL: Duration = Duration::from_secs(1);

impl UiPages {
    /// Builds the page models. A settings file that cannot be opened is reported on the
    /// Settings page instead of failing the desktop.
    pub fn new(context: UiContext) -> Self {
        let registry = Arc::new(standard_registry().unwrap_or_else(|_| {
            // The standard registry is static data validated by its own tests.
            Registry::new(Vec::new()).expect("an empty registry is valid")
        }));
        let capabilities = desktop_capabilities(false);
        let store = SettingsFile::open(&context.settings_path, Arc::clone(&registry))
            .map_err(|error| format!("The settings file could not be opened: {error}"));
        let page_context = PageContext {
            // UIX-001: no tray until the desktop's notification-area icon is accepted
            // (`set_has_tray`), so the close explanation never promises a missing icon.
            has_tray: false,
            system_locale: native::system_locale().unwrap_or_else(|| "en-US".to_owned()),
            ..PageContext::default()
        };
        let settings = store
            .as_ref()
            .ok()
            .and_then(|store| SettingsHost::new(store, capabilities.clone(), page_context).ok());
        let gallery = GalleryHost::new(context.scenes.clone()).ok();
        let editor = EditorHost::new(
            Arc::clone(&registry),
            &capabilities,
            context.scenes,
            &context.current_scene,
            1,
        );
        let mut pages = Self {
            registry,
            store,
            settings,
            editor,
            gallery,
            thumbnails: context.thumbnails,
            windows: Vec::new(),
            visible: context.visible,
            pointer_observation: false,
            capabilities,
            policy: None,
            env: Environment::default(),
            current_scene: context.current_scene,
            scene_revision: 1,
            queued: None,
            in_flight: None,
            pointer_toggle: false,
            last_poll: Instant::now(),
            env_dirty: false,
            dirty: [false; 3],
        };
        pages.refresh_environment();
        pages
    }

    fn index(kind: PageKind) -> usize {
        match kind {
            PageKind::Settings => 0,
            PageKind::Editor => 1,
            PageKind::Gallery => 2,
        }
    }

    /// Opens `kind`, or brings its window forward when it is already open.
    pub fn open(&mut self, kind: PageKind) {
        if let Some((_, window)) = self.windows.iter().find(|(k, _)| *k == kind) {
            window.activate();
            return;
        }
        let plan = self.plan(kind);
        match native::PageWindow::create(plan, &self.env, self.visible) {
            Ok(window) => self.windows.push((kind, window)),
            Err(error) => native::report_error(&format!(
                "The {} window could not be opened: {error}",
                kind.open_label()
            )),
        }
    }

    /// Whether `kind` has an open window.
    #[must_use]
    pub fn is_open(&self, kind: PageKind) -> bool {
        self.windows.iter().any(|(k, _)| *k == kind)
    }

    /// The open window of `kind`.
    #[must_use]
    pub fn window(&self, kind: PageKind) -> Option<&native::PageWindow> {
        self.windows
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, window)| window)
    }

    /// Closes every page window (the desktop is stopping).
    pub fn close_all(&mut self) {
        self.windows.clear();
    }

    /// The current plan of `kind`, checked against its accessibility model first: a page whose
    /// focus order, names or roles do not validate is replaced by an explanation instead of
    /// being shown half-accessible.
    #[must_use]
    pub fn plan(&self, kind: PageKind) -> PagePlan {
        let plan = self.unchecked_plan(kind);
        match plan.validate() {
            Ok(()) => plan,
            Err(error) => error_plan(
                &plan.title,
                &format!("This page failed its accessibility check and was not shown: {error}"),
            ),
        }
    }

    fn unchecked_plan(&self, kind: PageKind) -> PagePlan {
        match kind {
            PageKind::Settings => match (&self.settings, &self.store) {
                (Some(settings), Ok(store)) => settings.plan(store, self.policy.as_ref()),
                (_, Err(error)) => error_plan("AsciiWall Settings", error),
                (None, Ok(_)) => error_plan("AsciiWall Settings", "Settings are unavailable."),
            },
            PageKind::Editor => self.editor.plan(&self.capabilities),
            PageKind::Gallery => match &self.gallery {
                Some(gallery) => gallery.plan(
                    &self.registry,
                    &self.capabilities,
                    self.policy.as_ref(),
                    &self.current_scene,
                ),
                None => error_plan("AsciiWall Gallery", "The gallery could not be built."),
            },
        }
    }

    fn refresh_environment(&mut self) {
        let signals = native::system_signals();
        let effective = self
            .store
            .as_ref()
            .ok()
            .and_then(|store| store.snapshot().ok())
            .map(|snapshot| snapshot.effective().clone());
        self.policy = effective
            .as_ref()
            .and_then(|effective| AccessibilityPolicy::resolve(effective, signals, false).ok());
        let theme = effective
            .as_ref()
            .and_then(|effective| effective.get_str("ui.theme"))
            .and_then(|value| match value.effective() {
                ascii_config::SettingValue::Text(text) => Some(text.to_string()),
                _ => None,
            })
            .unwrap_or_else(|| "system".to_owned());
        self.env = environment(
            self.policy.as_ref(),
            &theme,
            signals,
            native::system_palette(),
        );
        if let (Some(gallery), Some(policy)) = (self.gallery.as_mut(), self.policy.as_ref()) {
            gallery.policy_changed(policy);
        }
        for (_, window) in &mut self.windows {
            window.set_environment(&self.env);
        }
        self.dirty = [true; 3];
    }

    /// The pointer observation consent changed in the controls window.
    pub fn set_pointer_observation(&mut self, enabled: bool) {
        if self.pointer_observation == enabled {
            return;
        }
        self.pointer_observation = enabled;
        self.capabilities = desktop_capabilities(enabled);
        if let Some(settings) = self.settings.as_mut() {
            settings.set_capabilities(self.capabilities.clone());
        }
        self.editor.capabilities_changed(&self.capabilities);
        self.dirty = [true; 3];
    }

    /// The gallery asked to toggle pointer observation; taken once.
    pub fn take_pointer_toggle(&mut self) -> bool {
        std::mem::take(&mut self.pointer_toggle)
    }

    /// The connected displays (wallpaper host outputs).
    pub fn sync_outputs(&mut self, outputs: &[MonitorId]) {
        self.editor.sync_outputs(outputs);
        self.dirty[Self::index(PageKind::Editor)] = true;
    }

    /// The next scene package a page asked to show, marked in flight.
    pub fn take_scene_request(&mut self) -> Option<String> {
        let (package, origin) = self.queued.take()?;
        self.in_flight = Some((package.clone(), origin));
        Some(package)
    }

    /// The desktop finished a scene switch (from any source).
    pub fn scene_result(&mut self, package: &str, success: bool) {
        let origin = self
            .in_flight
            .take_if(|(pending, _)| pending == package)
            .map(|(_, origin)| origin);
        if success {
            self.scene_revision += 1;
            self.current_scene = package.to_owned();
        }
        match origin {
            Some(Origin::Editor(ticket)) => {
                self.editor
                    .apply_finished(ticket, success, self.scene_revision);
            }
            Some(Origin::Gallery) => {
                if let Some(gallery) = self.gallery.as_mut() {
                    gallery.scene_result(package, success);
                }
                if success {
                    self.editor.saved_changed(package, self.scene_revision);
                }
            }
            None => {
                if success {
                    self.editor.saved_changed(package, self.scene_revision);
                }
            }
        }
        self.dirty = [true; 3];
    }

    fn queue_scene(&mut self, package: String, origin: Origin) {
        if let Some((_, Origin::Editor(ticket))) = self.queued.replace((package, origin)) {
            self.editor.apply_discarded(ticket);
        }
    }

    /// Handles one event for `kind`. Returns whether the window should close.
    pub fn handle(&mut self, kind: PageKind, event: &UiEvent) -> bool {
        self.dirty[Self::index(kind)] = true;
        match kind {
            PageKind::Settings => {
                if *event == UiEvent::Escape {
                    return true;
                }
                if let (Some(settings), Ok(store)) = (self.settings.as_mut(), self.store.as_ref())
                    && settings.handle(event, store) == SettingsOutcome::Saved
                {
                    self.env_dirty = true;
                }
            }
            PageKind::Gallery => {
                if *event == UiEvent::Escape {
                    return true;
                }
                let policy = self.policy.clone();
                let request = self
                    .gallery
                    .as_mut()
                    .map_or(GalleryRequest::None, |gallery| {
                        gallery.handle(event, policy.as_ref())
                    });
                match request {
                    GalleryRequest::ApplyScene(package) => {
                        self.queue_scene(package, Origin::Gallery);
                    }
                    GalleryRequest::TogglePointerObservation => self.pointer_toggle = true,
                    GalleryRequest::None => {}
                }
            }
            PageKind::Editor => {
                if *event == UiEvent::Escape && self.editor.escape_action().is_none() {
                    return true;
                }
                for request in self.editor.handle(event, self.thumbnails.as_ref()) {
                    match request {
                        EditorRequest::ApplyScene { ticket, package } => {
                            self.queue_scene(package, Origin::Editor(ticket));
                        }
                        EditorRequest::CancelApply { ticket } => {
                            if matches!(self.queued, Some((_, Origin::Editor(t))) if t == ticket) {
                                self.queued = None;
                                self.editor.apply_discarded(ticket);
                            }
                        }
                    }
                }
            }
        }
        false
    }

    /// Dispatches page window messages, handles their events, runs bounded background work
    /// and refreshes changed windows. Called from the controls window's message pump.
    pub fn pump(&mut self) {
        let mut events = Vec::new();
        for (kind, window) in &mut self.windows {
            window.pump(*kind == PageKind::Editor);
            for event in window.take_events() {
                events.push((*kind, event));
            }
            if window.take_environment_change() {
                self.env_dirty = true;
            }
        }
        let mut close = Vec::new();
        for (kind, event) in events {
            if self.handle(kind, &event) {
                close.push(kind);
            }
        }
        self.windows
            .retain(|(kind, window)| window.alive() && !close.contains(kind));
        let now = Instant::now();
        if self.is_open(PageKind::Gallery)
            && let Some(gallery) = self.gallery.as_mut()
            && gallery.tick(now, self.thumbnails.as_ref())
        {
            self.dirty[Self::index(PageKind::Gallery)] = true;
        }
        if now.saturating_duration_since(self.last_poll) >= SETTINGS_POLL {
            self.last_poll = now;
            if let Ok(store) = self.store.as_ref()
                && let Some(snapshot) = store.poll_external()
            {
                if let Some(settings) = self.settings.as_mut() {
                    settings.external_change(snapshot);
                }
                self.env_dirty = true;
            }
        }
        if std::mem::take(&mut self.env_dirty) {
            self.refresh_environment();
        }
        for kind in PageKind::ALL {
            let index = Self::index(kind);
            if self.dirty[index] && self.is_open(kind) {
                let plan = self.plan(kind);
                if let Some((_, window)) = self.windows.iter_mut().find(|(k, _)| *k == kind) {
                    window.apply_plan(plan);
                }
            }
            self.dirty[index] = false;
        }
    }

    #[must_use]
    pub fn environment(&self) -> &Environment {
        &self.env
    }

    /// UIX-001: whether the desktop shows its notification-area icon. The Settings page then
    /// explains `ui.close-behavior` with the recovery path the host really offers.
    pub fn set_has_tray(&mut self, has_tray: bool) {
        if let Some(settings) = self.settings.as_mut()
            && settings.page().context().has_tray != has_tray
        {
            settings.set_has_tray(has_tray);
            self.dirty[Self::index(PageKind::Settings)] = true;
        }
    }

    /// The effective `ui.close-behavior` of the published settings snapshot, which is the one
    /// source of truth for what closing the controls does. `None` when the settings file could
    /// not be opened; the shell then keeps its safe default (keep running).
    #[must_use]
    pub fn close_behavior(&self) -> Option<ascii_config::CloseBehavior> {
        let snapshot = self.store.as_ref().ok()?.snapshot().ok()?;
        ascii_config::close_behavior(snapshot.effective())
    }

    #[must_use]
    pub fn editor(&self) -> &EditorHost {
        &self.editor
    }

    #[must_use]
    pub const fn current_scene(&self) -> (&str, u64) {
        (self.current_scene.as_str(), self.scene_revision)
    }
}

fn error_plan(title: &str, message: &str) -> PagePlan {
    PagePlan {
        title: title.to_owned(),
        controls: vec![
            PlannedControl::heading("error.title", title),
            PlannedControl::status("error.message", "Unavailable", message),
        ],
        actions: Vec::new(),
        private_titles: Vec::new(),
    }
}

#[cfg(test)]
pub(crate) mod tests_support {
    use std::cell::Cell;
    use std::time::Duration;

    use ascii_config::standard_registry;
    use ascii_ui::access_policy::{AccessibilityPolicy, SystemSignals};
    use ascii_ui::capability::{
        CapabilityConfidence, CapabilityFact, CapabilityScope, CapabilityState, HostCapabilities,
    };
    use ascii_ui::reaction::Reaction;

    use super::plan::AsciiThumbnail;
    use super::{SceneEntry, ThumbnailSource};

    /// Deterministic stills: the package name repeated, coloured by scene time.
    #[derive(Default)]
    pub struct FakeThumbnails {
        calls: Cell<usize>,
    }

    impl FakeThumbnails {
        pub fn calls(&self) -> usize {
            self.calls.get()
        }
    }

    impl ThumbnailSource for FakeThumbnails {
        fn still(
            &self,
            package: &str,
            columns: usize,
            rows: usize,
            at: Duration,
        ) -> Result<AsciiThumbnail, String> {
            self.calls.set(self.calls.get() + 1);
            let text: Vec<char> = package.chars().collect();
            let characters = (0..columns * rows)
                .map(|index| text[index % text.len()])
                .collect();
            let shade = u8::try_from(at.as_millis() % 255).unwrap_or(0);
            AsciiThumbnail::new(
                columns,
                rows,
                characters,
                vec![[shade, 200, 255]; columns * rows],
            )
            .ok_or_else(|| "bad grid".to_owned())
        }
    }

    pub fn scenes(count: usize) -> Vec<SceneEntry> {
        (0..count)
            .map(|index| SceneEntry {
                package: format!("scene.{index}"),
                title: format!("Scene {index}"),
                reactions: vec![(Reaction::Pointer, "reveal".to_owned())],
            })
            .collect()
    }

    pub fn capabilities(pointer: CapabilityState) -> HostCapabilities {
        let mut capabilities = HostCapabilities::default();
        for feature in ["pointer-position", "pointer-buttons"] {
            capabilities
                .insert(
                    CapabilityFact::new(
                        feature,
                        pointer,
                        CapabilityConfidence::High,
                        CapabilityScope::Session,
                    )
                    .unwrap(),
                )
                .unwrap();
        }
        capabilities
    }

    /// A policy with preview motion requested or not, and reduced motion forced or not.
    pub fn policy(preview_motion: bool, reduced_motion: bool) -> AccessibilityPolicy {
        policy_with(preview_motion, reduced_motion, SystemSignals::UNAVAILABLE)
    }

    /// [`policy`] resolved against `signals`.
    pub fn policy_with(
        preview_motion: bool,
        reduced_motion: bool,
        signals: SystemSignals,
    ) -> AccessibilityPolicy {
        let registry = standard_registry().unwrap();
        let mut layers = ascii_config::SettingLayers::default();
        let key = |k: &str| ascii_config::SettingKey::new(k).unwrap();
        layers.set(
            ascii_config::SettingSource::Application,
            key("accessibility.preview-motion"),
            ascii_config::SettingValue::Boolean(preview_motion),
        );
        layers.set(
            ascii_config::SettingSource::Application,
            key("accessibility.reduced-motion"),
            ascii_config::SettingValue::text(if reduced_motion { "on" } else { "off" }),
        );
        let effective = ascii_config::resolve_settings(
            &registry,
            &layers,
            &ascii_config::Constraints::default(),
        )
        .unwrap();
        AccessibilityPolicy::resolve(&effective, signals, false).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::policy;
    use super::*;
    use ascii_ui::access_policy::SystemSignal;

    #[test]
    fn environment_follows_explicit_high_contrast_system_theme_and_ui_scale() {
        let none = SystemSignals::UNAVAILABLE;
        let base = policy(false, false);
        let env = environment(Some(&base), "system", none, Palette::LIGHT);
        assert_eq!(env.palette, Palette::LIGHT, "unknown system theme: light");
        assert!(!env.high_contrast);
        assert_eq!(
            environment(Some(&base), "dark", none, Palette::LIGHT).palette,
            Palette::DARK
        );
        // The OS high-contrast theme is followed with the system's own colours.
        let system = Palette {
            background: [0, 0, 64],
            ..Palette::HIGH_CONTRAST
        };
        let hc = SystemSignals {
            high_contrast: SystemSignal::Active,
            ..none
        };
        let env = environment(
            Some(&super::tests_support::policy_with(false, false, hc)),
            "dark",
            hc,
            system,
        );
        assert!(env.high_contrast && env.system_high_contrast);
        assert_eq!(env.palette, system);
        assert!(env.focus_outline > Environment::default().focus_outline);
        // Reduced motion forced on is reported.
        assert!(environment(Some(&policy(true, true)), "system", none, system).reduced_motion);
        // Without a readable settings file, the OS high-contrast theme still applies.
        assert_eq!(environment(None, "system", hc, system).palette, system);
    }

    #[test]
    fn desktop_capabilities_follow_pointer_consent() {
        let off = desktop_capabilities(false);
        assert_eq!(
            off.fact("pointer-position").state(),
            CapabilityState::PermissionRequired
        );
        assert!(off.fact("lock-state").is_available());
        let on = desktop_capabilities(true);
        assert!(on.fact("pointer-position").is_available());
        assert!(on.fact("pointer-buttons").is_available());
        assert!(!on.fact("window-rectangles").is_available());
    }
}
