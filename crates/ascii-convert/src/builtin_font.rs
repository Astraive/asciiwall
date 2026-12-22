//! `builtin-mono`: the engine's own monospace face, compiled into the binary as bitmap data.
//!
//! The face is an original 5x7 design (with two descender rows) authored for AsciiWall and
//! released under the repository's MIT licence. It contains no third-party font data, so it can
//! be embedded in every export and redistributed inside packages without a font notice. It
//! covers printable ASCII (U+0020 through U+007E).
//!
//! Glyphs are drawn in a 7x10 design cell (one blank column either side, one blank row above
//! the 7-row cap height and two descender rows below the baseline) and mapped onto the
//! requested cell with exact integer area coverage. No floating-point arithmetic, platform font
//! service or font parser is involved, so the same repertoire and geometry give byte-identical
//! masks and the same table fingerprint on every host.

extern crate alloc;

use alloc::vec::Vec;

use ascii_core::{
    Budget, BudgetKind, CancellationToken, Error, GlyphFailureReason, MalformedReason,
};
use sha2::{Digest, Sha256};

use crate::font::{GlyphConfig, GlyphRepertoire, GlyphTable};

/// Stable face identifier, the same name settings and packages use for the built-in face.
pub const BUILTIN_MONO_FACE: &str = "builtin-mono";

/// Version of the bitmap design and its rasterization rule. Any change to a glyph or to the
/// coverage mapping must bump it, so table fingerprints never alias across designs.
pub const BUILTIN_MONO_DESIGN_VERSION: u32 = 1;

/// SPDX licence of the built-in face: it is part of this repository's source.
pub const BUILTIN_MONO_LICENSE: &str = "MIT";

const DESIGN_WIDTH: u32 = 7;
const DESIGN_HEIGHT: u32 = 10;
const GLYPH_COLUMNS: usize = 5;
const GLYPH_ROWS: usize = 9;
/// Design pixel offset of the 5x9 glyph box inside the 7x10 design cell.
const GLYPH_LEFT: u32 = 1;
const GLYPH_TOP: u32 = 1;
const RENDERING_MODE: &[u8] = b"builtin-mono-area-coverage-v1";
/// Largest cell edge accepted for the built-in face; bounds per-glyph integer work.
const MAX_CELL_EDGE: u32 = 1024;

