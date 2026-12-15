//! Export planning for portable `.asciiwall` packages (PKG-009).
//!
//! This module is a pure, side-effect-free planner: it performs no file or
//! network I/O, so planning can never upload anything. The caller supplies a
//! [`PackageSource`] pool of candidate files and an immutable [`PackOptions`]
//! choice set; the planner derives the exact dependency closure from manifest
//! references only (never from neighbouring files), redacts private settings,
//! and either returns an [`ExportPlan`] with review data or the full list of
//! [`ExportBlock`]s, each carrying a repair action.
use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::archive::validate_portable_path;
use crate::manifest::{Manifest, Source};

/// Rights status of a candidate file; reviewed declarations, not certification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Redistribution {
    Approved,
    NotApproved,
    Unknown,
}

/// What the file is on the creator's machine. Only `available` files can ship.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceFile {
    /// Portable package-relative path the file will have in the archive.
    pub path: String,
    pub media_type: String,
    pub size: u64,
    pub sha256: String,
    pub license: String,
    pub attribution: Option<String>,
    pub redistribution: Redistribution,
    /// False when the creator-side bytes are missing (e.g. external media).
    pub available: bool,
}

/// A permitted baked replacement for an original video/image source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BakedAlternative {
    pub kind: BakedKind,
    pub file: SourceFile,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BakedKind {
    RenderedVideo,
    AsciiClip,
}

/// Everything the packer may look at. `files` may contain arbitrary
/// neighbouring files; only files reachable from references enter the plan.
#[derive(Clone, Debug)]
pub struct PackageSource {
    pub manifest: Manifest,
    pub files: Vec<SourceFile>,
    /// Extra local media paths referenced by the scene graph.
    pub scene_refs: Vec<String>,
    pub baked: Option<BakedAlternative>,
    /// `LicenseRef-*` identifier to the license file path holding its text.
    pub license_texts: BTreeMap<String, String>,
}

