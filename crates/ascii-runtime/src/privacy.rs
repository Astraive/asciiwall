//! Minimized native diagnostics and package-need disclosure.
//!
//! Default diagnostics carry capability names and stable error codes only. Values that could
//! expose coordinates, window titles, document paths or media content are typed as
//! [`Sensitive`] and are replaced by a redaction marker in every preview and default export.
//! Document paths may be included only after a separate [`PathInclusionAck`]; coordinates, titles
//! and media content are never exportable.

use core::fmt;

use serde::Serialize;

use crate::capabilities::Feature;

/// Maximum entries retained in one diagnostics report.
pub const MAX_DIAGNOSTIC_ENTRIES: usize = 256;
/// Maximum fields per entry.
pub const MAX_DIAGNOSTIC_FIELDS: usize = 8;

/// Redaction marker prefix.
const REDACTED: &str = "<redacted:";

/// Kind of value that must not leave the process by default.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SensitiveKind {
    /// Pointer or window coordinates and sizes.
    Coordinates,
    /// Window titles.
    WindowTitle,
    /// Local document or media file path; exportable only with explicit acknowledgement.
    DocumentPath,
    /// Media content or filenames derived from it.
    MediaContent,
}

impl SensitiveKind {
    const fn tag(self) -> &'static str {
        match self {
            Self::Coordinates => "coordinates",
            Self::WindowTitle => "window-title",
            Self::DocumentPath => "path",
            Self::MediaContent => "media",
        }
    }
}

/// One diagnostic field value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiagnosticValue {
    /// Stable machine-readable code.
    Code(&'static str),
    /// A count or size that is not a coordinate.
    Count(u64),
    /// A flag.
    Flag(bool),
    /// A sensitive value that is redacted unless it is an acknowledged path.
    Sensitive(SensitiveKind, String),
}

/// A named capability event with an error code and a few typed fields.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagnosticEntry {
    capability: &'static str,
    code: &'static str,
    fields: Vec<(&'static str, DiagnosticValue)>,
}

impl DiagnosticEntry {
    /// Creates an entry naming a capability and a stable error/status code.
    #[must_use]
    pub fn new(capability: &'static str, code: &'static str) -> Self {
        Self {
            capability,
            code,
            fields: Vec::new(),
        }
    }

    /// Adds a field; fields beyond [`MAX_DIAGNOSTIC_FIELDS`] are dropped.
    #[must_use]
    pub fn with(mut self, name: &'static str, value: DiagnosticValue) -> Self {
        if self.fields.len() < MAX_DIAGNOSTIC_FIELDS {
            self.fields.push((name, value));
        }
        self
    }
}

/// Explicit, separate user action approving full paths in an export. Cannot be defaulted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PathInclusionAck(());

impl PathInclusionAck {
    /// Construct only from a dedicated "include full paths" confirmation in the UI.
    #[must_use]
    pub const fn from_explicit_user_action() -> Self {
        Self(())
    }
}

/// Bounded diagnostics collector.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DiagnosticsReport {
    entries: Vec<DiagnosticEntry>,
    dropped: u64,
}

