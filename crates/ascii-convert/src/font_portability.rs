//! Portable font provenance, redistribution checks, and conversion-equivalence planning.
//!
//! Everything here is declarative data: no font bytes are bundled and no filesystem is read.

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

use crate::font::{GlyphConfig, GlyphRepertoire};

/// Where a font dependency resolves from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FontSource {
    /// A font shipped with the engine, addressed only by its stable ID.
    Bundled { engine_font_id: String },
    /// A licensed font asset carried inside the package, addressed by its package asset ID.
    PackageAsset { asset_id: String },
    /// A creator-local system font. Never portable.
    SystemPath { path: String },
    /// A reference whose asset could not be found.
    Missing { reference: String },
}

/// Font redistribution permission, independent of the artwork's own license.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RedistributionPermission {
    Permitted,
    Restricted,
    Unknown,
}

/// License facts retained for a font.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FontLicense {
    pub identifier: String,
    pub text: String,
    pub reserved_names: Vec<String>,
    /// Whether the font bytes may be redistributed in a public package.
    pub font_redistribution: RedistributionPermission,
    /// License of the artwork produced with the font. This never grants font redistribution.
    pub artwork_license: Option<String>,
}

/// One font a recipe depends on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FontDependency {
    pub id: String,
    pub source: FontSource,
    pub digest: Option<[u8; 32]>,
    pub provenance: String,
    pub license: Option<FontLicense>,
}

/// Explicit user choices offered when a dependency cannot be exported portably.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExportAlternative {
    /// Replace with a bundled engine font or approved licensed package asset.
    ReplaceFont,
    /// Relink the reference to an available licensed asset.
    RelinkAsset,
    /// Export baked raster output instead of a font-dependent recipe.
    BakedRaster,
}

/// Why a dependency blocks portable export.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExportIssueKind {
    SystemPath,
    MissingAsset,
    MissingDigest,
    MissingLicense,
    NonRedistributable,
    UnknownRedistribution,
    MissingProvenance,
}

/// A blocked dependency with actionable alternatives.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportIssue {
    pub font_id: String,
    pub kind: ExportIssueKind,
    pub alternatives: Vec<ExportAlternative>,
}

/// A resolved entry of the font dependency receipt. It never carries a filesystem path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReceiptEntry {
    pub font_id: String,
    /// `bundled:<id>` or `package-asset:<id>`.
    pub reference: String,
    pub digest: [u8; 32],
    pub provenance: String,
    pub license_identifier: String,
    pub license_text: String,
    pub reserved_names: Vec<String>,
    pub artwork_license: Option<String>,
}

/// Complete, portable font dependency receipt handed to the package exporter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PortableFontReceipt {
    entries: Vec<ReceiptEntry>,
}

impl PortableFontReceipt {
    #[must_use]
    pub fn entries(&self) -> &[ReceiptEntry] {
        &self.entries
    }

    /// Stable, line-oriented rendering of the receipt for embedding in a manifest.
    #[must_use]
    pub fn to_manifest_text(&self) -> String {
        let mut out = String::new();
        for entry in &self.entries {
            out.push_str("font ");
            out.push_str(&entry.font_id);
            out.push_str(" ref=");
            out.push_str(&entry.reference);
            out.push_str(" sha256=");
            for byte in entry.digest {
                out.push_str(&alloc::format!("{byte:02x}"));
            }
            out.push_str(" license=");
            out.push_str(&entry.license_identifier);
            out.push_str(" provenance=");
            out.push_str(&entry.provenance);
            for name in &entry.reserved_names {
                out.push_str(" reserved=");
                out.push_str(name);
            }
            if let Some(artwork) = &entry.artwork_license {
                out.push_str(" artwork-license=");
                out.push_str(artwork);
            }
            out.push('\n');
        }
        out
    }
}

