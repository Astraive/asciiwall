//! Bounded, read-only ZIP transport inspection (PKG-005).
//!
//! Inspection parses only the end-of-central-directory record, the central
//! directory and the local file headers. It never inflates data, never creates
//! a path derived from the archive and never decodes previews or media. The
//! result is an [`ArchivePlan`] that a streaming extractor consumes; the
//! extractor must still enforce actual-output counters against the planned
//! sizes. Header sizes are claims, not proof.
//!
//! Policy is strict by design: the archive must be exactly
//! `local records ++ central directory ++ end record` with no gaps, no
//! prepended or trailing bytes, no archive comment, no ZIP64 and no data
//! descriptors, so every byte has exactly one interpretation.
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::{Read, Seek, SeekFrom},
};

/// Hard ceiling for the compressed archive file.
pub const MAX_ARCHIVE_BYTES: u64 = 1_073_741_824;
/// Hard ceiling for the declared total of expanded file bytes.
pub const MAX_EXPANDED_BYTES: u64 = 2_147_483_648;
/// Hard ceiling for directory and file records, manifest included.
pub const MAX_ARCHIVE_ENTRIES: usize = 4096;
/// Maximum portable path length in characters (ASCII, so bytes).
pub const MAX_PATH_CHARS: usize = 240;
/// Maximum number of path components.
pub const MAX_PATH_COMPONENTS: usize = 8;
/// Maximum size of one ordinary asset.
pub const MAX_ASSET_BYTES: u64 = 1_073_741_824;
/// Maximum size of a font asset under `fonts/`.
pub const MAX_FONT_BYTES: u64 = 16_777_216;
/// Maximum size of a static preview under `previews/`.
pub const MAX_PREVIEW_BYTES: u64 = 8_388_608;
/// Name of the one required root manifest.
pub const MANIFEST_PATH: &str = "manifest.json";

const MAX_EXTRA_BYTES: usize = 256;
const MAX_CD_BYTES: u64 = MAX_ARCHIVE_ENTRIES as u64 * (46 + MAX_PATH_CHARS as u64 + 1 + 256);
const MAX_LOCATION_CHARS: usize = 80;

const SIG_LOCAL: u32 = 0x0403_4b50;
const SIG_CENTRAL: u32 = 0x0201_4b50;
const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_ZIP64_LOCATOR: u32 = 0x0706_4b50;
const SIG_SPANNED: u32 = 0x0807_4b50;
const EOCD_LEN: u64 = 22;
const CENTRAL_LEN: usize = 46;
const LOCAL_LEN: u64 = 30;

/// Stable archive error codes. `as_str` values never change meaning.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArchiveErrorCode {
    Io,
    NotZip,
    ArchiveTooLarge,
    TooManyEntries,
    ExpandedTooLarge,
    EntryTooLarge,
    Multipart,
    Zip64Unsupported,
    Encrypted,
    UnsupportedMethod,
    UnsupportedFlags,
    AmbiguousExtraField,
    AmbiguousFilename,
    InvalidPath,
    DuplicateEntry,
    CaseCollision,
    PrefixCollision,
    Link,
    SpecialFile,
    ExecutableEntry,
    NestedArchive,
    MissingManifest,
    MultipleManifests,
    EnclosingFolder,
    HeaderMismatch,
    OverlappingRecords,
    MalformedStructure,
}