impl PackageSource {
    /// The packer input for re-exporting an already validated (installed) manifest.
    ///
    /// Every declared asset is a candidate file and a reference, so the plan's closure is the
    /// installed inventory; redistribution is `Approved` because the caller's rights review
    /// is the attestation. Each `LicenseRef-*` identifier maps to the first listed license
    /// file, which the import validator then checks for the identifier's text.
    pub fn from_installed_manifest(manifest: &Manifest) -> Self {
        let files = manifest
            .assets
            .iter()
            .map(|asset| SourceFile {
                path: asset.path.clone(),
                media_type: asset.media_type.clone(),
                size: asset.size,
                sha256: asset.sha256.clone(),
                license: asset.license.clone(),
                attribution: asset.attribution.clone(),
                redistribution: Redistribution::Approved,
                available: true,
            })
            .collect();
        let mut license_texts = BTreeMap::new();
        if let Some(first) = manifest.license_files.first() {
            let custom = manifest
                .assets
                .iter()
                .map(|asset| &asset.license)
                .chain(std::iter::once(&manifest.license))
                .filter(|license| license.starts_with("LicenseRef-"));
            for license in custom {
                license_texts.insert(license.clone(), first.clone());
            }
        }
        Self {
            manifest: manifest.clone(),
            files,
            scene_refs: manifest.assets.iter().map(|a| a.path.clone()).collect(),
            baked: None,
            license_texts,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExportPurpose {
    Portable,
    /// Local backup: reviewed separately, never a portable publication.
    LocalBackup,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceMode {
    Original,
    Baked,
}

/// Immutable user choices; policy and budgets still constrain the output.
#[derive(Clone, Debug)]
pub struct PackOptions {
    pub purpose: ExportPurpose,
    pub source_mode: SourceMode,
    /// Bundled font is activated only when this is true (package-font).
    pub include_font: bool,
    pub include_preview: bool,
    pub include_fallback: bool,
    /// Size budget for the whole export in bytes.
    pub max_total_bytes: u64,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self {
            purpose: ExportPurpose::Portable,
            source_mode: SourceMode::Original,
            include_font: true,
            include_preview: true,
            include_fallback: true,
            max_total_bytes: crate::archive::MAX_EXPANDED_BYTES,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RepairAction {
    ProvideFile,
    UseBakedAlternative,
    ReselectFont,
    ReselectSource,
    ProvideLicenseText,
    FixPath,
    ReduceSize,
    ChooseLocalBackup,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlockCode {
    MissingFile,
    InvalidPath,
    SourceRedistributionNotApproved,
    FontRedistributionNotApproved,
    AssetRedistributionNotApproved,
    BakedAlternativeMissing,
    LicenseTextMissing,
    OverBudget,
}

/// A reason the export cannot proceed, with the action that would fix it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportBlock {
    pub code: BlockCode,
    pub path: String,
    pub repair: RepairAction,
    pub message: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Source,
    BakedSource,
    SceneMedia,
    License,
    Preview,
    Fallback,
    Font,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedFile {
    pub path: String,
    pub role: Role,
    pub size: u64,
    pub sha256: String,
    pub license: String,
    pub attribution: Option<String>,
}

/// Redacted metadata shown on the review screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MetadataPreview {
    pub id: String,
    pub version: String,
    pub name: String,
    pub summary: String,
    pub author_names: Vec<String>,
    /// Number of author URLs that would be published; the URLs are not echoed.
    pub author_urls_published: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EditabilityLoss {
    None,
    /// Baked pixels; no glyph or scene controls can be reconstructed.
    RenderedVideo,
    /// Glyph grid retained; original detail and semantic controls are lost.
    AsciiClip,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Review {
    pub files: Vec<String>,
    pub estimated_size: u64,
    /// Declared licenses (sorted, deduplicated).
    pub licenses: Vec<String>,
    /// Font path and its declared license, if a font is bundled.
    pub font_ownership: Option<(String, String)>,
    pub source_mode: SourceMode,
    pub optional_fallback: Option<String>,
    pub metadata: MetadataPreview,
    pub editability_loss: EditabilityLoss,
    /// Plain-language rights and size implications of the source choice.
    pub rights_disclosure: String,
    pub warnings: Vec<String>,
}

/// An exact, reviewable export plan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportPlan {
    pub purpose: ExportPurpose,
    /// Resolved portable settings (private keys removed).
    pub settings: BTreeMap<String, Value>,
    /// Keys (never values) dropped as private.
    pub excluded_settings: Vec<String>,
    /// Closure, sorted bytewise by path.
    pub files: Vec<PlannedFile>,
    pub review: Review,
}

impl ExportPlan {
    /// Planning and export never open a network connection or upload.
    pub const fn uploads_automatically(&self) -> bool {
        false
    }

    /// Only a `Portable` plan may be published as `.asciiwall`.
    pub const fn is_portable_publication(&self) -> bool {
        matches!(self.purpose, ExportPurpose::Portable)
    }

    /// Distinct label so a backup can never be mistaken for a portable package.
    pub const fn label(&self) -> &'static str {
        match self.purpose {
            ExportPurpose::Portable => "portable-package",
            ExportPurpose::LocalBackup => "local-backup (not a portable package)",
        }
    }
}

const PRIVATE_PREFIXES: &[&str] = &[
    "permission",
    "output",
    "device",
    "display",
    "monitor",
    "app_rule",
    "app-rule",
    "rules",
    "log",
    "cache",
    "credential",
    "secret",
    "token",
    "machine",
    "path",
    "assignment",
];
const PRIVATE_FRAGMENTS: &[&str] = &[
    "password",
    "secret",
    "token",
    "credential",
    "api_key",
    "device_id",
    "output_id",
    "machine_id",
    "absolute_path",
];

fn is_private_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    let head = lower.split(['.', '/']).next().unwrap_or("");
    PRIVATE_PREFIXES.iter().any(|p| head.starts_with(p))
        || PRIVATE_FRAGMENTS.iter().any(|f| lower.contains(f))
}

fn looks_absolute(value: &Value) -> bool {
    match value {
        Value::String(s) => {
            let b = s.as_bytes();
            s.starts_with('/')
                || s.starts_with('\\')
                || (b.len() > 2 && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        }
        _ => false,
    }
}

struct Planner<'a> {
    source: &'a PackageSource,
    pool: BTreeMap<&'a str, &'a SourceFile>,
    blocks: Vec<ExportBlock>,
    seen: BTreeSet<String>,
    files: Vec<PlannedFile>,
}

impl<'a> Planner<'a> {
    fn block(&mut self, code: BlockCode, path: &str, repair: RepairAction, message: String) {
        self.blocks.push(ExportBlock {
            code,
            path: path.to_owned(),
            repair,
            message,
        });
    }

    /// Resolves one reference to an actual, approved file; blocks otherwise.
    fn include(
        &mut self,
        path: &str,
        role: Role,
        approval: BlockCode,
        file_override: Option<&'a SourceFile>,
    ) {
        if validate_portable_path(path.as_bytes()).is_err() {
            self.block(
                BlockCode::InvalidPath,
                path,
                RepairAction::FixPath,
                "reference is not a safe portable relative path".into(),
            );
            return;
        }
        if self.seen.contains(path) {
            return;
        }
        let Some(file) = file_override.or_else(|| self.pool.get(path).copied()) else {
            self.missing(path, role);
            return;
        };
        if !file.available {
            self.missing(path, role);
            return;
        }
        if file.redistribution != Redistribution::Approved {
            let repair = match role {
                Role::Font => RepairAction::ReselectFont,
                Role::Source if self.source.baked.is_some() => RepairAction::UseBakedAlternative,
                _ => RepairAction::ReselectSource,
            };
            self.block(
                approval,
                path,
                repair,
                "redistribution is not approved for this file".into(),
            );
            return;
        }
        self.seen.insert(path.to_owned());
        self.files.push(PlannedFile {
            path: path.to_owned(),
            role,
            size: file.size,
            sha256: file.sha256.clone(),
            license: file.license.clone(),
            attribution: file.attribution.clone(),
        });
    }

    fn missing(&mut self, path: &str, role: Role) {
        let repair = if role == Role::Source && self.source.baked.is_some() {
            RepairAction::UseBakedAlternative
        } else {
            RepairAction::ProvideFile
        };
        self.block(
            BlockCode::MissingFile,
            path,
            repair,
            "referenced file is missing; portable export never stores a creator-only path".into(),
        );
    }
}

fn source_path(source: &Source) -> &str {
    match source {
        Source::Scene { path }
        | Source::Image { path }
        | Source::Video { path }
        | Source::AsciiClip { path }
        | Source::RenderedVideo { path } => path,
    }
}

fn has_contact(manifest: &Manifest) -> bool {
    manifest
        .authors
        .iter()
        .any(|a| a.url.is_some() || a.name.contains('@'))
}

/// Builds the export plan, or returns every blocking reason with its repair.
pub fn plan_export(
    source: &PackageSource,
    options: &PackOptions,
) -> Result<ExportPlan, Vec<ExportBlock>> {
    let manifest = &source.manifest;
    let mut p = Planner {
        source,
        pool: source.files.iter().map(|f| (f.path.as_str(), f)).collect(),
        blocks: Vec::new(),
        seen: BTreeSet::new(),
        files: Vec::new(),
    };

    // Source: original or permitted baked alternative.
    let original_kind_is_baked = matches!(
        manifest.source,
        Source::AsciiClip { .. } | Source::RenderedVideo { .. } | Source::Scene { .. }
    );
    let mut loss = EditabilityLoss::None;
    match (options.source_mode, &source.baked) {
        (SourceMode::Baked, Some(baked)) if !original_kind_is_baked => {
            p.include(
                &baked.file.path,
                Role::BakedSource,
                BlockCode::SourceRedistributionNotApproved,
                Some(&baked.file),
            );
            loss = match baked.kind {
                BakedKind::RenderedVideo => EditabilityLoss::RenderedVideo,
                BakedKind::AsciiClip => EditabilityLoss::AsciiClip,
            };
        }
        (SourceMode::Baked, None) if !original_kind_is_baked => p.block(
            BlockCode::BakedAlternativeMissing,
            source_path(&manifest.source),
            RepairAction::ReselectSource,
            "baked mode was chosen but no baked alternative was supplied".into(),
        ),
        _ => p.include(
            source_path(&manifest.source),
            Role::Source,
            BlockCode::SourceRedistributionNotApproved,
            None,
        ),
    }
    match manifest.source {
        Source::RenderedVideo { .. } => loss = EditabilityLoss::RenderedVideo,
        Source::AsciiClip { .. } => loss = EditabilityLoss::AsciiClip,
        _ => {}
    }

    for path in &source.scene_refs {
        p.include(
            path,
            Role::SceneMedia,
            BlockCode::AssetRedistributionNotApproved,
            None,
        );
    }
    if options.include_preview
        && let Some(preview) = &manifest.preview
    {
        p.include(
            &preview.path,
            Role::Preview,
            BlockCode::AssetRedistributionNotApproved,
            None,
        );
    }
    if options.include_fallback
        && let Some(fallback) = &manifest.fallback
    {
        p.include(
            &fallback.path,
            Role::Fallback,
            BlockCode::AssetRedistributionNotApproved,
            None,
        );
    }
    let mut font_ownership = None;
    if options.include_font
        && let Some(font) = &manifest.font
    {
        p.include(
            &font.path,
            Role::Font,
            BlockCode::FontRedistributionNotApproved,
            None,
        );
    }
    for path in &manifest.license_files {
        p.include(
            path,
            Role::License,
            BlockCode::AssetRedistributionNotApproved,
            None,
        );
    }

    // LicenseRef identifiers require actual text in an included license file.
    let mut licenses: BTreeSet<String> = BTreeSet::new();
    licenses.insert(manifest.license.clone());
    for f in &p.files {
        licenses.insert(f.license.clone());
    }
    for id in licenses.iter().filter(|l| l.starts_with("LicenseRef-")) {
        let ok = source
            .license_texts
            .get(id)
            .is_some_and(|path| p.seen.contains(path) && manifest.license_files.contains(path));
        if !ok {
            p.block(
                BlockCode::LicenseTextMissing,
                id,
                RepairAction::ProvideLicenseText,
                "custom LicenseRef requires its actual text in a listed license file".into(),
            );
        }
    }

    let total: u64 = p.files.iter().map(|f| f.size).sum();
    if total > options.max_total_bytes {
        p.block(
            BlockCode::OverBudget,
            "",
            RepairAction::ReduceSize,
            format!(
                "export is {total} bytes, over the {} byte budget",
                options.max_total_bytes
            ),
        );
    }
    if !p.blocks.is_empty() {
        return Err(p.blocks);
    }

    // Redact private settings; record keys only.
    let mut settings = BTreeMap::new();
    let mut excluded = Vec::new();
    for (key, value) in &manifest.settings {
        if is_private_key(key) || looks_absolute(value) {
            excluded.push(key.clone());
        } else {
            settings.insert(key.clone(), value.clone());
        }
    }

    let mut files = p.files;
    files.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    if let Some(font) = files.iter().find(|f| f.role == Role::Font) {
        font_ownership = Some((font.path.clone(), font.license.clone()));
    }
    let optional_fallback = files
        .iter()
        .find(|f| f.role == Role::Fallback)
        .map(|f| f.path.clone());

    let mut warnings = Vec::new();
    if has_contact(manifest) {
        warnings.push(
            "author contact details (URL or email) will be published inside the package".into(),
        );
    }
    if options.purpose == ExportPurpose::LocalBackup {
        warnings.push(
            "local backup: not a portable package and not suitable for community sharing".into(),
        );
    }
    let rights_disclosure = match (options.source_mode, loss) {
        (SourceMode::Original, EditabilityLoss::None) => {
            format!(
                "Original source ships ({total} bytes total); you attest you may redistribute it."
            )
        }
        (_, EditabilityLoss::RenderedVideo) => format!(
            "Baked rendered video ships ({total} bytes total); editable glyphs cannot be reconstructed. Conversion does not erase the original artwork's rights."
        ),
        (_, EditabilityLoss::AsciiClip) => format!(
            "ASCII clip ships ({total} bytes total); the glyph grid is kept but original detail and scene controls are lost. Conversion does not erase the original artwork's rights."
        ),
        _ => format!("Source ships ({total} bytes total)."),
    };

    let review = Review {
        files: files.iter().map(|f| f.path.clone()).collect(),
        estimated_size: total,
        licenses: licenses.into_iter().collect(),
        font_ownership,
        source_mode: options.source_mode,
        optional_fallback,
        metadata: MetadataPreview {
            id: manifest.id.clone(),
            version: manifest.version.clone(),
            name: manifest.name.clone(),
            summary: manifest.summary.clone(),
            author_names: manifest.authors.iter().map(|a| a.name.clone()).collect(),
            author_urls_published: manifest.authors.iter().filter(|a| a.url.is_some()).count(),
        },
        editability_loss: loss,
        rights_disclosure,
        warnings,
    };
    Ok(ExportPlan {
        purpose: options.purpose,
        settings,
        excluded_settings: excluded,
        files,
        review,
    })
}
