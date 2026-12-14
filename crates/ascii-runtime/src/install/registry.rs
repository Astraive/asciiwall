//! Injectable per-user registry port (REL-003).
//!
//! Every key is relative to the signed-in user's hive (`HKEY_CURRENT_USER` in production) and must
//! live under `Software\`. There is no way to name `HKEY_LOCAL_MACHINE` or another user through this
//! port, so nothing written through it can require administrator rights. Tests use
//! [`MemoryRegistry`] or the Windows adapter bound to a private application hive file; neither
//! touches the real user registry.

use std::collections::BTreeMap;
use std::fmt;

use crate::startup::{AutostartError, AutostartStore, StartupScope};

/// Longest key path accepted, in characters (the native limit for one component is 255).
pub const MAX_KEY_CHARS: usize = 512;
/// Longest value name accepted, in characters.
pub const MAX_VALUE_NAME_CHARS: usize = 255;
/// Longest string value accepted, in characters.
pub const MAX_STRING_VALUE_CHARS: usize = 4096;

/// Per-user shell startup key.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// A typed registry value. Only the types AsciiWall writes are modelled; anything else reads back
/// as [`RegistryValue::Unsupported`] and is never treated as ours.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RegistryValue {
    /// `REG_SZ`.
    String(String),
    /// `REG_DWORD`.
    Dword(u32),
    /// Present, but of a type or size AsciiWall never writes.
    Unsupported,
}

impl RegistryValue {
    /// Convenience constructor for a string value.
    pub fn string(value: impl Into<String>) -> Self {
        Self::String(value.into())
    }
}

/// Typed registry failures.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RegistryError {
    /// The key path or value name is outside the per-user `Software\` subtree or malformed.
    InvalidKey(&'static str),
    /// A value is too large or contains control characters.
    InvalidValue(&'static str),
    /// The platform denied access.
    Denied,
    /// Any other platform failure, with a bounded description.
    Platform(String),
}

impl fmt::Display for RegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey(reason) => write!(formatter, "invalid registry key: {reason}"),
            Self::InvalidValue(reason) => write!(formatter, "invalid registry value: {reason}"),
            Self::Denied => formatter.write_str("access to the per-user registry was denied"),
            Self::Platform(detail) => write!(formatter, "registry operation failed: {detail}"),
        }
    }
}

impl std::error::Error for RegistryError {}

/// Validates a per-user key path: `Software\...`, backslash separated, no empty, `.` or `..`
/// component, no forward slash and no control character.
///
/// # Errors
///
/// Returns [`RegistryError::InvalidKey`] for any other shape.
pub fn validate_key(key: &str) -> Result<(), RegistryError> {
    if key.is_empty() || key.chars().count() > MAX_KEY_CHARS {
        return Err(RegistryError::InvalidKey("empty or oversized key path"));
    }
    if key.contains('/') || key.chars().any(char::is_control) {
        return Err(RegistryError::InvalidKey(
            "key path contains '/' or a control character",
        ));
    }
    let mut components = key.split('\\');
    if !components
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case("Software"))
    {
        return Err(RegistryError::InvalidKey("key must be under Software\\"));
    }
    if key
        .split('\\')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(RegistryError::InvalidKey(
            "key path has an empty or relative component",
        ));
    }
    if key.split('\\').count() < 2 {
        return Err(RegistryError::InvalidKey(
            "Software itself is never written",
        ));
    }
    Ok(())
}

/// Validates a value name (`""` is the key's default value).
///
/// # Errors
///
/// Returns [`RegistryError::InvalidKey`] for oversized names or control characters.
pub fn validate_name(name: &str) -> Result<(), RegistryError> {
    if name.chars().count() > MAX_VALUE_NAME_CHARS || name.chars().any(char::is_control) {
        return Err(RegistryError::InvalidKey(
            "value name is oversized or has a control character",
        ));
    }
    Ok(())
}

/// Validates a value before it is written.
///
/// # Errors
///
/// Returns [`RegistryError::InvalidValue`] for oversized strings, control characters or the
/// [`RegistryValue::Unsupported`] marker.
pub fn validate_value(value: &RegistryValue) -> Result<(), RegistryError> {
    match value {
        RegistryValue::String(text) => {
            if text.chars().count() > MAX_STRING_VALUE_CHARS || text.chars().any(char::is_control) {
                return Err(RegistryError::InvalidValue(
                    "string is oversized or has a control character",
                ));
            }
            Ok(())
        }
        RegistryValue::Dword(_) => Ok(()),
        RegistryValue::Unsupported => Err(RegistryError::InvalidValue("unsupported value type")),
    }
}

/// Per-user registry operations. Implementations validate keys with [`validate_key`] and write
/// only beneath the current user's hive.
pub trait RegistryPort {
    /// Reads `name` (`""` for the default value) under `key`; `None` when the key or value is
    /// absent.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] when the key is invalid or the platform fails.
    fn get(&self, key: &str, name: &str) -> Result<Option<RegistryValue>, RegistryError>;