/// Printable ASCII, rows top to bottom: 7 cap-height rows then 2 descender rows, `#` = ink.
/// Glyphs written with seven rows have empty descenders.
const DESIGN: [(char, &str); 95] = [
    (' ', "..... ..... ..... ..... ..... ..... ....."),
    ('!', "..#.. ..#.. ..#.. ..#.. ..#.. ..... ..#.."),
    ('"', ".#.#. .#.#. ..... ..... ..... ..... ....."),
    ('#', ".#.#. .#.#. ##### .#.#. ##### .#.#. .#.#."),
    ('$', "..#.. .#### #.#.. .###. ..#.# ####. ..#.."),
    ('%', "##... ##..# ...#. ..#.. .#... #..## ...##"),
    ('&', ".##.. #..#. #.#.. .#... #.#.# #..#. .##.#"),
    ('\'', "..#.. ..#.. ..... ..... ..... ..... ....."),
    ('(', "...#. ..#.. .#... .#... .#... ..#.. ...#."),
    (')', ".#... ..#.. ...#. ...#. ...#. ..#.. .#..."),
    ('*', "..... ..#.. #.#.# .###. #.#.# ..#.. ....."),
    ('+', "..... ..#.. ..#.. ##### ..#.. ..#.. ....."),
    (',', "..... ..... ..... ..... ..... .##.. .##.. ..#.. .#..."),
    ('-', "..... ..... ..... ##### ..... ..... ....."),
    ('.', "..... ..... ..... ..... ..... .##.. .##.."),
    ('/', "....# ....# ...#. ..#.. .#... #.... #...."),
    ('0', ".###. #...# #..## #.#.# ##..# #...# .###."),
    ('1', "..#.. .##.. ..#.. ..#.. ..#.. ..#.. .###."),
    ('2', ".###. #...# ....# ...#. ..#.. .#... #####"),
    ('3', "##### ...#. ..#.. ...#. ....# #...# .###."),
    ('4', "...#. ..##. .#.#. #..#. ##### ...#. ...#."),
    ('5', "##### #.... ####. ....# ....# #...# .###."),
    ('6', "..##. .#... #.... ####. #...# #...# .###."),
    ('7', "##### ....# ...#. ..#.. .#... .#... .#..."),
    ('8', ".###. #...# #...# .###. #...# #...# .###."),
    ('9', ".###. #...# #...# .#### ....# ...#. .##.."),
    (':', "..... .##.. .##.. ..... .##.. .##.. ....."),
    (';', "..... .##.. .##.. ..... .##.. .##.. ..#.. .#... ....."),
    ('<', "...#. ..#.. .#... #.... .#... ..#.. ...#."),
    ('=', "..... ..... ##### ..... ##### ..... ....."),
    ('>', ".#... ..#.. ...#. ....# ...#. ..#.. .#..."),
    ('?', ".###. #...# ....# ...#. ..#.. ..... ..#.."),
    ('@', ".###. #...# #.### #.#.# #.### #.... .####"),
    ('A', ".###. #...# #...# ##### #...# #...# #...#"),
    ('B', "####. #...# #...# ####. #...# #...# ####."),
    ('C', ".###. #...# #.... #.... #.... #...# .###."),
    ('D', "###.. #..#. #...# #...# #...# #..#. ###.."),
    ('E', "##### #.... #.... ####. #.... #.... #####"),
    ('F', "##### #.... #.... ####. #.... #.... #...."),
    ('G', ".###. #...# #.... #.### #...# #...# .####"),
    ('H', "#...# #...# #...# ##### #...# #...# #...#"),
    ('I', ".###. ..#.. ..#.. ..#.. ..#.. ..#.. .###."),
    ('J', "..### ...#. ...#. ...#. ...#. #..#. .##.."),
    ('K', "#...# #..#. #.#.. ##... #.#.. #..#. #...#"),
    ('L', "#.... #.... #.... #.... #.... #.... #####"),
    ('M', "#...# ##.## #.#.# #.#.# #...# #...# #...#"),
    ('N', "#...# #...# ##..# #.#.# #..## #...# #...#"),
    ('O', ".###. #...# #...# #...# #...# #...# .###."),
    ('P', "####. #...# #...# ####. #.... #.... #...."),
    ('Q', ".###. #...# #...# #...# #.#.# #..#. .##.#"),
    ('R', "####. #...# #...# ####. #.#.. #..#. #...#"),
    ('S', ".#### #.... #.... .###. ....# ....# ####."),
    ('T', "##### ..#.. ..#.. ..#.. ..#.. ..#.. ..#.."),
    ('U', "#...# #...# #...# #...# #...# #...# .###."),
    ('V', "#...# #...# #...# #...# #...# .#.#. ..#.."),
    ('W', "#...# #...# #...# #.#.# #.#.# #.#.# .#.#."),
    ('X', "#...# #...# .#.#. ..#.. .#.#. #...# #...#"),
    ('Y', "#...# #...# .#.#. ..#.. ..#.. ..#.. ..#.."),
    ('Z', "##### ....# ...#. ..#.. .#... #.... #####"),
    ('[', ".###. .#... .#... .#... .#... .#... .###."),
    ('\\', "#.... #.... .#... ..#.. ...#. ....# ....#"),
    (']', ".###. ...#. ...#. ...#. ...#. ...#. .###."),
    ('^', "..#.. .#.#. #...# ..... ..... ..... ....."),
    ('_', "..... ..... ..... ..... ..... ..... ..... ##### ....."),
    ('`', ".#... ..#.. ..... ..... ..... ..... ....."),
    ('a', "..... ..... .###. ....# .#### #...# .####"),
    ('b', "#.... #.... #.##. ##..# #...# #...# ####."),
    ('c', "..... ..... .###. #.... #.... #...# .###."),
    ('d', "....# ....# .##.# #..## #...# #...# .####"),
    ('e', "..... ..... .###. #...# ##### #.... .###."),
    ('f', "..##. .#..# .#... ###.. .#... .#... .#..."),
    ('g', "..... ..... .#### #...# #...# #...# .#### ....# .###."),
    ('h', "#.... #.... #.##. ##..# #...# #...# #...#"),
    ('i', "..#.. ..... .##.. ..#.. ..#.. ..#.. .###."),
    ('j', "...#. ..... ..##. ...#. ...#. ...#. ...#. #..#. .##.."),
    ('k', "#.... #.... #..#. #.#.. ##... #.#.. #..#."),
    ('l', ".##.. ..#.. ..#.. ..#.. ..#.. ..#.. .###."),
    ('m', "..... ..... ##.#. #.#.# #.#.# #.#.# #.#.#"),
    ('n', "..... ..... #.##. ##..# #...# #...# #...#"),
    ('o', "..... ..... .###. #...# #...# #...# .###."),
    ('p', "..... ..... ####. #...# #...# #...# ####. #.... #...."),
    ('q', "..... ..... .#### #...# #...# #...# .#### ....# ....#"),
    ('r', "..... ..... #.##. ##..# #.... #.... #...."),
    ('s', "..... ..... .#### #.... .###. ....# ####."),
    ('t', ".#... .#... ###.. .#... .#... .#..# ..##."),
    ('u', "..... ..... #...# #...# #...# #..## .##.#"),
    ('v', "..... ..... #...# #...# #...# .#.#. ..#.."),
    ('w', "..... ..... #...# #...# #.#.# #.#.# .#.#."),
    ('x', "..... ..... #...# .#.#. ..#.. .#.#. #...#"),
    ('y', "..... ..... #...# #...# #...# #...# .#### ....# .###."),
    ('z', "..... ..... ##### ...#. ..#.. .#... #####"),
    ('{', "...## ..#.. ..#.. ##... ..#.. ..#.. ...##"),
    ('|', "..#.. ..#.. ..#.. ..#.. ..#.. ..#.. ..#.."),
    ('}', "##... ..#.. ..#.. ...## ..#.. ..#.. ##..."),
    ('~', "..... ..... .#... #.#.# ...#. ..... ....."),
];