impl ArchiveErrorCode {
    /// Stable machine-readable code.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Io => "archive.io",
            Self::NotZip => "archive.not_zip",
            Self::ArchiveTooLarge => "archive.too_large",
            Self::TooManyEntries => "archive.too_many_entries",
            Self::ExpandedTooLarge => "archive.expanded_too_large",
            Self::EntryTooLarge => "archive.entry_too_large",
            Self::Multipart => "archive.multipart",
            Self::Zip64Unsupported => "archive.zip64_unsupported",
            Self::Encrypted => "archive.encrypted",
            Self::UnsupportedMethod => "archive.unsupported_method",
            Self::UnsupportedFlags => "archive.unsupported_flags",
            Self::AmbiguousExtraField => "archive.ambiguous_extra_field",
            Self::AmbiguousFilename => "archive.ambiguous_filename",
            Self::InvalidPath => "archive.invalid_path",
            Self::DuplicateEntry => "archive.duplicate_entry",
            Self::CaseCollision => "archive.case_collision",
            Self::PrefixCollision => "archive.prefix_collision",
            Self::Link => "archive.link",
            Self::SpecialFile => "archive.special_file",
            Self::ExecutableEntry => "archive.executable_entry",
            Self::NestedArchive => "archive.nested_archive",
            Self::MissingManifest => "archive.missing_manifest",
            Self::MultipleManifests => "archive.multiple_manifests",
            Self::EnclosingFolder => "archive.enclosing_folder",
            Self::HeaderMismatch => "archive.header_mismatch",
            Self::OverlappingRecords => "archive.overlapping_records",
            Self::MalformedStructure => "archive.malformed_structure",
        }
    }
}

/// Typed archive failure with a sanitized, bounded location.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchiveError {
    pub code: ArchiveErrorCode,
    /// Entry path or `$` for archive-level failures; printable ASCII only and
    /// at most 80 characters. Never usable as a filesystem path.
    pub location: String,
    pub message: String,
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at {}: {}",
            self.code.as_str(),
            self.location,
            self.message
        )
    }
}

impl std::error::Error for ArchiveError {}

fn err(code: ArchiveErrorCode, location: &[u8], message: &str) -> ArchiveError {
    ArchiveError {
        code,
        location: sanitize_location(location),
        message: message.into(),
    }
}

fn archive_err(code: ArchiveErrorCode, message: &str) -> ArchiveError {
    err(code, b"$", message)
}

fn sanitize_location(raw: &[u8]) -> String {
    let mut out = String::new();
    for (count, byte) in raw.iter().enumerate() {
        if count == MAX_LOCATION_CHARS {
            out.push_str("...");
            break;
        }
        out.push(if byte.is_ascii_graphic() {
            char::from(*byte)
        } else {
            '?'
        });
    }
    out
}

/// Reason a path is not a v1 portable package path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathError {
    Empty,
    TooLong,
    TooManyComponents,
    NonAscii,
    Absolute,
    Backslash,
    Colon,
    EmptyComponent,
    DotComponent,
    TrailingDotOrSpace,
    InvalidCharacter,
    ReservedName,
}

impl PathError {
    /// Stable machine-readable code.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "path.empty",
            Self::TooLong => "path.too_long",
            Self::TooManyComponents => "path.too_many_components",
            Self::NonAscii => "path.non_ascii",
            Self::Absolute => "path.absolute",
            Self::Backslash => "path.backslash",
            Self::Colon => "path.colon",
            Self::EmptyComponent => "path.empty_component",
            Self::DotComponent => "path.dot_component",
            Self::TrailingDotOrSpace => "path.trailing_dot_or_space",
            Self::InvalidCharacter => "path.invalid_character",
            Self::ReservedName => "path.reserved_name",
        }
    }
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for PathError {}

fn is_reserved_device(component: &str) -> bool {
    let base = component.split('.').next().unwrap_or("");
    matches!(base, "con" | "prn" | "aux" | "nul" | "conin$" | "conout$")
        || ["com", "lpt"].iter().any(|prefix| {
            base.strip_prefix(prefix)
                .is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9']))
        })
}

