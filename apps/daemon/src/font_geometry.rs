//! Default glyph geometry shared by the `asciiwall` image host and `asciiwall-desktop`.
//!
//! The raster size, cell height, and baseline are fixed defaults. The cell width is derived from
//! the caller's font (`grid.cell-aspect = 0` uses the actual font advance), so real monospace
//! fonts, whose advance at 16 px is usually 8.8 to 9.6 px, pass the single-cell advance check
//! instead of failing against a hard-coded 8 px cell.

use ascii_convert::{GlyphConfig, GlyphRepertoire, measure_cell_width};
use ascii_core::{Budget, CancellationToken, Error};

/// Default atlas raster size in pixels (`font.pixel-size`).
pub const DEFAULT_RASTER_SIZE: f32 = 16.0;
/// Default cell height in pixels.
pub const DEFAULT_CELL_HEIGHT: u32 = 16;
/// Default baseline from the top of the cell in pixels.
pub const DEFAULT_BASELINE: u32 = 13;
/// Upper bound for a derived cell width, used to charge memory before the font is measured.
/// Two em widths comfortably exceed any single-cell monospace advance.
#[allow(dead_code)]
pub const MAX_DERIVED_CELL_WIDTH: u32 = 32;

/// Builds the default glyph configuration with a cell width measured from `font_bytes`.
pub fn default_glyph_config(
    font_bytes: &[u8],
    repertoire: &GlyphRepertoire,
    budget: &Budget,
    cancellation: &CancellationToken,
) -> Result<GlyphConfig, Error> {
    let cell_width = measure_cell_width(
        font_bytes,
        repertoire,
        DEFAULT_RASTER_SIZE,
        budget,
        cancellation,
    )?;
    GlyphConfig::new(
        DEFAULT_RASTER_SIZE,
        cell_width,
        DEFAULT_CELL_HEIGHT,
        DEFAULT_BASELINE,
    )
}

/// The default cell rasterized for a display scale (`100` = 96 DPI), so a high-DPI monitor
/// samples a sharp atlas (MON-004). Height and baseline scale with the raster; the width is
/// measured from the font at the scaled raster size.
#[allow(dead_code)]
pub fn scaled_glyph_config(
    font_bytes: &[u8],
    repertoire: &GlyphRepertoire,
    scale_percent: u16,
    budget: &Budget,
    cancellation: &CancellationToken,
) -> Result<GlyphConfig, Error> {
    let scale = f32::from(scale_percent.clamp(100, 300)) / 100.0;
    let raster = DEFAULT_RASTER_SIZE * scale;
    let cell_width = measure_cell_width(font_bytes, repertoire, raster, budget, cancellation)?;
    let scaled = |value: u32| (value as f32 * scale).round() as u32;
    GlyphConfig::new(
        raster,
        cell_width,
        scaled(DEFAULT_CELL_HEIGHT),
        scaled(DEFAULT_BASELINE),
    )
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_BASELINE, DEFAULT_CELL_HEIGHT, DEFAULT_RASTER_SIZE, default_glyph_config};
    use ascii_convert::{GlyphConfig, GlyphRepertoire, build_glyph_table};
    use ascii_core::{Budget, CancellationToken, Error, GlyphFailureReason};

    #[allow(dead_code)]
    mod font_fixture {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/ascii-convert/tests/support/synthetic_font.rs"
        ));
    }

    // The repertoires used by the `asciiwall` image host and `asciiwall-desktop`.
    const HOST_REPERTOIRES: [&str; 2] = [" .:-=+*#%@", " .+*"];

    fn budget() -> Budget {
        Budget::new(512 * 1024, 32 * 1024 * 1024, 1_000_000_000)
    }

    fn fixed_config(cell_width: u32) -> GlyphConfig {
        GlyphConfig::new(
            DEFAULT_RASTER_SIZE,
            cell_width,
            DEFAULT_CELL_HEIGHT,
            DEFAULT_BASELINE,
        )
        .unwrap()
    }

    #[test]
    fn default_pair_passes_single_cell_check_for_wide_monospace_advance() {
        // The fixture advance is 600/1000 em, i.e. 9.6 px at 16 px: a real monospace width.
        let font = font_fixture::synthetic_font(false);
        let repertoire = GlyphRepertoire::new(" AB").unwrap();
        let token = CancellationToken::new();
        let config = default_glyph_config(&font, &repertoire, &budget(), &token).unwrap();

        assert_eq!(config.cell_width(), 10);
        assert_eq!(config.cell_height(), DEFAULT_CELL_HEIGHT);
        assert_eq!(config.baseline(), DEFAULT_BASELINE);
        let table = build_glyph_table(&font, &repertoire, &config, &budget(), &token).unwrap();
        assert_eq!(table.cell_width(), 10);

        // The derived width is the narrowest passing one, and the old 8 px default still fails:
        // the FNT-002 check itself is unchanged.
        for narrower in [8, 9] {
            assert!(matches!(
                build_glyph_table(
                    &font,
                    &repertoire,
                    &fixed_config(narrower),
                    &budget(),
                    &token
                ),
                Err(Error::Glyph {
                    reason: GlyphFailureReason::MultiCellMetrics,
                    ..
                })
            ));
        }
    }

    #[test]
    fn default_pair_passes_single_cell_check_for_system_monospace_font() {
        let windows = std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into());
        let path = std::path::Path::new(&windows)
            .join("Fonts")
            .join("consola.ttf");
        let Ok(font) = std::fs::read(&path) else {
            eprintln!("skipping: {} is unavailable", path.display());
            return;
        };
        let token = CancellationToken::new();
        for characters in HOST_REPERTOIRES {
            let repertoire = GlyphRepertoire::new(characters).unwrap();
            let config = default_glyph_config(&font, &repertoire, &budget(), &token).unwrap();
            build_glyph_table(&font, &repertoire, &config, &budget(), &token)
                .expect("derived default geometry passes the single-cell check");
            assert!(matches!(
                build_glyph_table(&font, &repertoire, &fixed_config(8), &budget(), &token),
                Err(Error::Glyph {
                    reason: GlyphFailureReason::MultiCellMetrics,
                    ..
                })
            ));
        }
    }
}
