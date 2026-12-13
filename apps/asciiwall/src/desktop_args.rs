// Command-line arguments for `asciiwall-desktop`.
//
// `asciiwall-desktop [--restore-static-wallpaper] [licensed-font-file]`
//
// Static wallpaper restoration is an explicit opt-in (WND-002): without the flag the desktop
// never touches the user's static wallpaper setting.

use std::{ffi::OsString, path::PathBuf};

use ascii_platform::StaticWallpaperConsent;

pub(crate) const USAGE: &str =
    "usage: asciiwall-desktop [--restore-static-wallpaper] [licensed-font-file.ttf]";
const RESTORE_FLAG: &str = "--restore-static-wallpaper";

/// Parsed desktop arguments.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct DesktopArgs {
    /// Caller-supplied font; `None` selects the system default.
    pub(crate) font: Option<PathBuf>,
    /// Consent for re-applying the captured static wallpaper after detach.
    pub(crate) restore: StaticWallpaperConsent,
}

/// Parses arguments after the program name. At most one font path and one restore flag.
pub(crate) fn parse_desktop_args(
    args: impl IntoIterator<Item = OsString>,
) -> Result<DesktopArgs, &'static str> {
    let mut parsed = DesktopArgs {
        font: None,
        restore: StaticWallpaperConsent::Denied,
    };
    for argument in args {
        if argument == RESTORE_FLAG {
            if parsed.restore == StaticWallpaperConsent::Granted {
                return Err(USAGE);
            }
            parsed.restore = StaticWallpaperConsent::Granted;
        } else if argument.to_string_lossy().starts_with("--") || parsed.font.is_some() {
            return Err(USAGE);
        } else {
            parsed.font = Some(PathBuf::from(argument));
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<DesktopArgs, &'static str> {
        parse_desktop_args(args.iter().map(OsString::from))
    }

    #[test]
    fn restoration_is_opt_in_and_font_is_optional() {
        assert_eq!(
            parse(&[]),
            Ok(DesktopArgs {
                font: None,
                restore: StaticWallpaperConsent::Denied,
            })
        );
        assert_eq!(
            parse(&["font.ttf"]).map(|args| args.restore),
            Ok(StaticWallpaperConsent::Denied)
        );
        let args = parse(&["--restore-static-wallpaper", "font.ttf"]).unwrap();
        assert_eq!(args.restore, StaticWallpaperConsent::Granted);
        assert_eq!(args.font, Some(PathBuf::from("font.ttf")));
        assert_eq!(
            parse(&["font.ttf", "--restore-static-wallpaper"]).map(|args| args.restore),
            Ok(StaticWallpaperConsent::Granted)
        );
    }

    #[test]
    fn unknown_flags_duplicates_and_extra_paths_are_rejected() {
        assert_eq!(parse(&["--restore"]), Err(USAGE));
        assert_eq!(parse(&["a.ttf", "b.ttf"]), Err(USAGE));
        assert_eq!(
            parse(&["--restore-static-wallpaper", "--restore-static-wallpaper"]),
            Err(USAGE)
        );
    }
}
