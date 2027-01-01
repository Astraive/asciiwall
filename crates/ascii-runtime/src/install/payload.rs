//! Installer payload verification (REL-003).
//!
//! A payload is a directory staged by `packaging/windows/stage-portable.py`: the binaries,
//! `notices/` and an `inventory.json` listing every file with its SHA-256 and size. Before anything
//! is copied the installer checks the inventory shape, every file's bytes, the PE architecture of
//! each executable and, when a release public key is configured, a detached Ed25519 signature over
//! the exact inventory bytes. A payload never asks for a download at first run.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

/// Inventory file name inside a payload.
pub const INVENTORY_FILE: &str = "inventory.json";
/// Detached Ed25519 signature over the exact inventory bytes (64 raw bytes or 128 hex digits).
pub const SIGNATURE_FILE: &str = "inventory.json.sig";
/// Supported inventory schema.
pub const INVENTORY_SCHEMA: u32 = 1;
/// Upper bound on the inventory document.
pub const MAX_INVENTORY_BYTES: u64 = 4 * 1024 * 1024;
/// Upper bound on listed files.
pub const MAX_PAYLOAD_FILES: usize = 4096;
/// Upper bound on one payload file.
pub const MAX_PAYLOAD_FILE_BYTES: u64 = 1024 * 1024 * 1024;
/// Upper bound on a relative payload path, in characters.
pub const MAX_PAYLOAD_PATH_CHARS: usize = 200;
/// Marker that selects portable mode; never installed by the per-user installer.
pub const PORTABLE_MARKER: &str = "portable.marker";

/// The always-on wallpaper daemon: tray icon, wallpaper surfaces and the control endpoint.
pub const DAEMON_EXE: &str = "asciiwall-daemon.exe";
/// The daemon's executable name before APP-001. Sign-in and association values that still name
/// it are migrated to [`DAEMON_EXE`] on upgrade, and uninstall still recognises them.
pub const LEGACY_DESKTOP_EXE: &str = "asciiwall-desktop.exe";
/// Command-line interface.
pub const CLI_EXE: &str = "asciiwall.exe";
/// Per-user installer and uninstaller.
pub const SETUP_EXE: &str = "asciiwall-setup.exe";
/// Files every installable payload must contain.
pub const REQUIRED_FILES: [&str; 3] = [DAEMON_EXE, CLI_EXE, SETUP_EXE];

/// CPU architectures a payload can target.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Architecture {
    /// x86-64 (`IMAGE_FILE_MACHINE_AMD64`).
    X86_64,
    /// ARM64 (`IMAGE_FILE_MACHINE_ARM64`).
    Aarch64,
}

impl Architecture {
    /// The architecture this binary was built for, if a payload can target it.
    #[must_use]
    pub fn current() -> Option<Self> {
        match std::env::consts::ARCH {
            "x86_64" => Some(Self::X86_64),
            "aarch64" => Some(Self::Aarch64),
            _ => None,
        }
    }

    /// PE machine type.
    #[must_use]
    pub const fn pe_machine(self) -> u16 {
        match self {
            Self::X86_64 => 0x8664,
            Self::Aarch64 => 0xAA64,
        }
    }
}

/// One inventory entry.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InventoryFile {
    /// Relative `/`-separated path.
    pub path: String,
    /// Lowercase hex SHA-256.
    pub sha256: String,
    /// Exact size.
    pub bytes: u64,
}

/// `inventory.json` as written by the staging step.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    /// Must equal [`INVENTORY_SCHEMA`].
    pub schema_version: u32,
    /// Target architecture.
    pub architecture: Architecture,
    /// Whether production signing was applied to the binaries (Authenticode).
    pub signed: bool,
    /// Must be `false`: nothing is fetched at first run.
    pub downloads_at_first_run: bool,
    /// Version shown to the user; optional for older staging output.
    #[serde(default)]
    pub app_version: Option<String>,
    /// Every staged file.
    pub files: Vec<InventoryFile>,
}

/// How the payload's inventory signature was established.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PayloadTrust {
    /// A configured release key verified the detached inventory signature.
    ReleaseSigned,
    /// No release key is configured in this build: an explicitly labelled development payload.
    UnsignedDevelopment,
}