    /// Creates `key` as needed and writes `value`.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] when the key or value is invalid or the platform fails.
    fn set(&mut self, key: &str, name: &str, value: &RegistryValue) -> Result<(), RegistryError>;

    /// Deletes one value; returns whether it existed.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] when the key is invalid or the platform fails.
    fn delete_value(&mut self, key: &str, name: &str) -> Result<bool, RegistryError>;

    /// Deletes `key` only when it has no values and no subkeys; returns whether it was deleted.
    /// A key that still holds another application's data is left alone.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError`] when the key is invalid or the platform fails.
    fn delete_key_if_empty(&mut self, key: &str) -> Result<bool, RegistryError>;
}

impl<R: RegistryPort + ?Sized> RegistryPort for &mut R {
    fn get(&self, key: &str, name: &str) -> Result<Option<RegistryValue>, RegistryError> {
        (**self).get(key, name)
    }

    fn set(&mut self, key: &str, name: &str, value: &RegistryValue) -> Result<(), RegistryError> {
        (**self).set(key, name, value)
    }

    fn delete_value(&mut self, key: &str, name: &str) -> Result<bool, RegistryError> {
        (**self).delete_value(key, name)
    }

    fn delete_key_if_empty(&mut self, key: &str) -> Result<bool, RegistryError> {
        (**self).delete_key_if_empty(key)
    }
}

fn fold(text: &str) -> String {
    text.to_lowercase()
}

/// In-memory per-user registry with case-insensitive keys and names, plus write-fault injection.
#[derive(Clone, Debug, Default)]
pub struct MemoryRegistry {
    keys: BTreeMap<String, BTreeMap<String, RegistryValue>>,
    writes: usize,
    fail_on_write: Option<usize>,
}

impl MemoryRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes the `n`th mutating call (0-based, counted from now) fail with
    /// [`RegistryError::Platform`].
    pub fn fail_on_write(&mut self, n: usize) {
        self.fail_on_write = Some(self.writes + n);
    }

    /// Whether a key exists.
    #[must_use]
    pub fn key_exists(&self, key: &str) -> bool {
        self.keys.contains_key(&fold(key))
    }

    /// Number of keys present.
    #[must_use]
    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    fn count_write(&mut self) -> Result<(), RegistryError> {
        let current = self.writes;
        self.writes += 1;
        if self.fail_on_write == Some(current) {
            self.fail_on_write = None;
            return Err(RegistryError::Platform("injected write fault".into()));
        }
        Ok(())
    }
}

impl RegistryPort for MemoryRegistry {
    fn get(&self, key: &str, name: &str) -> Result<Option<RegistryValue>, RegistryError> {
        validate_key(key)?;
        validate_name(name)?;
        Ok(self
            .keys
            .get(&fold(key))
            .and_then(|values| values.get(&fold(name)))
            .cloned())
    }

    fn set(&mut self, key: &str, name: &str, value: &RegistryValue) -> Result<(), RegistryError> {
        validate_key(key)?;
        validate_name(name)?;
        validate_value(value)?;
        self.count_write()?;
        // Creating a key creates its ancestors, as the native API does.
        let mut path = String::new();
        for part in key.split('\\') {
            if !path.is_empty() {
                path.push('\\');
            }
            path.push_str(part);
            self.keys.entry(fold(&path)).or_default();
        }
        self.keys
            .entry(fold(key))
            .or_default()
            .insert(fold(name), value.clone());
        Ok(())
    }

    fn delete_value(&mut self, key: &str, name: &str) -> Result<bool, RegistryError> {
        validate_key(key)?;
        validate_name(name)?;
        self.count_write()?;
        Ok(self
            .keys
            .get_mut(&fold(key))
            .is_some_and(|values| values.remove(&fold(name)).is_some()))
    }

    fn delete_key_if_empty(&mut self, key: &str) -> Result<bool, RegistryError> {
        validate_key(key)?;
        self.count_write()?;
        let folded = fold(key);
        let Some(values) = self.keys.get(&folded) else {
            return Ok(false);
        };
        let prefix = format!("{folded}\\");
        let has_subkeys = self.keys.keys().any(|other| other.starts_with(&prefix));
        if !values.is_empty() || has_subkeys {
            return Ok(false);
        }
        self.keys.remove(&folded);
        Ok(true)
    }
}

/// [`AutostartStore`] over the per-user `Run` key of any [`RegistryPort`].
#[derive(Debug)]
pub struct RegistryAutostartStore<R> {
    registry: R,
}

impl<R: RegistryPort> RegistryAutostartStore<R> {
    /// Wraps `registry`; entries are written to [`RUN_KEY`].
    pub fn new(registry: R) -> Self {
        Self { registry }
    }

    /// Returns the wrapped registry.
    pub fn into_inner(self) -> R {
        self.registry
    }
}

fn autostart_error(error: RegistryError) -> AutostartError {
    match error {
        RegistryError::Denied => AutostartError::Denied,
        other => AutostartError::Unknown(other.to_string()),
    }
}

