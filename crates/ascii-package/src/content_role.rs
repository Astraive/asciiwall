//! Content-role evidence gate for activation-ready manifests (PKG-002).
//!
//! `validate_manifest` is metadata-only: it proves declared sizes and digests, not
//! what the bytes are. A manifest becomes [`ActivationReadyManifest`] only after a
//! caller supplies [`RoleEvidence`] for every inventoried asset and each asset's
//! observed content kind agrees with its declared media type and with every role the
//! manifest gives it (source, scene media, preview, fallback, font, license).
//!
//! This module never decodes anything. [`sniff_content`] inspects at most sixteen
//! leading bytes for container magic as a cheap floor; production callers record the
//! result of their restricted decoders with [`RoleEvidence::record_kind`]. Messages
//! never contain asset paths or file names, so they are safe to show unescaped.

use std::collections::BTreeMap;

use crate::{Error, ErrorKind, Manifest, Scene, SceneNode, Source, ValidatedManifest};

/// The kind of content actually observed for an asset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentKind {
    Png,
    Jpeg,
    WebM,
    Ttf,
    AsciiClip,
    /// Text that parses as a JSON document (starts with `{` or `[`).
    Json,
    /// Printable UTF-8 text with no NUL or disallowed control characters.
    Text,
    /// A zip, 7z, rar, gzip, bzip2, xz or zstd container.
    Archive,
    /// A PE, ELF, Mach-O, shebang script or WebAssembly module.
    Executable,
    Unknown,
}

/// Classifies the first bytes of an asset. Only the first 16 bytes are inspected for
/// magic; text classification inspects `head` (callers should pass at most a few KiB).
#[must_use]
pub fn sniff_content(head: &[u8]) -> ContentKind {
    let starts = |magic: &[u8]| head.starts_with(magic);
    if starts(b"MZ")
        || starts(b"\x7FELF")
        || starts(&[0xCF, 0xFA, 0xED, 0xFE])
        || starts(&[0xCA, 0xFE, 0xBA, 0xBE])
        || starts(b"#!")
        || starts(b"\0asm")
    {
        return ContentKind::Executable;
    }
    if starts(b"PK\x03\x04")
        || starts(b"PK\x05\x06")
        || starts(b"7z\xBC\xAF\x27\x1C")
        || starts(b"Rar!\x1A\x07")
        || starts(&[0x1F, 0x8B])
        || starts(b"BZh")
        || starts(&[0xFD, b'7', b'z', b'X', b'Z', 0x00])
        || starts(&[0x28, 0xB5, 0x2F, 0xFD])
    {
        return ContentKind::Archive;
    }
    if starts(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return ContentKind::Png;
    }
    if starts(&[0xFF, 0xD8, 0xFF]) {
        return ContentKind::Jpeg;
    }
    if starts(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return ContentKind::WebM;
    }
    if starts(&[0x00, 0x01, 0x00, 0x00]) || starts(b"true") {
        return ContentKind::Ttf;
    }
    if starts(b"ASCIICL1") {
        return ContentKind::AsciiClip;
    }
    match std::str::from_utf8(head) {
        Ok(text)
            if !text.is_empty()
                && text
                    .chars()
                    .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t')) =>
        {
            if matches!(text.trim_start().as_bytes().first(), Some(b'{' | b'[')) {
                ContentKind::Json
            } else {
                ContentKind::Text
            }
        }
        // A UTF-8 sequence cut by the head boundary is still text up to the cut.
        Err(error)
            if error.error_len().is_none()
                && error.valid_up_to() > 0
                && std::str::from_utf8(&head[..error.valid_up_to()]).is_ok_and(|text| {
                    text.chars()
                        .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
                }) =>
        {
            sniff_content(&head[..error.valid_up_to()])
        }
        _ => ContentKind::Unknown,
    }
}

impl ContentKind {
    fn matches_media_type(self, media_type: &str) -> bool {
        match media_type {
            "image/png" => self == Self::Png,
            "image/jpeg" => self == Self::Jpeg,
            "video/webm" => self == Self::WebM,
            "font/ttf" => self == Self::Ttf,
            "application/vnd.asciiwall.ascii-clip" => self == Self::AsciiClip,
            "application/json" => self == Self::Json,
            "text/plain" => matches!(self, Self::Text | Self::Json),
            _ => false,
        }
    }

    const fn is_static_raster(self) -> bool {
        matches!(self, Self::Png | Self::Jpeg)
    }
}

/// Observed content kinds keyed by package path, supplied by restricted validators.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RoleEvidence {
    kinds: BTreeMap<String, ContentKind>,
}

impl RoleEvidence {
    /// Records a kind established by a restricted decoder or validator.
    pub fn record_kind(&mut self, path: impl Into<String>, kind: ContentKind) {
        self.kinds.insert(path.into(), kind);
    }

