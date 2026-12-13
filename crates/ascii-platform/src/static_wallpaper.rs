//! Consent-gated, ownership-checked static wallpaper restoration (WND-002).
//!
//! AsciiWall never changes the user's static wallpaper setting: it draws its own surface behind
//! the desktop icons. After every owned surface is detached, the shell may still show stale
//! pixels where the surface was, so a host may re-apply the static wallpaper to repaint it.
//! That re-apply is allowed only when:
//!
//! * the user explicitly granted [`StaticWallpaperConsent::Granted`] (default is denied);
//! * a selection was captured before AsciiWall attached (ownership: only that exact value is
//!   ever re-applied); and
//! * the current selection still equals the captured one. A newer external selection made while
//!   AsciiWall ran is never overwritten, and an unreadable current selection is never guessed.
//!
//! Forced termination has no guaranteed restoration callback; this is best-effort cleanup only.
//! Selections are kept private and redacted from `Debug` output; paths are never logged.

/// Explicit user consent for re-applying the captured static wallpaper.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StaticWallpaperConsent {
    /// Default: never touch the static wallpaper setting.
    #[default]
    Denied,
    /// The user opted in to re-applying the captured selection after detach.
    Granted,
}

/// Longest selection accepted (Windows extended path length in UTF-16 units).
pub const MAX_STATIC_WALLPAPER_UNITS: usize = 32_767;

/// A captured static wallpaper selection. The path is private and never printed.
#[derive(Clone, Eq, PartialEq)]
pub struct StaticWallpaperSelection {
    units: Vec<u16>,
}

impl core::fmt::Debug for StaticWallpaperSelection {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("StaticWallpaperSelection")
            .field("units", &self.units.len())
            .finish_non_exhaustive()
    }
}

impl StaticWallpaperSelection {
    /// Wraps a selection read from the shell, truncated at the first NUL. An empty selection
    /// means "no image" (a solid color) and is a valid selection.
    #[must_use]
    pub fn from_utf16(units: &[u16]) -> Option<Self> {
        let end = units
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(units.len());
        (end <= MAX_STATIC_WALLPAPER_UNITS).then(|| Self {
            units: units[..end].to_vec(),
        })
    }

    /// UTF-16 units without a terminator.
    #[must_use]
    pub fn as_units(&self) -> &[u16] {
        &self.units
    }

    /// True when no image is selected (solid color background).
    #[must_use]
    pub fn is_solid_color(&self) -> bool {
        self.units.is_empty()
    }

    /// Windows paths compare case-insensitively; non-ASCII units compare exactly.
    #[must_use]
    pub fn same_selection(&self, other: &Self) -> bool {
        self.units.len() == other.units.len()
            && self
                .units
                .iter()
                .zip(&other.units)
                .all(|(a, b)| fold(*a) == fold(*b))
    }
}

const fn fold(unit: u16) -> u16 {
    if unit >= b'A' as u16 && unit <= b'Z' as u16 {
        unit + 32
    } else if unit == b'/' as u16 {
        b'\\' as u16
    } else {
        unit
    }
}

/// Why restoration was skipped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestoreSkip {
    /// The user did not opt in.
    ConsentDenied,
    /// Nothing was captured before attach, so there is nothing AsciiWall owns to restore.
    NotCaptured,
    /// The user or another program selected a different wallpaper while AsciiWall ran.
    NewerExternalSelection,
    /// The current selection could not be read; it is never guessed.
    CurrentUnavailable,
}

/// Result of a restoration attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestoreOutcome {
    /// The captured selection was re-applied to repaint the desktop.
    Reapplied,
    /// Nothing was changed.
    Skipped(RestoreSkip),
    /// The shell refused the re-apply; nothing else was changed.
    Failed,
}

/// Pure decision: may `captured` be re-applied given `consent` and the `current` selection?
///
/// # Errors
/// The [`RestoreSkip`] reason when restoration must not happen.
pub fn plan_restore(
    consent: StaticWallpaperConsent,
    captured: Option<&StaticWallpaperSelection>,
    current: Option<&StaticWallpaperSelection>,
) -> Result<(), RestoreSkip> {
    if consent != StaticWallpaperConsent::Granted {
        return Err(RestoreSkip::ConsentDenied);
    }
    let captured = captured.ok_or(RestoreSkip::NotCaptured)?;
    let current = current.ok_or(RestoreSkip::CurrentUnavailable)?;
    if !captured.same_selection(current) {
        return Err(RestoreSkip::NewerExternalSelection);
    }
    Ok(())
}

/// Runs the restoration policy with injected shell access. `read_current` is called only after
/// consent and capture are confirmed; `apply` is called only when the policy allows it.
pub fn restore_static_wallpaper_with(
    consent: StaticWallpaperConsent,
    captured: Option<&StaticWallpaperSelection>,
    read_current: impl FnOnce() -> Option<StaticWallpaperSelection>,
    apply: impl FnOnce(&StaticWallpaperSelection) -> bool,
) -> RestoreOutcome {
    if consent != StaticWallpaperConsent::Granted {
        return RestoreOutcome::Skipped(RestoreSkip::ConsentDenied);
    }
    let Some(captured) = captured else {
        return RestoreOutcome::Skipped(RestoreSkip::NotCaptured);
    };
    let current = read_current();
    match plan_restore(consent, Some(captured), current.as_ref()) {
        Err(skip) => RestoreOutcome::Skipped(skip),
        Ok(()) if apply(captured) => RestoreOutcome::Reapplied,
        Ok(()) => RestoreOutcome::Failed,
    }
}

/// Reads the current static wallpaper selection (read-only).
#[cfg(windows)]
#[must_use]
pub fn capture_static_wallpaper() -> Option<StaticWallpaperSelection> {
    native::read()
}