/// Typed payload failures.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PayloadError {
    /// The inventory is missing, oversized or not the expected JSON.
    Malformed(String),
    /// A listed path is absolute, escapes the payload or is otherwise unsafe.
    UnsafePath(String),
    /// A listed path appears twice (case-insensitively).
    DuplicatePath(String),
    /// A required file is not listed.
    MissingRequired(String),
    /// A listed file is absent or not a regular file.
    MissingFile(String),
    /// A listed file's bytes do not match the inventory.
    DigestMismatch(String),
    /// An executable or library targets another architecture, or is not a PE image.
    ArchitectureMismatch(String),
    /// The inventory targets another architecture than this installer.
    WrongPayloadArchitecture,
    /// The inventory asks for a download at first run.
    FirstRunDownload,
    /// A release key is configured but the signature is missing.
    SignatureMissing,
    /// The signature does not verify against the configured release key.
    SignatureInvalid,
    /// Filesystem failure.
    Io(String),
}

impl fmt::Display for PayloadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(detail) => {
                write!(formatter, "payload inventory is malformed: {detail}")
            }
            Self::UnsafePath(path) => write!(formatter, "payload path {path:?} is unsafe"),
            Self::DuplicatePath(path) => write!(formatter, "payload path {path:?} is listed twice"),
            Self::MissingRequired(path) => {
                write!(formatter, "payload does not list required file {path}")
            }
            Self::MissingFile(path) => write!(formatter, "payload file {path} is missing"),
            Self::DigestMismatch(path) => {
                write!(
                    formatter,
                    "payload file {path} does not match its recorded SHA-256"
                )
            }
            Self::ArchitectureMismatch(path) => {
                write!(
                    formatter,
                    "payload file {path} is not a PE image for this architecture"
                )
            }
            Self::WrongPayloadArchitecture => {
                formatter.write_str("payload targets a different CPU architecture")
            }
            Self::FirstRunDownload => {
                formatter.write_str("payload requests a first-run download; refused")
            }
            Self::SignatureMissing => formatter.write_str("payload inventory signature is missing"),
            Self::SignatureInvalid => {
                formatter.write_str("payload inventory signature does not verify")
            }
            Self::Io(detail) => write!(formatter, "payload i/o error: {detail}"),
        }
    }
}

impl std::error::Error for PayloadError {}

fn io_error(context: &str, error: &io::Error) -> PayloadError {
    PayloadError::Io(format!("{context}: {error}"))
}

/// Validates a payload-relative path and returns its native relative form.
///
/// # Errors
///
/// Returns [`PayloadError::UnsafePath`] for absolute, parent-relative, drive, stream, device or
/// oversized paths.
pub fn safe_relative_path(path: &str) -> Result<PathBuf, PayloadError> {
    let unsafe_path = || PayloadError::UnsafePath(path.to_owned());
    if path.is_empty()
        || path.chars().count() > MAX_PAYLOAD_PATH_CHARS
        || path.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
        || path.chars().any(char::is_control)
        || path.starts_with('/')
    {
        return Err(unsafe_path());
    }
    let mut out = PathBuf::new();
    for part in path.split('/') {
        let upper = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || ((upper.starts_with("COM") || upper.starts_with("LPT"))
                && upper.len() == 4
                && upper.as_bytes()[3].is_ascii_digit());
        if part.is_empty() || part == "." || part == ".." || part.ends_with(['.', ' ']) || reserved
        {
            return Err(unsafe_path());
        }
        out.push(part);
    }
    if out
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(unsafe_path());
    }
    Ok(out)
}

/// Lowercase hex SHA-256 of a file, bounded by `limit` bytes.
///
/// # Errors
///
/// Returns an I/O error, or `InvalidData` when the file exceeds `limit`.
pub fn sha256_file(path: &Path, limit: u64) -> io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; 1 << 16];
    let mut total = 0_u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        if total > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file exceeds its size bound",
            ));
        }
        digest.update(&buffer[..read]);
    }
    Ok((hex(&digest.finalize()), total))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Reads the PE machine type of `path`.
///
/// # Errors
///
/// Returns `InvalidData` for anything that is not a PE image.
pub fn pe_machine(path: &Path) -> io::Result<u16> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "not a PE image");
    let mut file = File::open(path)?;
    let mut head = [0_u8; 64];
    file.read_exact(&mut head).map_err(|_| invalid())?;
    if &head[..2] != b"MZ" {
        return Err(invalid());
    }
    let offset = u32::from_le_bytes([head[0x3C], head[0x3D], head[0x3E], head[0x3F]]);
    if u64::from(offset) > 64 * 1024 {
        return Err(invalid());
    }
    file.seek(SeekFrom::Start(u64::from(offset)))?;
    let mut signature = [0_u8; 6];
    file.read_exact(&mut signature).map_err(|_| invalid())?;
    if &signature[..4] != b"PE\0\0" {
        return Err(invalid());
    }
    Ok(u16::from_le_bytes([signature[4], signature[5]]))
}

fn is_pe_candidate(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".exe") || lower.ends_with(".dll")
}

