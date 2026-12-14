//! Property-style viewport generation for responsive scene tests (MON-004).
//!
//! A small deterministic LCG generates physical outputs from 640x480 to 7680x4320 with aspects
//! from 9:21 to 32:9, DPI scales from 100% to 300% and font cells from 6x16 to 12x16 logical
//! pixels. Each output gets the grid a host would build: cells sized by font x DPI, enlarged
//! uniformly (never anisotropically) until the grid fits the requested cell and axis caps.

#![allow(dead_code)]

#[path = "../../../ascii-render/examples/support/cell_font.rs"]
mod cell_font;

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{Budget, CancellationToken};
use ascii_scene::{SceneDimensions, SceneViewport};

/// A glyph table with a 19-step density ramp, fine enough to see small coverage changes.
pub fn fine_table() -> GlyphTable {
    build_glyph_table(
        &cell_font::cell_font_v2(),
        &GlyphRepertoire::new(cell_font::CELL_FONT_V2_CHARACTERS).unwrap(),
        &GlyphConfig::new(13.0, 8, 16, 12).unwrap(),
        &Budget::new(16 << 20, 16 << 20, 16 << 20),
        &CancellationToken::new(),
    )
    .unwrap()
}

/// One generated physical output and the grid a host lays over it.
#[derive(Clone, Copy, Debug)]
pub struct GeneratedViewport {
    pub width: u32,
    pub height: u32,
    pub scale_percent: u16,
    pub columns: u32,
    pub rows: u32,
}

impl GeneratedViewport {
    pub fn viewport(self) -> SceneViewport {
        SceneViewport::new(self.width, self.height)
            .unwrap()
            .with_scale_percent(self.scale_percent)
            .unwrap()
    }

    /// The host grid over this output.
    pub fn dimensions(self) -> SceneDimensions {
        self.grid(self.columns, self.rows)
    }

    /// Any other grid stretched uniformly over the same output.
    pub fn grid(self, columns: u32, rows: u32) -> SceneDimensions {
        SceneDimensions::new(columns, rows)
            .unwrap()
            .with_viewport(self.viewport())
            .unwrap()
    }

    pub fn cell_px(self) -> (f64, f64) {
        (
            f64::from(self.width) / f64::from(self.columns),
            f64::from(self.height) / f64::from(self.rows),
        )
    }

    pub fn vmin(self) -> f64 {
        f64::from(self.width.min(self.height))
    }
}

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1_u64 << 53) as f64
    }

    fn range(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.next()
    }
}

/// `count` viewports whose grids hold at most `max_cells` cells and `max_axis` per axis.
pub fn generated(count: usize, seed: u64, max_cells: u32, max_axis: u32) -> Vec<GeneratedViewport> {
    let mut random = Lcg(seed ^ 0x9e37_79b9_7f4a_7c15);
    let mut out = Vec::with_capacity(count);
    // Fixed anchors first: the screens users actually report.
    let anchors = [
        (1920, 1080, 100),
        (1080, 1920, 150),
        (3440, 1440, 100),
        (3840, 2160, 150),
        (1366, 768, 125),
        (7680, 4320, 300),
        (640, 1493, 100),
        (7680, 2160, 200),
    ];
    let mut index = 0;
    while out.len() < count {
        let (width, height, scale) = if index < anchors.len() {
            anchors[index]
        } else {
            let width = random.range(640.0, 7680.0).round() as u32;
            let height = random.range(480.0, 4320.0).round() as u32;
            let aspect = f64::from(width) / f64::from(height);
            if !(9.0 / 21.0..=32.0 / 9.0).contains(&aspect) {
                index += 1;
                continue;
            }
            (width, height, random.range(100.0, 300.0).round() as u16)
        };
        index += 1;
        let font_width = 6.0 + 6.0 * random.next();
        let dpi = f64::from(scale) / 100.0;
        let (mut cell_w, mut cell_h) = (font_width * dpi, 16.0 * dpi);
        let (columns, rows) = loop {
            let columns = ((f64::from(width) / cell_w).round() as u32).max(1);
            let rows = ((f64::from(height) / cell_h).round() as u32).max(1);
            if columns * rows <= max_cells && columns <= max_axis && rows <= max_axis {
                break (columns, rows);
            }
            cell_w *= 1.05;
            cell_h *= 1.05;
        };
        out.push(GeneratedViewport {
            width,
            height,
            scale_percent: scale,
            columns,
            rows,
        });
    }
    out
}