/// Whether the built-in face has a glyph for `character`.
#[must_use]
pub const fn builtin_mono_covers(character: char) -> bool {
    matches!(character, ' '..='~')
}

/// One glyph's ink as 9 rows of 5 bits (bit 4 = leftmost column).
fn design_rows(character: char) -> Result<[u8; GLYPH_ROWS], Error> {
    let index = usize::try_from(u32::from(character).wrapping_sub(0x20))
        .map_err(|_| Error::SizeOverflow)?;
    let (design_character, art) = DESIGN.get(index).copied().ok_or(Error::Glyph {
        character,
        reason: GlyphFailureReason::GlyphUnavailable,
    })?;
    let malformed = || Error::Malformed(MalformedReason::InvalidConfiguration);
    if design_character != character {
        return Err(malformed());
    }
    let mut rows = [0u8; GLYPH_ROWS];
    let mut count = 0;
    for row in art.split(' ') {
        let slot = rows.get_mut(count).ok_or_else(malformed)?;
        if row.len() != GLYPH_COLUMNS {
            return Err(malformed());
        }
        for byte in row.bytes() {
            *slot = (*slot << 1)
                | match byte {
                    b'#' => 1,
                    b'.' => 0,
                    _ => return Err(malformed()),
                };
        }
        count += 1;
    }
    if count != 7 && count != GLYPH_ROWS {
        return Err(malformed());
    }
    Ok(rows)
}

/// Whether design pixel `(x, y)` of the 7x10 design cell is ink.
fn design_ink(rows: &[u8; GLYPH_ROWS], x: u32, y: u32) -> bool {
    if x < GLYPH_LEFT || y < GLYPH_TOP {
        return false;
    }
    let (column, row) = (x - GLYPH_LEFT, y - GLYPH_TOP);
    if column >= GLYPH_COLUMNS as u32 || row >= GLYPH_ROWS as u32 {
        return false;
    }
    rows[row as usize] >> (GLYPH_COLUMNS as u32 - 1 - column) & 1 == 1
}