impl DiagnosticsReport {
    /// Empty report.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records an entry; beyond the bound the entry is counted but not retained.
    pub fn record(&mut self, entry: DiagnosticEntry) {
        if self.entries.len() < MAX_DIAGNOSTIC_ENTRIES {
            self.entries.push(entry);
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    /// Number of retained entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no entry is retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Redacted text preview; this is also the default export.
    #[must_use]
    pub fn preview(&self) -> String {
        self.render(None)
    }

    /// Export with document paths included. Coordinates, titles and media content stay redacted.
    #[must_use]
    pub fn export_with_paths(&self, ack: PathInclusionAck) -> String {
        self.render(Some(ack))
    }

    fn render(&self, ack: Option<PathInclusionAck>) -> String {
        let mut out = String::new();
        for entry in &self.entries {
            out.push_str(entry.capability);
            out.push(' ');
            out.push_str(entry.code);
            for (name, value) in &entry.fields {
                out.push(' ');
                out.push_str(name);
                out.push('=');
                match value {
                    DiagnosticValue::Code(code) => out.push_str(code),
                    DiagnosticValue::Count(count) => out.push_str(&count.to_string()),
                    DiagnosticValue::Flag(flag) => {
                        out.push_str(if *flag { "true" } else { "false" })
                    }
                    DiagnosticValue::Sensitive(SensitiveKind::DocumentPath, path)
                        if ack.is_some() =>
                    {
                        out.push_str(path);
                    }
                    DiagnosticValue::Sensitive(kind, _) => {
                        out.push_str(REDACTED);
                        out.push_str(kind.tag());
                        out.push('>');
                    }
                }
            }
            out.push('\n');
        }
        if self.dropped > 0 {
            out.push_str(&format!("diagnostics dropped={}\n", self.dropped));
        }
        out
    }
}

/// Category of sensitive-looking content found by [`scan_for_sensitive`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Finding {
    /// A Windows drive/UNC path or a user-home style POSIX path.
    Path,
    /// `x=<n>`/`y=<n>` style coordinates, or a `title=` field.
    CoordinatesOrTitle,
}

/// Scans diagnostics text for native data that must not appear by default.
#[must_use]
pub fn scan_for_sensitive(text: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    let bytes = text.as_bytes();
    let mut path = false;
    let mut coords = false;
    for (index, window) in bytes.windows(3).enumerate() {
        if window[0].is_ascii_alphabetic()
            && window[1] == b':'
            && (window[2] == b'\\' || window[2] == b'/')
            && (index == 0 || !bytes[index - 1].is_ascii_alphanumeric())
        {
            path = true;
        }
        if window == b"\\\\?" || window.starts_with(b"\\\\") && window[2].is_ascii_alphanumeric() {
            path = true;
        }
    }
    for marker in ["/Users/", "/home/", "/mnt/", "/var/folders/"] {
        if text.contains(marker) {
            path = true;
        }
    }
    for marker in [" x=", " y=", " left=", " top=", " title=", " cursor="] {
        for (at, _) in text.match_indices(marker) {
            let rest = &text[at + marker.len()..];
            if marker.trim() == "title="
                || rest.starts_with(|c: char| c.is_ascii_digit() || c == '-')
            {
                coords = true;
            }
        }
    }
    if path {
        findings.push(Finding::Path);
    }
    if coords {
        findings.push(Finding::CoordinatesOrTitle);
    }
    findings
}

/// What applying a package says before the user opts in. It never grants anything.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ApplyDisclosure {
    /// Optional features the package declared, each still off until the user enables it.
    pub optional_features: Vec<&'static str>,
    /// Always false: a package cannot grant access.
    pub grants_access: bool,
    /// Always false: a package cannot enable network access.
    pub enables_network: bool,
    /// Always false: a package cannot change autostart.
    pub changes_autostart: bool,
    /// Always false: a package cannot install a shell extension.
    pub installs_extension: bool,
    /// Always false: import and apply never show an OS prompt.
    pub requests_os_prompt: bool,
}

/// Builds the disclosure shown by Apply from a package's declared optional needs.
#[must_use]
pub fn plan_apply_disclosure(declared_optional: &[Feature]) -> ApplyDisclosure {
    let mut optional_features: Vec<&'static str> = Vec::new();
    for feature in declared_optional {
        let name = feature.name();
        if !optional_features.contains(&name) {
            optional_features.push(name);
        }
    }
    ApplyDisclosure {
        optional_features,
        grants_access: false,
        enables_network: false,
        changes_autostart: false,
        installs_extension: false,
        requests_os_prompt: false,
    }
}

/// Network policy for the offline-capable core operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CoreOperation {
    /// Package import.
    Import,
    /// Media conversion.
    Convert,
    /// Local playback.
    Playback,
    /// Settings read/write.
    Settings,
    /// Export.
    Export,
    /// Preview before apply.
    Preview,
    /// Wallpaper assignment.
    Apply,
    /// Scene/variant editing.
    Edit,
    /// Baking frames to a local clip.
    Bake,
    /// Package/media inspection.
    Inspect,
    /// Search of the local library.
    LocalSearch,
}

impl CoreOperation {
    /// Every operation that must complete with all network access denied.
    pub const ALL: [CoreOperation; 11] = [
        Self::Import,
        Self::Convert,
        Self::Preview,
        Self::Apply,
        Self::Playback,
        Self::Edit,
        Self::Bake,
        Self::Export,
        Self::Inspect,
        Self::LocalSearch,
        Self::Settings,
    ];
}

/// Network-capable URL schemes that core operations must refuse.
const NETWORK_SCHEMES: [&str; 8] = ["http", "https", "ftp", "tcp", "udp", "rtmp", "rtsp", "tls"];

/// Reason a media source was refused for offline operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NetworkRefused;

impl fmt::Display for NetworkRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("network-denied")
    }
}

impl std::error::Error for NetworkRefused {}