/// Validates a portable package path (file path, or directory path without its
/// trailing slash). Dangerous names are rejected, never normalized.
pub fn validate_portable_path(path: &[u8]) -> Result<(), PathError> {
    if path.is_empty() {
        return Err(PathError::Empty);
    }
    if !path.is_ascii() {
        return Err(PathError::NonAscii);
    }
    if path.contains(&b'\\') {
        return Err(PathError::Backslash);
    }
    if path.contains(&b':') {
        return Err(PathError::Colon);
    }
    if path.len() > MAX_PATH_CHARS {
        return Err(PathError::TooLong);
    }
    if path[0] == b'/' {
        return Err(PathError::Absolute);
    }
    let mut components = 0usize;
    for raw in path.split(|b| *b == b'/') {
        components += 1;
        if components > MAX_PATH_COMPONENTS {
            return Err(PathError::TooManyComponents);
        }
        if raw.is_empty() {
            return Err(PathError::EmptyComponent);
        }
        if raw == b"." || raw == b".." {
            return Err(PathError::DotComponent);
        }
        if matches!(raw.last(), Some(b'.' | b' ')) {
            return Err(PathError::TrailingDotOrSpace);
        }
        if !raw
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.'))
        {
            return Err(PathError::InvalidCharacter);
        }
        // Validated ASCII above, so this cannot fail.
        let text = std::str::from_utf8(raw).map_err(|_| PathError::NonAscii)?;
        if is_reserved_device(text) {
            return Err(PathError::ReservedName);
        }
    }
    Ok(())
}

/// Compression method admitted by v1.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompressionMethod {
    Store,
    Deflate,
}

/// Kind of an inspected record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    File,
    Directory,
}

/// One accepted record of the inspected-entry plan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InspectedEntry {
    /// Validated portable path; directories have no trailing slash.
    pub path: String,
    pub kind: EntryKind,
    pub method: CompressionMethod,
    /// Compressed length of the entry data (verified against the local header).
    pub compressed_size: u64,
    /// Declared expanded length. The extractor must enforce it as a hard cap
    /// on actual output.
    pub uncompressed_size: u64,
    pub crc32: u32,
    /// Offset of the local file header.
    pub local_header_offset: u64,
    /// Offset of the first data byte.
    pub data_offset: u64,
}

/// Result of inspection: the only input a streaming extractor may consume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchivePlan {
    pub archive_len: u64,
    /// Entries in central-directory order.
    pub entries: Vec<InspectedEntry>,
    /// Sum of declared expanded file bytes (checked, within budget).
    pub declared_expanded_bytes: u64,
}

struct Record {
    name: Vec<u8>,
    flags: u16,
    method: u16,
    crc: u32,
    csize: u32,
    usize_: u32,
    lho: u32,
    is_dir: bool,
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn read_at<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
    len: usize,
) -> Result<Vec<u8>, ArchiveError> {
    let mut buf = vec![0u8; len];
    reader
        .seek(SeekFrom::Start(offset))
        .and_then(|_| reader.read_exact(&mut buf))
        .map_err(|_| {
            archive_err(
                ArchiveErrorCode::Io,
                "archive ended before a declared record",
            )
        })?;
    Ok(buf)
}

fn check_extra(extra: &[u8], location: &[u8]) -> Result<(), ArchiveError> {
    let mut rest = extra;
    while !rest.is_empty() {
        if rest.len() < 4 {
            return Err(err(
                ArchiveErrorCode::AmbiguousExtraField,
                location,
                "malformed extra field",
            ));
        }
        let id = le16(rest, 0);
        let len = usize::from(le16(rest, 2));
        if rest.len() < 4 + len {
            return Err(err(
                ArchiveErrorCode::AmbiguousExtraField,
                location,
                "extra field overruns its block",
            ));
        }
        match id {
            0x0001 => {
                return Err(err(
                    ArchiveErrorCode::Zip64Unsupported,
                    location,
                    "ZIP64 extra field is not allowed",
                ));
            }
            0x9901 | 0x0017 => {
                return Err(err(
                    ArchiveErrorCode::Encrypted,
                    location,
                    "encryption extra field is not allowed",
                ));
            }
            // Unicode path/comment overrides would give the name two readings.
            0x7075 | 0x6375 => {
                return Err(err(
                    ArchiveErrorCode::AmbiguousFilename,
                    location,
                    "unicode name extra field is not allowed",
                ));
            }
            _ => {}
        }
        rest = &rest[4 + len..];
    }
    Ok(())
}

