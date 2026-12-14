//! Per-user shell surfaces AsciiWall may own: the Apps & Features uninstall entry, the
//! consent-gated `.asciiwall` association and the consent-gated sign-in startup entry.
//!
//! Every surface is a list of exact `(key, name, value)` triples. Removal compares the value that
//! is present now with the one recorded at install time and removes only exact matches, so an
//! entry another application has since taken over is left alone.

use std::path::Path;

use super::registry::{RUN_KEY, RegistryValue};

/// File extension handled by the consent-gated association.
pub const PACKAGE_EXTENSION: &str = ".asciiwall";
/// Programmatic identifier for AsciiWall packages.
pub const PACKAGE_PROG_ID: &str = "AsciiWall.Package";
/// Per-user startup entry name (shared with the desktop app's `--enable-autostart`).
pub const AUTOSTART_NAME: &str = "AsciiWall";
/// Argument the startup entry passes so the launch waits for the desktop.
pub const AUTOSTART_ARGUMENT: &str = "--autostart";
/// Argument the association passes: inspect (and optionally import) only, never activate.
pub const INSPECT_ARGUMENT: &str = "--inspect-package";
/// Per-user Apps & Features entry.
pub const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\AsciiWall";

const CLASSES: &str = r"Software\Classes";

/// Which surface a registry value belongs to.
#[derive(
    Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Surface {
    /// Apps & Features entry; always written by the installer.
    UninstallEntry,
    /// `.asciiwall` association; written only with consent.
    Association,
    /// Sign-in startup entry; written only with consent.
    Autostart,
}

/// One registry value a surface consists of.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SurfaceValue {
    /// Owning surface.
    pub surface: Surface,
    /// Per-user key path.
    pub key: String,
    /// Value name (`""` for the default value).
    pub name: String,
    /// Exact value written.
    pub value: RegistryValue,
}

fn value(surface: Surface, key: &str, name: &str, value: RegistryValue) -> SurfaceValue {
    SurfaceValue {
        surface,
        key: key.to_owned(),
        name: name.to_owned(),
        value,
    }
}

/// Quotes an executable path for a command line. Paths containing `"` cannot be quoted safely.
#[must_use]
pub fn quoted(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if text.contains('"') || text.chars().any(char::is_control) {
        return None;
    }
    Some(format!("\"{text}\""))
}

/// The startup command for `desktop_exe`; identical to the desktop app's own `--enable-autostart`.
#[must_use]
pub fn autostart_command(desktop_exe: &Path) -> Option<String> {
    Some(format!("{} {AUTOSTART_ARGUMENT}", quoted(desktop_exe)?))
}

/// The association's open command: inspect the package, never activate it or run hooks.
#[must_use]
pub fn open_command(desktop_exe: &Path) -> Option<String> {
    Some(format!(
        "{} {INSPECT_ARGUMENT} \"%1\"",
        quoted(desktop_exe)?
    ))
}

/// Registry values of the consent-gated `.asciiwall` association.
#[must_use]
pub fn association_values(desktop_exe: &Path) -> Option<Vec<SurfaceValue>> {
    let open = open_command(desktop_exe)?;
    let icon = format!("{},0", quoted(desktop_exe)?);
    let extension = format!(r"{CLASSES}\{PACKAGE_EXTENSION}");
    let prog_id = format!(r"{CLASSES}\{PACKAGE_PROG_ID}");
    let a = Surface::Association;
    Some(vec![
        value(a, &extension, "", RegistryValue::string(PACKAGE_PROG_ID)),
        value(
            a,
            &format!(r"{extension}\OpenWithProgids"),
            PACKAGE_PROG_ID,
            RegistryValue::string(""),
        ),
        value(a, &prog_id, "", RegistryValue::string("AsciiWall package")),
        value(
            a,
            &prog_id,
            "FriendlyTypeName",
            RegistryValue::string("AsciiWall package"),
        ),
        value(
            a,
            &format!(r"{prog_id}\DefaultIcon"),
            "",
            RegistryValue::string(icon),
        ),
        value(
            a,
            &format!(r"{prog_id}\shell\open\command"),
            "",
            RegistryValue::string(open),
        ),
    ])
}