/// Plans portable export. Returns every blocking issue rather than the first one, and never
/// substitutes or bundles anything silently.
pub fn plan_portable_export(
    dependencies: &[FontDependency],
) -> Result<PortableFontReceipt, Vec<ExportIssue>> {
    let mut entries = Vec::new();
    let mut issues = Vec::new();

    for dependency in dependencies {
        let reference = match &dependency.source {
            FontSource::Bundled { engine_font_id } => {
                alloc::format!("bundled:{engine_font_id}")
            }
            FontSource::PackageAsset { asset_id } => {
                alloc::format!("package-asset:{asset_id}")
            }
            FontSource::SystemPath { .. } => {
                issues.push(issue(dependency, ExportIssueKind::SystemPath, true));
                continue;
            }
            FontSource::Missing { .. } => {
                issues.push(issue(dependency, ExportIssueKind::MissingAsset, true));
                continue;
            }
        };
        let Some(digest) = dependency.digest else {
            issues.push(issue(dependency, ExportIssueKind::MissingDigest, false));
            continue;
        };
        if dependency.provenance.trim().is_empty() {
            issues.push(issue(dependency, ExportIssueKind::MissingProvenance, false));
            continue;
        }
        let Some(license) = &dependency.license else {
            issues.push(issue(dependency, ExportIssueKind::MissingLicense, false));
            continue;
        };
        match license.font_redistribution {
            RedistributionPermission::Permitted => {}
            RedistributionPermission::Restricted => {
                issues.push(issue(dependency, ExportIssueKind::NonRedistributable, true));
                continue;
            }
            RedistributionPermission::Unknown => {
                issues.push(issue(
                    dependency,
                    ExportIssueKind::UnknownRedistribution,
                    true,
                ));
                continue;
            }
        }
        if license.identifier.trim().is_empty() || license.text.trim().is_empty() {
            issues.push(issue(dependency, ExportIssueKind::MissingLicense, false));
            continue;
        }
        entries.push(ReceiptEntry {
            font_id: dependency.id.clone(),
            reference,
            digest,
            provenance: dependency.provenance.clone(),
            license_identifier: license.identifier.clone(),
            license_text: license.text.clone(),
            reserved_names: license.reserved_names.clone(),
            artwork_license: license.artwork_license.clone(),
        });
    }

    if issues.is_empty() {
        Ok(PortableFontReceipt { entries })
    } else {
        Err(issues)
    }
}

fn issue(dependency: &FontDependency, kind: ExportIssueKind, replaceable: bool) -> ExportIssue {
    let alternatives = if replaceable {
        alloc::vec![
            ExportAlternative::ReplaceFont,
            ExportAlternative::RelinkAsset,
            ExportAlternative::BakedRaster,
        ]
    } else {
        alloc::vec![
            ExportAlternative::RelinkAsset,
            ExportAlternative::BakedRaster
        ]
    };
    ExportIssue {
        font_id: dependency.id.clone(),
        kind,
        alternatives,
    }
}

/// Repertoire and cell metrics a font provides for a recipe.
#[derive(Clone, Debug)]
pub struct FontProfile {
    /// Characters the font can render for this recipe.
    pub covered: GlyphRepertoire,
    pub config: GlyphConfig,
}

/// Why a replacement font cannot stand in for the original.
#[derive(Clone, Debug, PartialEq)]
pub enum ReplacementRejection {
    MissingGlyphs(Vec<char>),
    CellMetricsDiffer,
}

/// Validates a replacement against the glyph repertoire the recipe needs and its cell metrics.
pub fn validate_replacement(
    required: &GlyphRepertoire,
    original: &GlyphConfig,
    replacement: &FontProfile,
) -> Result<(), ReplacementRejection> {
    let missing: Vec<char> = required
        .characters()
        .iter()
        .copied()
        .filter(|c| !replacement.covered.characters().contains(c))
        .collect();
    if !missing.is_empty() {
        return Err(ReplacementRejection::MissingGlyphs(missing));
    }
    let c = &replacement.config;
    if c.cell_width() != original.cell_width()
        || c.cell_height() != original.cell_height()
        || c.baseline() != original.baseline()
    {
        return Err(ReplacementRejection::CellMetricsDiffer);
    }
    Ok(())
}

/// Requested relationship between the old and the new font output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontChangeMode {
    /// Output must be conversion-equivalent: regenerate everything for the new font.
    Equivalent,
    /// Reuse the existing grid as a stylistic operation; never equivalent.
    StylisticReuse,
}

/// What a font change requires.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FontChangePlan {
    pub invalidate_matching_cache: bool,
    pub invalidate_grid_cache: bool,
    pub recompute_grid: bool,
    /// Required label on the output when the grid was reused.
    pub stylistic_label: Option<&'static str>,
    pub claims_equivalence: bool,
}

/// Label recorded on outputs produced by stylistic grid reuse.
pub const STYLISTIC_REUSE_LABEL: &str = "stylistic-grid-reuse";

/// Plans cache invalidation for a font change from its glyph-table fingerprints.
#[must_use]
pub fn plan_font_change(
    previous: &[u8; 32],
    next: &[u8; 32],
    mode: FontChangeMode,
) -> FontChangePlan {
    if previous == next {
        return FontChangePlan {
            invalidate_matching_cache: false,
            invalidate_grid_cache: false,
            recompute_grid: false,
            stylistic_label: None,
            claims_equivalence: true,
        };
    }
    match mode {
        FontChangeMode::Equivalent => FontChangePlan {
            invalidate_matching_cache: true,
            invalidate_grid_cache: true,
            recompute_grid: true,
            stylistic_label: None,
            claims_equivalence: true,
        },
        FontChangeMode::StylisticReuse => FontChangePlan {
            invalidate_matching_cache: true,
            invalidate_grid_cache: false,
            recompute_grid: false,
            stylistic_label: Some(STYLISTIC_REUSE_LABEL),
            claims_equivalence: false,
        },
    }
}