/// Overlap length of target span `[t*d, (t+1)*d)` with design span `[s*c, (s+1)*c)`, both in
/// units of 1/(c*d) of the cell edge, where `c` is the target cell edge and `d` the design edge.
fn overlap(target: u32, design_edge: u32, source: u32, cell_edge: u32) -> u32 {
    let start = (target * design_edge).max(source * cell_edge);
    let end = ((target + 1) * design_edge).min((source + 1) * cell_edge);
    end.saturating_sub(start)
}

/// Exact area coverage (0..=255) of one target cell pixel, rounded half up.
fn coverage(rows: &[u8; GLYPH_ROWS], tx: u32, ty: u32, width: u32, height: u32) -> u8 {
    let first_x = tx * DESIGN_WIDTH / width;
    let last_x = (((tx + 1) * DESIGN_WIDTH).div_ceil(width)).min(DESIGN_WIDTH);
    let first_y = ty * DESIGN_HEIGHT / height;
    let last_y = (((ty + 1) * DESIGN_HEIGHT).div_ceil(height)).min(DESIGN_HEIGHT);
    let mut ink = 0u64;
    for y in first_y..last_y {
        let oy = overlap(ty, DESIGN_HEIGHT, y, height);
        if oy == 0 {
            continue;
        }
        for x in first_x..last_x {
            if design_ink(rows, x, y) {
                ink += u64::from(overlap(tx, DESIGN_WIDTH, x, width)) * u64::from(oy);
            }
        }
    }
    let area = u64::from(DESIGN_WIDTH * DESIGN_HEIGHT);
    u8::try_from((ink * 255 + area / 2) / area).unwrap_or(u8::MAX)
}

/// Digest of the complete design table, so any edit to the bitmaps changes every fingerprint.
fn design_digest() -> [u8; 32] {
    let mut digest = Sha256::new();
    for (character, art) in DESIGN {
        digest.update(u32::from(character).to_le_bytes());
        digest.update(art.as_bytes());
        digest.update([0]);
    }
    digest.finalize().into()
}