/// Keys the association creates, deepest first; each is removed only when empty.
#[must_use]
pub fn association_keys() -> Vec<String> {
    let extension = format!(r"{CLASSES}\{PACKAGE_EXTENSION}");
    let prog_id = format!(r"{CLASSES}\{PACKAGE_PROG_ID}");
    vec![
        format!(r"{prog_id}\shell\open\command"),
        format!(r"{prog_id}\shell\open"),
        format!(r"{prog_id}\shell"),
        format!(r"{prog_id}\DefaultIcon"),
        prog_id,
        format!(r"{extension}\OpenWithProgids"),
        extension,
    ]
}

/// Registry value of the consent-gated sign-in startup entry.
#[must_use]
pub fn autostart_values(desktop_exe: &Path) -> Option<Vec<SurfaceValue>> {
    Some(vec![value(
        Surface::Autostart,
        RUN_KEY,
        AUTOSTART_NAME,
        RegistryValue::string(autostart_command(desktop_exe)?),
    )])
}

/// Facts shown in Apps & Features.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UninstallEntryFacts<'a> {
    /// Install root.
    pub root: &'a Path,
    /// Installed setup/uninstaller executable.
    pub setup_exe: &'a Path,
    /// Installed desktop executable (icon).
    pub desktop_exe: &'a Path,
    /// Version shown to the user.
    pub version: &'a str,
    /// Installed size in KiB.
    pub size_kib: u32,
}

/// Registry values of the per-user Apps & Features entry.
#[must_use]
pub fn uninstall_entry_values(facts: &UninstallEntryFacts<'_>) -> Option<Vec<SurfaceValue>> {
    let setup = quoted(facts.setup_exe)?;
    let root = facts.root.to_str()?;
    let u = Surface::UninstallEntry;
    let string = |text: &str| RegistryValue::string(text);
    Some(vec![
        value(u, UNINSTALL_KEY, "DisplayName", string("AsciiWall")),
        value(u, UNINSTALL_KEY, "DisplayVersion", string(facts.version)),
        value(u, UNINSTALL_KEY, "Publisher", string("Astraive")),
        value(u, UNINSTALL_KEY, "InstallLocation", string(root)),
        value(
            u,
            UNINSTALL_KEY,
            "DisplayIcon",
            string(&format!("{},0", quoted(facts.desktop_exe)?)),
        ),
        value(
            u,
            UNINSTALL_KEY,
            "UninstallString",
            string(&format!("{setup} uninstall")),
        ),
        value(
            u,
            UNINSTALL_KEY,
            "QuietUninstallString",
            string(&format!("{setup} uninstall --quiet")),
        ),
        value(u, UNINSTALL_KEY, "NoModify", RegistryValue::Dword(1)),
        value(u, UNINSTALL_KEY, "NoRepair", RegistryValue::Dword(1)),
        value(
            u,
            UNINSTALL_KEY,
            "EstimatedSize",
            RegistryValue::Dword(facts.size_kib),
        ),
    ])
}

/// Keys the uninstall entry creates; removed only when empty.
#[must_use]
pub fn uninstall_entry_keys() -> Vec<String> {
    vec![UNINSTALL_KEY.to_owned()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::registry::validate_key;

    #[test]
    fn surfaces_stay_in_the_per_user_tree_and_quote_paths() {
        let exe = Path::new(r"C:\Users\a b\AppData\Local\Programs\AsciiWall\asciiwall-desktop.exe");
        let association = association_values(exe).unwrap();
        let autostart = autostart_values(exe).unwrap();
        let entry = uninstall_entry_values(&UninstallEntryFacts {
            root: exe.parent().unwrap(),
            setup_exe: &exe.with_file_name("asciiwall-setup.exe"),
            desktop_exe: exe,
            version: "0.1.0",
            size_kib: 10,
        })
        .unwrap();
        for item in association.iter().chain(&autostart).chain(&entry) {
            validate_key(&item.key).unwrap();
        }
        for key in association_keys().iter().chain(&uninstall_entry_keys()) {
            validate_key(key).unwrap();
        }
        assert_eq!(
            autostart[0].value,
            RegistryValue::string(format!("\"{}\" --autostart", exe.display()))
        );
        let open = association
            .iter()
            .find(|item| item.key.ends_with(r"shell\open\command"))
            .unwrap();
        assert_eq!(
            open.value,
            RegistryValue::string(format!("\"{}\" --inspect-package \"%1\"", exe.display()))
        );
        assert!(autostart_values(Path::new("C:\\a\"b.exe")).is_none());
    }
}