/// Allows only local sources (plain paths and `file:`) for core operations; refuses every
/// network protocol, including FFmpeg protocol prefixes and `protocol_whitelist` bypasses.
pub fn require_local_source(_operation: CoreOperation, source: &str) -> Result<(), NetworkRefused> {
    let lowered = source.trim().to_ascii_lowercase();
    let is_windows_drive = lowered.len() >= 2
        && lowered.as_bytes()[0].is_ascii_alphabetic()
        && lowered.as_bytes()[1] == b':';
    if is_windows_drive {
        return Ok(());
    }
    let extended_local = lowered.starts_with("\\\\?\\") && !lowered.starts_with("\\\\?\\unc");
    if extended_local {
        return Ok(());
    }
    if lowered.starts_with("\\\\") || lowered.starts_with("//") {
        // UNC shares are network locations.
        return Err(NetworkRefused);
    }
    if let Some((scheme, _)) = lowered.split_once(':') {
        if scheme == "file" || scheme == "fd" || scheme == "pipe" {
            return Ok(());
        }
        if NETWORK_SCHEMES.contains(&scheme) || scheme.contains('+') || scheme.contains(',') {
            return Err(NetworkRefused);
        }
        // Unknown protocol prefixes (FFmpeg: concat:, subfile:, ...) may nest network inputs.
        if scheme.len() > 1
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(NetworkRefused);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> DiagnosticsReport {
        let mut report = DiagnosticsReport::new();
        report.record(
            DiagnosticEntry::new("input.pointer-global", "permission-revoked")
                .with(
                    "cursor",
                    DiagnosticValue::Sensitive(SensitiveKind::Coordinates, "x=1204,y=88".into()),
                )
                .with(
                    "window",
                    DiagnosticValue::Sensitive(
                        SensitiveKind::WindowTitle,
                        "Payroll.xlsx - Excel".into(),
                    ),
                )
                .with(
                    "source",
                    DiagnosticValue::Sensitive(
                        SensitiveKind::DocumentPath,
                        r"C:\Users\ada\Secret\clip.mp4".into(),
                    ),
                )
                .with(
                    "media",
                    DiagnosticValue::Sensitive(SensitiveKind::MediaContent, "frame-bytes".into()),
                )
                .with("count", DiagnosticValue::Count(3)),
        );
        report
    }

    #[test]
    fn default_preview_contains_no_sensitive_native_data() {
        let preview = fixture().preview();
        assert!(scan_for_sensitive(&preview).is_empty(), "{preview}");
        for leaked in ["1204", "Payroll", "Secret", r"C:\", "frame-bytes", "ada"] {
            assert!(!preview.contains(leaked), "leaked {leaked}: {preview}");
        }
        assert!(preview.contains("input.pointer-global permission-revoked"));
        assert!(preview.contains("<redacted:path>"));
    }

    #[test]
    fn explicit_path_inclusion_adds_only_paths() {
        let export = fixture().export_with_paths(PathInclusionAck::from_explicit_user_action());
        assert!(export.contains(r"C:\Users\ada\Secret\clip.mp4"));
        for leaked in ["1204", "Payroll", "frame-bytes"] {
            assert!(!export.contains(leaked), "leaked {leaked}");
        }
        assert_eq!(scan_for_sensitive(&export), vec![Finding::Path]);
    }

    #[test]
    fn scanner_detects_paths_coordinates_and_titles() {
        assert_eq!(
            scan_for_sensitive(r"open C:\docs\a.txt"),
            vec![Finding::Path]
        );
        assert_eq!(scan_for_sensitive("at /home/ada/x"), vec![Finding::Path]);
        assert_eq!(
            scan_for_sensitive("move x=10 y=2"),
            vec![Finding::CoordinatesOrTitle]
        );
        assert_eq!(
            scan_for_sensitive("win title=Inbox"),
            vec![Finding::CoordinatesOrTitle]
        );
        assert!(scan_for_sensitive("input.pointer-global permission-denied count=3").is_empty());
    }

    #[test]
    fn report_is_bounded() {
        let mut report = DiagnosticsReport::new();
        for _ in 0..(MAX_DIAGNOSTIC_ENTRIES + 5) {
            report.record(DiagnosticEntry::new("cap", "code"));
        }
        assert_eq!(report.len(), MAX_DIAGNOSTIC_ENTRIES);
        assert!(report.preview().contains("dropped=5"));
    }

    #[test]
    fn apply_disclosure_grants_nothing_and_never_prompts() {
        let disclosure = plan_apply_disclosure(&[
            Feature::PointerPosition,
            Feature::PointerPosition,
            Feature::WindowRectangles,
        ]);
        assert_eq!(
            disclosure.optional_features,
            vec!["input.pointer-global", "windows.geometry"]
        );
        assert!(!disclosure.grants_access);
        assert!(!disclosure.enables_network);
        assert!(!disclosure.changes_autostart);
        assert!(!disclosure.installs_extension);
        assert!(!disclosure.requests_os_prompt);
        assert!(plan_apply_disclosure(&[]).optional_features.is_empty());
    }

    #[test]
    fn offline_core_operations_refuse_network_sources() {
        for ok in [
            r"C:\media\a.mp4",
            "media/a.mp4",
            "file:///c:/a.mp4",
            r"\\?\C:\a.mp4",
        ] {
            assert!(
                require_local_source(CoreOperation::Convert, ok).is_ok(),
                "{ok}"
            );
        }
        for bad in [
            "https://example.com/a.mp4",
            "HTTP://x/a",
            "rtsp://cam/stream",
            "concat:https://x/a|b",
            "subfile,,start,0:https://x",
            r"\\server\share\a.mp4",
            "//server/share/a.mp4",
            "tcp://10.0.0.1:80",
        ] {
            assert!(
                require_local_source(CoreOperation::Import, bad).is_err(),
                "{bad}"
            );
        }
    }
}