fn archive_extension_or_executable(path: &str) -> Option<ArchiveErrorCode> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.').map(|(_, e)| e)?;
    match ext {
        "zip" | "asciiwall" | "jar" | "apk" | "7z" | "rar" | "gz" | "tgz" | "tar" | "xz"
        | "bz2" | "zst" | "cab" | "iso" | "lz" | "lzma" => Some(ArchiveErrorCode::NestedArchive),
        "exe" | "dll" | "com" | "bat" | "cmd" | "ps1" | "psm1" | "sh" | "msi" | "scr" | "js"
        | "mjs" | "vbs" | "wsf" | "lnk" | "so" | "dylib" | "app" | "jar_" | "wasm" | "wgsl"
        | "py" | "pl" | "rb" | "hta" | "reg" => Some(ArchiveErrorCode::ExecutableEntry),
        _ => None,
    }
}

/// Magic-number sniff for nested-archive and executable content.
///
/// Extractors must apply this to the first bytes of actual inflated output, because
/// [`inspect_archive`] can only sniff Stored data.
pub fn sniff_forbidden_content(head: &[u8]) -> Option<ArchiveErrorCode> {
    magic_is_archive_or_executable(head)
}

fn magic_is_archive_or_executable(head: &[u8]) -> Option<ArchiveErrorCode> {
    let starts = |m: &[u8]| head.starts_with(m);
    if starts(b"PK\x03\x04")
        || starts(b"PK\x05\x06")
        || starts(b"7z\xBC\xAF\x27\x1C")
        || starts(b"Rar!\x1A\x07")
        || starts(&[0x1F, 0x8B])
        || starts(b"BZh")
        || starts(&[0xFD, b'7', b'z', b'X', b'Z', 0x00])
        || starts(&[0x28, 0xB5, 0x2F, 0xFD])
    {
        return Some(ArchiveErrorCode::NestedArchive);
    }
    if starts(b"MZ")
        || starts(b"\x7FELF")
        || starts(&[0xCF, 0xFA, 0xED, 0xFE])
        || starts(&[0xCA, 0xFE, 0xBA, 0xBE])
        || starts(b"#!")
        || starts(b"\0asm")
    {
        return Some(ArchiveErrorCode::ExecutableEntry);
    }
    None
}

fn path_error_code(error: PathError) -> ArchiveErrorCode {
    match error {
        PathError::NonAscii => ArchiveErrorCode::AmbiguousFilename,
        _ => ArchiveErrorCode::InvalidPath,
    }
}

fn size_cap(path: &str) -> u64 {
    if path == MANIFEST_PATH {
        1_048_576
    } else if path.starts_with("fonts/") {
        MAX_FONT_BYTES
    } else if path.starts_with("previews/") {
        MAX_PREVIEW_BYTES
    } else {
        MAX_ASSET_BYTES
    }
}

/// Maps the central-directory attribute bits onto the link/special-file policy.
fn check_attributes(
    made_by: u16,
    external: u32,
    name_is_dir: bool,
    location: &[u8],
) -> Result<(), ArchiveError> {
    let host = made_by >> 8;
    if host == 3 {
        let mode = external >> 16;
        match mode & 0o170_000 {
            0 | 0o100_000 => {
                if mode & 0o170_000 != 0 && name_is_dir {
                    return Err(err(
                        ArchiveErrorCode::HeaderMismatch,
                        location,
                        "regular-file mode on a directory record",
                    ));
                }
            }
            0o040_000 => {
                if !name_is_dir {
                    return Err(err(
                        ArchiveErrorCode::HeaderMismatch,
                        location,
                        "directory mode on a file record",
                    ));
                }
            }
            0o120_000 => {
                return Err(err(
                    ArchiveErrorCode::Link,
                    location,
                    "symbolic link record",
                ));
            }
            _ => {
                return Err(err(
                    ArchiveErrorCode::SpecialFile,
                    location,
                    "device, pipe or socket record",
                ));
            }
        }
    }
    // MS-DOS attribute byte: 0x40 device, 0x400 reparse point (Windows links).
    if external & 0x40 != 0 {
        return Err(err(
            ArchiveErrorCode::SpecialFile,
            location,
            "device attribute set",
        ));
    }
    if external & 0x400 != 0 {
        return Err(err(
            ArchiveErrorCode::Link,
            location,
            "reparse-point attribute set",
        ));
    }
    Ok(())
}