/// Builds a glyph table for `repertoire` from the built-in face at the configured cell size.
///
/// Every scalar must be printable ASCII; anything else is `GlyphUnavailable` for that scalar,
/// exactly as a font without the glyph would report it. `raster_size` does not affect the
/// bitmap face. The result, including its fingerprint, depends only on the design version, the
/// repertoire and the cell geometry. Mask and record memory are charged against `budget`.
pub fn build_builtin_glyph_table(
    repertoire: &GlyphRepertoire,
    config: &GlyphConfig,
    budget: &Budget,
    cancellation: &CancellationToken,
) -> Result<GlyphTable, Error> {
    if cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let (width, height) = (config.cell_width(), config.cell_height());
    if width > MAX_CELL_EDGE || height > MAX_CELL_EDGE {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    let characters = repertoire.characters();
    if let Some(&character) = characters.iter().find(|&&c| !builtin_mono_covers(c)) {
        return Err(Error::Glyph {
            character,
            reason: GlyphFailureReason::GlyphUnavailable,
        });
    }
    let glyph_count = u64::try_from(characters.len()).map_err(|_| Error::SizeOverflow)?;
    let mask_len = u64::from(width) * u64::from(height);
    let record_bytes = u64::try_from(core::mem::size_of::<crate::font::GlyphRecord>())
        .map_err(|_| Error::SizeOverflow)?;
    let bytes = mask_len
        .checked_add(record_bytes)
        .and_then(|per_glyph| per_glyph.checked_mul(glyph_count))
        .ok_or(Error::SizeOverflow)?;
    if bytes > budget.max_raster_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    // Each target pixel visits at most a few design pixels; describe() walks each mask again.
    let work = mask_len
        .checked_mul(8)
        .and_then(|per_glyph| per_glyph.checked_mul(glyph_count))
        .ok_or(Error::SizeOverflow)?;
    if work > budget.max_work_units() {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }

    let mut fingerprint = Sha256::new();
    fingerprint.update(b"asciiwall-builtin-glyph-table\0");
    fingerprint.update(BUILTIN_MONO_FACE.as_bytes());
    fingerprint.update([0]);
    fingerprint.update(BUILTIN_MONO_DESIGN_VERSION.to_le_bytes());
    fingerprint.update(design_digest());
    fingerprint.update(RENDERING_MODE);
    fingerprint.update(width.to_le_bytes());
    fingerprint.update(height.to_le_bytes());
    fingerprint.update(config.baseline().to_le_bytes());
    fingerprint.update(
        u32::try_from(characters.len())
            .map_err(|_| Error::SizeOverflow)?
            .to_le_bytes(),
    );
    for &character in characters {
        fingerprint.update(u32::from(character).to_le_bytes());
    }

    let mask_len = usize::try_from(mask_len).map_err(|_| Error::SizeOverflow)?;
    let mut masks = Vec::new();
    masks
        .try_reserve_exact(characters.len())
        .map_err(|_| Error::AllocationFailed)?;
    for &character in characters {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let rows = design_rows(character)?;
        let mut mask = Vec::new();
        mask.try_reserve_exact(mask_len)
            .map_err(|_| Error::AllocationFailed)?;
        for ty in 0..height {
            for tx in 0..width {
                mask.push(coverage(&rows, tx, ty, width, height));
            }
        }
        // Glyph indices follow the design order and start at 1, leaving 0 for "no glyph".
        let glyph_index =
            u16::try_from(u32::from(character) - 0x1f).map_err(|_| Error::SizeOverflow)?;
        masks.push((character, glyph_index, mask));
    }
    GlyphTable::from_cell_masks(fingerprint.finalize().into(), config, masks, cancellation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn design_covers_printable_ascii_in_order_with_valid_rows() {
        for (index, (character, _)) in DESIGN.iter().enumerate() {
            assert_eq!(u32::from(*character), 0x20 + index as u32);
            design_rows(*character).unwrap();
        }
        assert!(design_rows(' ').unwrap().iter().all(|row| *row == 0));
        assert!(
            DESIGN
                .iter()
                .skip(1)
                .all(|(character, _)| design_rows(*character).unwrap().iter().any(|r| *r != 0)),
            "every visible glyph has ink"
        );
    }

    #[test]
    fn native_design_cell_maps_ink_to_full_coverage() {
        let rows = design_rows('#').unwrap();
        // At the 7x10 design size every pixel is exactly ink or paper.
        for y in 0..DESIGN_HEIGHT {
            for x in 0..DESIGN_WIDTH {
                let expected = if design_ink(&rows, x, y) { 255 } else { 0 };
                assert_eq!(coverage(&rows, x, y, DESIGN_WIDTH, DESIGN_HEIGHT), expected);
            }
        }
    }

    #[test]
    fn total_ink_is_preserved_by_area_mapping() {
        for (width, height) in [(8u32, 12u32), (14, 20), (5, 7), (16, 33)] {
            for (character, _) in DESIGN {
                let rows = design_rows(character).unwrap();
                let design_ink_pixels: u64 = (0..DESIGN_HEIGHT)
                    .flat_map(|y| (0..DESIGN_WIDTH).map(move |x| (x, y)))
                    .filter(|&(x, y)| design_ink(&rows, x, y))
                    .count() as u64;
                let mapped: u64 = (0..height)
                    .flat_map(|y| (0..width).map(move |x| (x, y)))
                    .map(|(x, y)| u64::from(coverage(&rows, x, y, width, height)))
                    .sum();
                let expected = design_ink_pixels * 255 * u64::from(width * height)
                    / u64::from(DESIGN_WIDTH * DESIGN_HEIGHT);
                // Rounding is at most half a level per target pixel.
                assert!(
                    mapped.abs_diff(expected) <= u64::from(width * height) / 2 + 1,
                    "{character:?} at {width}x{height}: {mapped} vs {expected}"
                );
            }
        }
    }
}