    /// Records the magic-number sniff of an asset's leading bytes.
    pub fn record_sniffed(&mut self, path: impl Into<String>, head: &[u8]) {
        self.record_kind(path, sniff_content(head));
    }

    #[must_use]
    pub fn get(&self, path: &str) -> Option<ContentKind> {
        self.kinds.get(path).copied()
    }
}

/// A manifest whose assets all have observed content agreeing with their declared
/// types and roles. This is the only type that is eligible to install.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivationReadyManifest {
    validated: ValidatedManifest,
}

impl ActivationReadyManifest {
    #[must_use]
    pub fn manifest(&self) -> &Manifest {
        &self.validated.manifest
    }

    #[must_use]
    pub fn into_validated(self) -> ValidatedManifest {
        self.validated
    }
}

fn error(location: String, message: &'static str) -> Error {
    Error {
        kind: ErrorKind::Semantic,
        location,
        message: message.into(),
    }
}

/// Requires verified content evidence for every asset and role.
///
/// `scene` must be supplied when `source.kind` is `scene` so that image/video media
/// nodes can be role-checked as well.
pub fn verify_content_roles(
    validated: ValidatedManifest,
    scene: Option<&Scene>,
    evidence: &RoleEvidence,
) -> Result<ActivationReadyManifest, Error> {
    let manifest = &validated.manifest;
    for (index, asset) in manifest.assets.iter().enumerate() {
        let location = format!("$.assets[{index}]");
        let Some(kind) = evidence.get(&asset.path) else {
            return Err(error(location, "content role evidence is required"));
        };
        match kind {
            ContentKind::Executable => {
                return Err(error(location, "asset content is executable"));
            }
            ContentKind::Archive => {
                return Err(error(location, "asset content is a nested archive"));
            }
            _ => {}
        }
        if !kind.matches_media_type(&asset.media_type) {
            return Err(error(
                location,
                "asset content does not match its declared media type",
            ));
        }
    }

    let require = |path: &str, location: &str, allowed: fn(ContentKind) -> bool, why| {
        let kind = evidence
            .get(path)
            .ok_or_else(|| error(location.to_owned(), "content role evidence is required"))?;
        if allowed(kind) {
            Ok(())
        } else {
            Err(error(location.to_owned(), why))
        }
    };

    let (source_path, source_allowed, source_why): (&str, fn(ContentKind) -> bool, &'static str) =
        match &manifest.source {
            Source::Scene { path } => (
                path,
                |k| k == ContentKind::Json,
                "scene source must be a JSON scene document",
            ),
            Source::Image { path } => (
                path,
                ContentKind::is_static_raster,
                "image source must be a decoded raster image",
            ),
            Source::Video { path } | Source::RenderedVideo { path } => (
                path,
                |k| k == ContentKind::WebM,
                "video source must be WebM video",
            ),
            Source::AsciiClip { path } => (
                path,
                |k| k == ContentKind::AsciiClip,
                "ascii-clip source must be a character stream",
            ),
        };
    require(source_path, "$.source.path", source_allowed, source_why)?;

    if let Some(preview) = &manifest.preview {
        require(
            &preview.path,
            "$.preview.path",
            ContentKind::is_static_raster,
            "preview must be a static raster image",
        )?;
    }
    if let Some(fallback) = &manifest.fallback {
        require(
            &fallback.path,
            "$.fallback.path",
            ContentKind::is_static_raster,
            "fallback must be a static raster image",
        )?;
    }
    if let Some(font) = &manifest.font {
        require(
            &font.path,
            "$.font.path",
            |k| k == ContentKind::Ttf,
            "font must be a TrueType font",
        )?;
    }
    for (index, path) in manifest.license_files.iter().enumerate() {
        require(
            path,
            &format!("$.license_files[{index}]"),
            |k| matches!(k, ContentKind::Text | ContentKind::Json),
            "license file must be plain text",
        )?;
    }
    if let Some(scene) = scene {
        for (index, node) in scene.nodes.iter().enumerate() {
            let (path, allowed, why): (&str, fn(ContentKind) -> bool, &'static str) = match node {
                SceneNode::ImageSource { params, .. } => (
                    params.path.as_str(),
                    ContentKind::is_static_raster,
                    "scene image source must be a raster image",
                ),
                SceneNode::VideoSource { params, .. } => (
                    params.path.as_str(),
                    |k| k == ContentKind::WebM,
                    "scene video source must be WebM video",
                ),
                _ => continue,
            };
            require(path, &format!("$.nodes[{index}].params.path"), allowed, why)?;
        }
    }
    Ok(ActivationReadyManifest { validated })
}