fn check_flags(flags: u16, location: &[u8]) -> Result<(), ArchiveError> {
    if flags & 0x0041 != 0 {
        return Err(err(
            ArchiveErrorCode::Encrypted,
            location,
            "encrypted record",
        ));
    }
    // Only bit 11 (UTF-8 name flag) is tolerated: names are ASCII, so it does
    // not change their meaning. Data descriptors (bit 3) hide sizes.
    if flags & !0x0800 != 0 {
        return Err(err(
            ArchiveErrorCode::UnsupportedFlags,
            location,
            "unsupported general-purpose flags",
        ));
    }
    Ok(())
}

fn parse_method(method: u16, location: &[u8]) -> Result<CompressionMethod, ArchiveError> {
    match method {
        0 => Ok(CompressionMethod::Store),
        8 => Ok(CompressionMethod::Deflate),
        _ => Err(err(
            ArchiveErrorCode::UnsupportedMethod,
            location,
            "only Store and Deflate are admitted",
        )),
    }
}

/// Inspects a ZIP archive without extracting anything.
///
/// On success every record satisfies the v1 transport policy and the plan is
/// internally consistent (central and local headers agree, records tile the
/// archive contiguously). The reader is only read, never written. Stored data
/// is sniffed for nested-archive and executable magic using at most eight
/// bytes per record; Deflate data is never inflated, so the extractor must
/// repeat the sniff on actual output.
pub fn inspect_archive<R: Read + Seek>(reader: &mut R) -> Result<ArchivePlan, ArchiveError> {
    let len = reader
        .seek(SeekFrom::End(0))
        .map_err(|_| archive_err(ArchiveErrorCode::Io, "cannot determine archive length"))?;
    if len > MAX_ARCHIVE_BYTES {
        return Err(archive_err(
            ArchiveErrorCode::ArchiveTooLarge,
            "archive exceeds 1073741824 bytes",
        ));
    }
    if len < EOCD_LEN {
        return Err(archive_err(
            ArchiveErrorCode::NotZip,
            "archive is too short",
        ));
    }
    let eocd_pos = len - EOCD_LEN;
    let eocd = read_at(reader, eocd_pos, EOCD_LEN as usize)?;
    if le32(&eocd, 0) != SIG_EOCD {
        return Err(archive_err(
            ArchiveErrorCode::NotZip,
            "no end-of-central-directory record at the end of the archive (comments and trailing bytes are not allowed)",
        ));
    }
    if le16(&eocd, 20) != 0 {
        return Err(archive_err(
            ArchiveErrorCode::MalformedStructure,
            "archive comment is not allowed",
        ));
    }
    if eocd_pos >= 20 {
        let locator = read_at(reader, eocd_pos - 20, 4)?;
        if le32(&locator, 0) == SIG_ZIP64_LOCATOR {
            return Err(archive_err(
                ArchiveErrorCode::Zip64Unsupported,
                "ZIP64 is not allowed",
            ));
        }
    }
    let first = read_at(reader, 0, 4)?;
    if le32(&first, 0) == SIG_SPANNED {
        return Err(archive_err(
            ArchiveErrorCode::Multipart,
            "multi-volume marker",
        ));
    }
    if le16(&eocd, 4) != 0 || le16(&eocd, 6) != 0 {
        return Err(archive_err(
            ArchiveErrorCode::Multipart,
            "archive spans multiple disks",
        ));
    }
    let on_disk = le16(&eocd, 8);
    let total = le16(&eocd, 10);
    let cd_size = u64::from(le32(&eocd, 12));
    let cd_offset = u64::from(le32(&eocd, 16));
    if on_disk != total {
        return Err(archive_err(
            ArchiveErrorCode::Multipart,
            "entry counts disagree across disks",
        ));
    }
    if total == u16::MAX || cd_size == u64::from(u32::MAX) || cd_offset == u64::from(u32::MAX) {
        return Err(archive_err(
            ArchiveErrorCode::Zip64Unsupported,
            "ZIP64 sentinel in end record",
        ));
    }
    if usize::from(total) > MAX_ARCHIVE_ENTRIES {
        return Err(archive_err(
            ArchiveErrorCode::TooManyEntries,
            "more than 4096 records",
        ));
    }
    if cd_size > MAX_CD_BYTES {
        return Err(archive_err(
            ArchiveErrorCode::TooManyEntries,
            "central directory exceeds its metadata budget",
        ));
    }
    match cd_offset.checked_add(cd_size) {
        Some(end) if end == eocd_pos => {}
        Some(end) if end > eocd_pos => {
            return Err(archive_err(
                ArchiveErrorCode::OverlappingRecords,
                "central directory overlaps the end record",
            ));
        }
        _ => {
            return Err(archive_err(
                ArchiveErrorCode::MalformedStructure,
                "central directory does not end at the end record",
            ));
        }
    }
    let cd_len = usize::try_from(cd_size).map_err(|_| {
        archive_err(
            ArchiveErrorCode::MalformedStructure,
            "central directory size",
        )
    })?;
    let cd = read_at(reader, cd_offset, cd_len)?;

    let mut pos = 0usize;
    let mut records: Vec<Record> = Vec::with_capacity(usize::from(total));
    for _ in 0..total {
        let rest = &cd[pos..];
        if rest.len() < CENTRAL_LEN || le32(rest, 0) != SIG_CENTRAL {
            return Err(archive_err(
                ArchiveErrorCode::MalformedStructure,
                "central directory record is truncated or has a bad signature",
            ));
        }
        let nlen = usize::from(le16(rest, 28));
        let elen = usize::from(le16(rest, 30));
        let clen = usize::from(le16(rest, 32));
        let end = CENTRAL_LEN + nlen + elen + clen;
        if rest.len() < end {
            return Err(archive_err(
                ArchiveErrorCode::MalformedStructure,
                "central directory record overruns the directory",
            ));
        }
        let name = rest[CENTRAL_LEN..CENTRAL_LEN + nlen].to_vec();
        let extra = &rest[CENTRAL_LEN + nlen..CENTRAL_LEN + nlen + elen];
        if clen != 0 {
            return Err(err(
                ArchiveErrorCode::MalformedStructure,
                &name,
                "entry comments are not allowed",
            ));
        }
        if elen > MAX_EXTRA_BYTES {
            return Err(err(
                ArchiveErrorCode::AmbiguousExtraField,
                &name,
                "extra field exceeds its budget",
            ));
        }
        check_flags(le16(rest, 8), &name)?;
        check_extra(extra, &name)?;
        if le16(rest, 34) != 0 {
            return Err(err(
                ArchiveErrorCode::Multipart,
                &name,
                "record starts on another disk",
            ));
        }
        let (csize, usize_, lho) = (le32(rest, 20), le32(rest, 24), le32(rest, 42));
        if csize == u32::MAX || usize_ == u32::MAX || lho == u32::MAX {
            return Err(err(
                ArchiveErrorCode::Zip64Unsupported,
                &name,
                "ZIP64 sentinel in record",
            ));
        }
        let is_dir = name.last() == Some(&b'/');
        check_attributes(le16(rest, 4), le32(rest, 38), is_dir, &name)?;
        records.push(Record {
            name,
            flags: le16(rest, 8),
            method: le16(rest, 10),
            crc: le32(rest, 16),
            csize,
            usize_,
            lho,
            is_dir,
        });
        pos += end;
    }
    if pos != cd.len() {
        return Err(archive_err(
            ArchiveErrorCode::MalformedStructure,
            "central directory has trailing bytes",
        ));
    }

    // Names, kinds, collisions.
    let mut seen: BTreeMap<String, (String, bool)> = BTreeMap::new();
    let mut files: BTreeSet<String> = BTreeSet::new();
    let mut manifests = 0usize;
    let mut entries: Vec<InspectedEntry> = Vec::with_capacity(records.len());
    let mut expanded: u64 = 0;
    for rec in &records {
        let method = parse_method(rec.method, &rec.name)?;
        let stripped: &[u8] = if rec.is_dir {
            &rec.name[..rec.name.len() - 1]
        } else {
            &rec.name
        };
        if !stripped.is_ascii() {
            return Err(err(
                ArchiveErrorCode::AmbiguousFilename,
                &rec.name,
                "non-ASCII filename bytes",
            ));
        }
        let text = String::from_utf8_lossy(stripped).into_owned();
        let folded = text.to_ascii_lowercase();
        if let Some((original, was_dir)) = seen.get(&folded) {
            let code = if *original != text {
                ArchiveErrorCode::CaseCollision
            } else if *was_dir == rec.is_dir {
                ArchiveErrorCode::DuplicateEntry
            } else {
                ArchiveErrorCode::PrefixCollision
            };
            return Err(err(code, &rec.name, "colliding record names"));
        }
        validate_portable_path(stripped)
            .map_err(|e| err(path_error_code(e), &rec.name, e.as_str()))?;
        if let Some(code) = archive_extension_or_executable(&text) {
            return Err(err(code, &rec.name, "disguised archive or executable"));
        }
        seen.insert(folded, (text.clone(), rec.is_dir));
        if rec.is_dir {
            if rec.csize != 0
                || rec.usize_ != 0
                || rec.crc != 0
                || method != CompressionMethod::Store
            {
                return Err(err(
                    ArchiveErrorCode::HeaderMismatch,
                    &rec.name,
                    "directory record carries data",
                ));
            }
        } else {
            files.insert(text.clone());
            if text == MANIFEST_PATH {
                manifests += 1;
            }
            if method == CompressionMethod::Store && rec.csize != rec.usize_ {
                return Err(err(
                    ArchiveErrorCode::HeaderMismatch,
                    &rec.name,
                    "stored record has different compressed and expanded sizes",
                ));
            }
            if u64::from(rec.usize_) > size_cap(&text) {
                return Err(err(
                    ArchiveErrorCode::EntryTooLarge,
                    &rec.name,
                    "entry exceeds its size budget",
                ));
            }
            expanded = expanded
                .checked_add(u64::from(rec.usize_))
                .filter(|total| *total <= MAX_EXPANDED_BYTES)
                .ok_or_else(|| {
                    err(
                        ArchiveErrorCode::ExpandedTooLarge,
                        &rec.name,
                        "declared expanded bytes exceed the 2 GiB budget",
                    )
                })?;
        }
        entries.push(InspectedEntry {
            path: text,
            kind: if rec.is_dir {
                EntryKind::Directory
            } else {
                EntryKind::File
            },
            method,
            compressed_size: u64::from(rec.csize),
            uncompressed_size: u64::from(rec.usize_),
            crc32: rec.crc,
            local_header_offset: u64::from(rec.lho),
            data_offset: 0,
        });
    }
    // A file may not be the ancestor of another record.
    for entry in &entries {
        for (i, b) in entry.path.bytes().enumerate() {
            if b == b'/' && files.contains(&entry.path[..i]) {
                return Err(err(
                    ArchiveErrorCode::PrefixCollision,
                    entry.path.as_bytes(),
                    "a file is also used as a directory",
                ));
            }
        }
    }
    match manifests {
        1 => {}
        0 => {
            let mut roots = entries
                .iter()
                .filter_map(|e| e.path.split('/').next())
                .collect::<BTreeSet<_>>();
            let only = roots.pop_first();
            let enclosed = roots.is_empty()
                && only.is_some_and(|root| files.contains(&format!("{root}/{MANIFEST_PATH}")));
            return Err(if enclosed {
                archive_err(
                    ArchiveErrorCode::EnclosingFolder,
                    "the manifest sits inside an enclosing folder",
                )
            } else {
                archive_err(ArchiveErrorCode::MissingManifest, "no root manifest.json")
            });
        }
        _ => {
            return Err(archive_err(
                ArchiveErrorCode::MultipleManifests,
                "more than one root manifest.json",
            ));
        }
    }

    // Local headers must agree with the central directory.
    for (rec, entry) in records.iter().zip(entries.iter_mut()) {
        let lho = u64::from(rec.lho);
        let name_end = lho
            .checked_add(LOCAL_LEN)
            .and_then(|v| v.checked_add(rec.name.len() as u64))
            .filter(|v| *v <= cd_offset)
            .ok_or_else(|| {
                err(
                    ArchiveErrorCode::OverlappingRecords,
                    &rec.name,
                    "local header lies outside the record area",
                )
            })?;
        let local = read_at(reader, lho, LOCAL_LEN as usize + rec.name.len())?;
        let mismatch = |what: &str| err(ArchiveErrorCode::HeaderMismatch, &rec.name, what);
        if le32(&local, 0) != SIG_LOCAL {
            return Err(mismatch("local header signature"));
        }
        if le16(&local, 6) != rec.flags {
            return Err(mismatch("flags differ between local and central headers"));
        }
        if le16(&local, 8) != rec.method {
            return Err(mismatch("method differs between local and central headers"));
        }
        if le32(&local, 14) != rec.crc
            || le32(&local, 18) != rec.csize
            || le32(&local, 22) != rec.usize_
        {
            return Err(mismatch(
                "crc or sizes differ between local and central headers",
            ));
        }
        if usize::from(le16(&local, 26)) != rec.name.len()
            || local[LOCAL_LEN as usize..] != rec.name[..]
        {
            return Err(mismatch(
                "filename differs between local and central headers",
            ));
        }
        let elen = usize::from(le16(&local, 28));
        if elen > MAX_EXTRA_BYTES {
            return Err(err(
                ArchiveErrorCode::AmbiguousExtraField,
                &rec.name,
                "local extra field exceeds its budget",
            ));
        }
        let extra = read_at(reader, name_end, elen)?;
        check_extra(&extra, &rec.name)?;
        let data_offset = name_end + elen as u64;
        data_offset
            .checked_add(u64::from(rec.csize))
            .filter(|v| *v <= cd_offset)
            .ok_or_else(|| {
                err(
                    ArchiveErrorCode::OverlappingRecords,
                    &rec.name,
                    "entry data runs into the central directory",
                )
            })?;
        entry.data_offset = data_offset;
        entry.local_header_offset = lho;
    }

    // Records must tile [0, cd_offset) exactly: no overlaps, gaps or slack.
    let mut order: Vec<&InspectedEntry> = entries.iter().collect();
    order.sort_by_key(|e| e.local_header_offset);
    let mut cursor = 0u64;
    for entry in order {
        if entry.local_header_offset < cursor {
            return Err(err(
                ArchiveErrorCode::OverlappingRecords,
                entry.path.as_bytes(),
                "record overlaps an earlier record",
            ));
        }
        if entry.local_header_offset > cursor {
            return Err(err(
                ArchiveErrorCode::MalformedStructure,
                entry.path.as_bytes(),
                "unaccounted bytes before record",
            ));
        }
        cursor = entry
            .data_offset
            .checked_add(entry.compressed_size)
            .ok_or_else(|| {
                err(
                    ArchiveErrorCode::OverlappingRecords,
                    entry.path.as_bytes(),
                    "offset overflow",
                )
            })?;
    }
    if cursor != cd_offset {
        return Err(archive_err(
            ArchiveErrorCode::MalformedStructure,
            "unaccounted bytes before the central directory",
        ));
    }

    // Cheap nested-archive/executable sniff of stored data (no decoding).
    for entry in &entries {
        if entry.kind == EntryKind::File
            && entry.method == CompressionMethod::Store
            && entry.path != MANIFEST_PATH
            && entry.compressed_size > 0
        {
            let take = entry.compressed_size.min(8) as usize;
            let head = read_at(reader, entry.data_offset, take)?;
            if let Some(code) = magic_is_archive_or_executable(&head) {
                return Err(err(
                    code,
                    entry.path.as_bytes(),
                    "content is a nested archive or executable",
                ));
            }
        }
    }

    Ok(ArchivePlan {
        archive_len: len,
        entries,
        declared_expanded_bytes: expanded,
    })
}