/// A payload whose inventory, bytes, architecture and (when configured) signature verified.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedPayload {
    /// Payload directory.
    pub dir: PathBuf,
    /// Parsed inventory.
    pub inventory: Inventory,
    /// How trust was established.
    pub trust: PayloadTrust,
    /// SHA-256 of the exact inventory bytes.
    pub inventory_sha256: String,
}

impl VerifiedPayload {
    /// Files the per-user installer copies (everything except the portable marker).
    pub fn installable_files(&self) -> impl Iterator<Item = &InventoryFile> {
        self.inventory
            .files
            .iter()
            .filter(|file| !file.path.eq_ignore_ascii_case(PORTABLE_MARKER))
    }

    /// Total installed size in bytes.
    #[must_use]
    pub fn installed_bytes(&self) -> u64 {
        self.installable_files()
            .fold(0_u64, |sum, file| sum.saturating_add(file.bytes))
    }

    /// Version shown to the user.
    #[must_use]
    pub fn version(&self) -> &str {
        self.inventory
            .app_version
            .as_deref()
            .unwrap_or(env!("CARGO_PKG_VERSION"))
    }
}

fn parse_signature(raw: &[u8]) -> Option<Signature> {
    let bytes: Vec<u8> = if raw.len() == 64 {
        raw.to_vec()
    } else {
        let text = std::str::from_utf8(raw).ok()?.trim();
        if text.len() != 128 {
            return None;
        }
        (0..64)
            .map(|index| u8::from_str_radix(text.get(index * 2..index * 2 + 2)?, 16).ok())
            .collect::<Option<Vec<u8>>>()?
    };
    Signature::from_slice(&bytes).ok()
}

/// Verifies a detached Ed25519 signature over `message`.
///
/// # Errors
///
/// Returns [`PayloadError::SignatureInvalid`] for malformed keys or signatures and failed
/// verification.
pub fn verify_detached(
    message: &[u8],
    signature: &[u8],
    public_key: &[u8; 32],
) -> Result<(), PayloadError> {
    let key = VerifyingKey::from_bytes(public_key).map_err(|_| PayloadError::SignatureInvalid)?;
    let signature = parse_signature(signature).ok_or(PayloadError::SignatureInvalid)?;
    key.verify_strict(message, &signature)
        .map_err(|_| PayloadError::SignatureInvalid)
}

/// Loads and fully verifies the payload in `dir` for `architecture`. With `release_key` set, the
/// detached signature is mandatory; without it the payload is labelled unsigned development.
///
/// # Errors
///
/// Returns the first [`PayloadError`] found; nothing is written.
pub fn verify_payload(
    dir: &Path,
    architecture: Architecture,
    release_key: Option<&[u8; 32]>,
) -> Result<VerifiedPayload, PayloadError> {
    let inventory_path = dir.join(INVENTORY_FILE);
    let metadata = fs::metadata(&inventory_path).map_err(|e| io_error("inventory.json", &e))?;
    if !metadata.is_file() || metadata.len() > MAX_INVENTORY_BYTES {
        return Err(PayloadError::Malformed(
            "inventory.json is not a bounded file".into(),
        ));
    }
    let raw = fs::read(&inventory_path).map_err(|e| io_error("inventory.json", &e))?;
    let trust = match release_key {
        Some(key) => {
            let signature = match fs::read(dir.join(SIGNATURE_FILE)) {
                Ok(bytes) if bytes.len() <= 1024 => bytes,
                Ok(_) => return Err(PayloadError::SignatureInvalid),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Err(PayloadError::SignatureMissing);
                }
                Err(error) => return Err(io_error("inventory.json.sig", &error)),
            };
            verify_detached(&raw, &signature, key)?;
            PayloadTrust::ReleaseSigned
        }
        None => PayloadTrust::UnsignedDevelopment,
    };
    let inventory: Inventory =
        serde_json::from_slice(&raw).map_err(|e| PayloadError::Malformed(e.to_string()))?;
    if inventory.schema_version != INVENTORY_SCHEMA {
        return Err(PayloadError::Malformed(format!(
            "unsupported schema_version {}",
            inventory.schema_version
        )));
    }
    if inventory.downloads_at_first_run {
        return Err(PayloadError::FirstRunDownload);
    }
    if inventory.architecture != architecture {
        return Err(PayloadError::WrongPayloadArchitecture);
    }
    if inventory.files.is_empty() || inventory.files.len() > MAX_PAYLOAD_FILES {
        return Err(PayloadError::Malformed("file count out of bounds".into()));
    }
    if let Some(version) = &inventory.app_version
        && (version.is_empty() || version.len() > 64 || version.chars().any(char::is_control))
    {
        return Err(PayloadError::Malformed("app_version is invalid".into()));
    }
    let mut seen = BTreeSet::new();
    for file in &inventory.files {
        safe_relative_path(&file.path)?;
        if !seen.insert(file.path.to_lowercase()) {
            return Err(PayloadError::DuplicatePath(file.path.clone()));
        }
        if !is_sha256_hex(&file.sha256) || file.bytes > MAX_PAYLOAD_FILE_BYTES {
            return Err(PayloadError::Malformed(format!(
                "entry {} is invalid",
                file.path
            )));
        }
        if file.path.eq_ignore_ascii_case(INVENTORY_FILE)
            || file.path.eq_ignore_ascii_case(SIGNATURE_FILE)
        {
            return Err(PayloadError::UnsafePath(file.path.clone()));
        }
    }
    for required in REQUIRED_FILES {
        if !seen.contains(required) {
            return Err(PayloadError::MissingRequired(required.into()));
        }
    }
    if !seen.iter().any(|path| path.starts_with("notices/")) {
        return Err(PayloadError::MissingRequired("notices/".into()));
    }
    for file in &inventory.files {
        let path = dir.join(safe_relative_path(&file.path)?);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => {}
            _ => return Err(PayloadError::MissingFile(file.path.clone())),
        }
        let (digest, bytes) = sha256_file(&path, MAX_PAYLOAD_FILE_BYTES)
            .map_err(|_| PayloadError::DigestMismatch(file.path.clone()))?;
        if digest != file.sha256 || bytes != file.bytes {
            return Err(PayloadError::DigestMismatch(file.path.clone()));
        }
        if is_pe_candidate(&file.path) && pe_machine(&path).ok() != Some(architecture.pe_machine())
        {
            return Err(PayloadError::ArchitectureMismatch(file.path.clone()));
        }
    }
    Ok(VerifiedPayload {
        dir: dir.to_path_buf(),
        inventory,
        trust,
        inventory_sha256: hex(&Sha256::digest(&raw)),
    })
}