impl<R: RegistryPort> AutostartStore for RegistryAutostartStore<R> {
    fn scope(&self) -> StartupScope {
        StartupScope::CurrentUser
    }

    fn read(&self, name: &str) -> Result<Option<String>, AutostartError> {
        match self.registry.get(RUN_KEY, name).map_err(autostart_error)? {
            None => Ok(None),
            Some(RegistryValue::String(command)) => Ok(Some(command)),
            // Wrong-typed or oversized values are not ours; report them as foreign text.
            Some(_) => Ok(Some("<foreign startup entry>".into())),
        }
    }

    fn write(&mut self, name: &str, command: &str) -> Result<(), AutostartError> {
        self.registry
            .set(RUN_KEY, name, &RegistryValue::string(command))
            .map_err(autostart_error)
    }

    fn delete(&mut self, name: &str) -> Result<bool, AutostartError> {
        self.registry
            .delete_value(RUN_KEY, name)
            .map_err(autostart_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_outside_the_per_user_software_tree_are_refused() {
        for bad in [
            "",
            "Software",
            r"SYSTEM\CurrentControlSet",
            r"Software\\Classes",
            r"Software\..\SAM",
            r"Software\Classes\.",
            "Software/Classes",
            "Software\\Cla\u{1}sses",
        ] {
            assert!(validate_key(bad).is_err(), "{bad:?} accepted");
        }
        validate_key(r"software\Classes\.asciiwall").unwrap();
        assert!(validate_value(&RegistryValue::string("a\nb")).is_err());
        assert!(validate_value(&RegistryValue::Unsupported).is_err());
        assert!(
            validate_value(&RegistryValue::String(
                "x".repeat(MAX_STRING_VALUE_CHARS + 1)
            ))
            .is_err()
        );
    }

    #[test]
    fn memory_registry_is_case_insensitive_and_keeps_non_empty_keys() {
        let mut registry = MemoryRegistry::new();
        registry
            .set(
                r"Software\Classes\.asciiwall",
                "",
                &RegistryValue::string("A"),
            )
            .unwrap();
        registry
            .set(
                r"Software\Classes\.ASCIIWALL\OpenWithProgids",
                "Other",
                &RegistryValue::string(""),
            )
            .unwrap();
        assert_eq!(
            registry.get(r"SOFTWARE\classes\.AsciiWall", "").unwrap(),
            Some(RegistryValue::string("A"))
        );
        assert!(
            registry
                .delete_value(r"Software\Classes\.asciiwall", "")
                .unwrap()
        );
        assert!(
            !registry
                .delete_value(r"Software\Classes\.asciiwall", "")
                .unwrap()
        );
        // Still has a subkey holding another application's value.
        assert!(
            !registry
                .delete_key_if_empty(r"Software\Classes\.asciiwall")
                .unwrap()
        );
        assert!(
            !registry
                .delete_key_if_empty(r"Software\Classes\.asciiwall\OpenWithProgids")
                .unwrap()
        );
        registry
            .delete_value(r"Software\Classes\.asciiwall\OpenWithProgids", "other")
            .unwrap();
        assert!(
            registry
                .delete_key_if_empty(r"Software\Classes\.asciiwall\OpenWithProgids")
                .unwrap()
        );
        assert!(
            registry
                .delete_key_if_empty(r"Software\Classes\.asciiwall")
                .unwrap()
        );
        assert!(!registry.key_exists(r"Software\Classes\.asciiwall"));
    }

    #[test]
    fn injected_write_fault_fails_exactly_once() {
        let mut registry = MemoryRegistry::new();
        registry.fail_on_write(1);
        registry
            .set(r"Software\A", "x", &RegistryValue::Dword(1))
            .unwrap();
        assert!(
            registry
                .set(r"Software\A", "y", &RegistryValue::Dword(2))
                .is_err()
        );
        registry
            .set(r"Software\A", "y", &RegistryValue::Dword(2))
            .unwrap();
    }

    #[test]
    fn autostart_store_uses_the_per_user_run_key() {
        use crate::startup::{AutostartController, AutostartEntry, AutostartStatus};
        let mut registry = MemoryRegistry::new();
        let entry = AutostartEntry::new("AsciiWall", "\"C:\\a.exe\" --autostart").unwrap();
        let mut controller =
            AutostartController::new(RegistryAutostartStore::new(&mut registry), entry).unwrap();
        controller.enable().unwrap();
        assert_eq!(controller.status().unwrap(), AutostartStatus::Enabled);
        controller.disable().unwrap();
        assert_eq!(controller.status().unwrap(), AutostartStatus::Disabled);
        drop(controller);
        registry
            .set(RUN_KEY, "AsciiWall", &RegistryValue::Dword(7))
            .unwrap();
        let store = RegistryAutostartStore::new(&mut registry);
        assert_eq!(
            store.read("AsciiWall").unwrap().as_deref(),
            Some("<foreign startup entry>")
        );
    }
}
