//! Portable view models for the AsciiWall desktop controls.
//!
//! This crate turns validated settings ([`ascii_config::EffectiveSettings`]),
//! registry descriptors and host capability facts into inspector, editor and
//! Displays models. It owns user flows and the commands they may emit; it does
//! not own settings validation (`ascii-config`), rule evaluation or host
//! observation (runtime and platform owners). Host and UI crates are leaves:
//! nothing depends on `ascii-ui`, and `ascii-ui` does not depend on
//! `ascii-platform`. The desktop application maps platform capability records
//! into [`capability::HostCapabilities`] before building these models.
//!
//! Nothing here renders widgets: a native egui front end binds to these models.
#![deny(unsafe_code)]

pub mod capability;
pub mod displays;
pub mod editor;
pub mod settings;

/// Primary navigation pages (see `docs/ui/information-architecture.md`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Page {
    Library,
    Editor,
    Displays,
    Settings,
}

impl Page {
    /// All primary pages in navigation order.
    pub const ALL: [Self; 4] = [Self::Library, Self::Editor, Self::Displays, Self::Settings];
}

/// Primary navigation. No permission, capability or consent state can block
/// moving between pages: a denied observer only limits the controls that need
/// it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Navigation {
    current: Page,
}

impl Default for Navigation {
    fn default() -> Self {
        Self {
            current: Page::Library,
        }
    }
}

impl Navigation {
    #[must_use]
    pub const fn current(self) -> Page {
        self.current
    }

    /// Moves to `page`. Always succeeds.
    pub fn go(&mut self, page: Page) -> Page {
        self.current = page;
        page
    }
}