/// Writes `inventory.json` for every regular file under `dir` (tooling and tests; the release
/// staging step writes the same shape). Returns the inventory.
///
/// # Errors
///
/// Returns an I/O error, or `InvalidData` for unsafe file names.
pub fn write_inventory(
    dir: &Path,
    architecture: Architecture,
    signed: bool,
    app_version: Option<&str>,
) -> io::Result<Inventory> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in fs::read_dir(&current)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                let relative = entry
                    .path()
                    .strip_prefix(dir)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "path outside dir"))?
                    .to_str()
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 path"))?
                    .replace('\\', "/");
                if relative == INVENTORY_FILE || relative == SIGNATURE_FILE {
                    continue;
                }
                let (sha256, bytes) = sha256_file(&entry.path(), MAX_PAYLOAD_FILE_BYTES)?;
                files.push(InventoryFile {
                    path: relative,
                    sha256,
                    bytes,
                });
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let inventory = Inventory {
        schema_version: INVENTORY_SCHEMA,
        architecture,
        signed,
        downloads_at_first_run: false,
        app_version: app_version.map(str::to_owned),
        files,
    };
    let mut text = serde_json::to_string_pretty(&inventory)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    text.push('\n');
    fs::write(dir.join(INVENTORY_FILE), text)?;
    Ok(inventory)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_relative_paths_are_refused() {
        for bad in [
            "",
            "/abs",
            "..",
            "a/../b",
            "a//b",
            "C:/x",
            "a\\b",
            "file:stream",
            "notices/CON",
            "notices/com1.txt",
            "trailing.",
            "a/ b /c ",
        ] {
            assert!(safe_relative_path(bad).is_err(), "{bad:?} accepted");
        }
        assert_eq!(
            safe_relative_path("notices/FFmpeg-NOTICE.txt").unwrap(),
            Path::new("notices").join("FFmpeg-NOTICE.txt")
        );
        assert!(safe_relative_path("console.exe").is_ok());
    }

    #[test]
    fn signatures_accept_raw_or_hex_and_reject_tampering() {
        use ed25519_dalek::{Signer, SigningKey};
        let key = SigningKey::from_bytes(&[7_u8; 32]);
        let public = key.verifying_key().to_bytes();
        let message = b"inventory bytes";
        let signature = key.sign(message).to_bytes();
        verify_detached(message, &signature, &public).unwrap();
        verify_detached(message, hex(&signature).as_bytes(), &public).unwrap();
        assert_eq!(
            verify_detached(b"inventory bytez", &signature, &public),
            Err(PayloadError::SignatureInvalid)
        );
        assert_eq!(
            verify_detached(message, b"short", &public),
            Err(PayloadError::SignatureInvalid)
        );
    }
}