/// Re-applies `captured` when consent was granted and the current selection still matches.
/// Call only after every owned surface has been detached.
#[cfg(windows)]
pub fn restore_static_wallpaper(
    consent: StaticWallpaperConsent,
    captured: Option<&StaticWallpaperSelection>,
) -> RestoreOutcome {
    restore_static_wallpaper_with(consent, captured, native::read, native::apply)
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod native {
    use super::StaticWallpaperSelection;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETDESKWALLPAPER, SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SystemParametersInfoW,
    };

    /// `SPI_GETDESKWALLPAPER` reports at most `MAX_PATH` units.
    const BUFFER_UNITS: usize = 260;

    pub(super) fn read() -> Option<StaticWallpaperSelection> {
        let mut buffer = [0u16; BUFFER_UNITS + 1];
        // SAFETY: the buffer holds `BUFFER_UNITS` units plus a terminator, as declared.
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETDESKWALLPAPER,
                BUFFER_UNITS as u32,
                buffer.as_mut_ptr().cast(),
                0,
            )
        };
        if ok == 0 {
            return None;
        }
        StaticWallpaperSelection::from_utf16(&buffer)
    }

    pub(super) fn apply(selection: &StaticWallpaperSelection) -> bool {
        let mut units = selection.as_units().to_vec();
        units.push(0);
        // SAFETY: `units` is a NUL-terminated UTF-16 string that outlives the call. The value is
        // the user's own captured selection; SPIF_UPDATEINIFILE is not used, so the persisted
        // profile value is untouched and only the shell repaints.
        unsafe {
            SystemParametersInfoW(
                SPI_SETDESKWALLPAPER,
                0,
                units.as_mut_ptr().cast(),
                SPIF_SENDCHANGE,
            ) != 0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(text: &str) -> StaticWallpaperSelection {
        let units: Vec<u16> = text.encode_utf16().collect();
        StaticWallpaperSelection::from_utf16(&units).expect("bounded")
    }

    #[test]
    fn default_consent_never_touches_the_wallpaper() {
        let captured = selection(r"C:\Users\x\Pictures\a.jpg");
        let outcome = restore_static_wallpaper_with(
            StaticWallpaperConsent::default(),
            Some(&captured),
            || panic!("must not read without consent"),
            |_| panic!("must not apply without consent"),
        );
        assert_eq!(outcome, RestoreOutcome::Skipped(RestoreSkip::ConsentDenied));
    }

    #[test]
    fn only_the_captured_unchanged_selection_is_reapplied() {
        let captured = selection(r"C:\Users\x\Pictures\a.jpg");
        let mut applied = None;
        let outcome = restore_static_wallpaper_with(
            StaticWallpaperConsent::Granted,
            Some(&captured),
            || Some(selection(r"c:/users/X/pictures/A.JPG")),
            |value| {
                applied = Some(value.clone());
                true
            },
        );
        assert_eq!(outcome, RestoreOutcome::Reapplied);
        assert_eq!(applied, Some(captured));
    }

    #[test]
    fn newer_external_selection_is_never_overwritten() {
        let captured = selection(r"C:\a.jpg");
        let outcome = restore_static_wallpaper_with(
            StaticWallpaperConsent::Granted,
            Some(&captured),
            || Some(selection(r"C:\b.jpg")),
            |_| panic!("a newer external selection must not be overwritten"),
        );
        assert_eq!(
            outcome,
            RestoreOutcome::Skipped(RestoreSkip::NewerExternalSelection)
        );
        // Switching from an image to a solid color is also an external selection.
        assert_eq!(
            plan_restore(
                StaticWallpaperConsent::Granted,
                Some(&captured),
                Some(&selection(""))
            ),
            Err(RestoreSkip::NewerExternalSelection)
        );
    }

    #[test]
    fn missing_capture_or_unreadable_current_is_never_guessed() {
        assert_eq!(
            restore_static_wallpaper_with(
                StaticWallpaperConsent::Granted,
                None,
                || panic!("nothing owned, nothing to read"),
                |_| panic!("nothing owned, nothing to apply"),
            ),
            RestoreOutcome::Skipped(RestoreSkip::NotCaptured)
        );
        assert_eq!(
            restore_static_wallpaper_with(
                StaticWallpaperConsent::Granted,
                Some(&selection(r"C:\a.jpg")),
                || None,
                |_| panic!("unknown current selection"),
            ),
            RestoreOutcome::Skipped(RestoreSkip::CurrentUnavailable)
        );
    }

    #[test]
    fn shell_refusal_is_reported_and_solid_color_is_a_valid_selection() {
        let solid = selection("");
        assert!(solid.is_solid_color());
        assert_eq!(
            restore_static_wallpaper_with(
                StaticWallpaperConsent::Granted,
                Some(&solid),
                || Some(selection("")),
                |_| false,
            ),
            RestoreOutcome::Failed
        );
    }

    #[test]
    fn selections_are_bounded_terminated_and_redacted() {
        let mut units: Vec<u16> = "C:\\a.jpg".encode_utf16().collect();
        units.extend([0, b'x' as u16]);
        let parsed = StaticWallpaperSelection::from_utf16(&units).expect("bounded");
        assert_eq!(parsed.as_units().len(), 8, "truncated at the terminator");
        assert!(
            !format!("{parsed:?}").contains("a.jpg"),
            "paths are never printed"
        );
        assert!(StaticWallpaperSelection::from_utf16(&vec![b'a' as u16; 40_000]).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn native_capture_reads_the_current_selection_without_changing_it() {
        let first = capture_static_wallpaper();
        let second = capture_static_wallpaper();
        assert_eq!(first, second, "reading is side-effect free");
        if let Some(selection) = first {
            assert!(selection.as_units().len() <= 260);
        }
    }
}
