use ascii_core::GridSize;
use ascii_scene::{
    CharCell, CharFrame, GLYPH_COLOR_DESCRIPTOR, GLYPH_COLOR_PRESETS, GlyphColorConfig,
    apply_glyph_color,
};

fn fixture(columns: u32, rows: u32, opaque: bool) -> CharFrame {
    let grid = GridSize::new(columns, rows);
    let mut cells = Vec::new();
    for index in 0..grid.cell_count() {
        let i = u8::try_from(index % 251).unwrap();
        cells.push(match index % 3 {
            0 => CharCell::BLANK,
            _ => CharCell {
                ch: if index % 2 == 0 { 'A' } else { '#' },
                fg: [i, 255 - i, 40, if opaque { 255 } else { 128 }],
                bg: if opaque { [1, 2, 3, 255] } else { [0, 0, 0, 0] },
            },
        });
    }
    CharFrame::try_new(grid, cells).unwrap()
}

fn cfg(color: &str, strength: f64) -> GlyphColorConfig {
    GlyphColorConfig::parse(color, strength).unwrap()
}

#[test]
fn strength_zero_is_exact_identity_on_both_fixtures() {
    for (c, r) in [(4, 4), (240, 68)] {
        for opaque in [false, true] {
            let input = fixture(c, r, opaque);
            let config = cfg("#66ccffff", 0.0);
            assert!(config.is_identity());
            assert_eq!(apply_glyph_color(&input, config), input);
            assert_eq!(config.resource_bytes(input.grid().cell_count()), 0);
        }
    }
}

#[test]
fn full_and_soft_tint_match_reference_colors() {
    for opaque in [false, true] {
        let input = fixture(4, 4, opaque);
        let full = apply_glyph_color(&input, cfg("#66ccffff", 1.0));
        let soft = apply_glyph_color(&input, cfg("#66ccffff", 0.25));
        for ((src, f), s) in input.cells().iter().zip(full.cells()).zip(soft.cells()) {
            assert_eq!(f.ch, src.ch);
            assert_eq!(s.ch, src.ch);
            assert_eq!((f.bg, s.bg), (src.bg, src.bg), "background preserved");
            if src == &CharCell::BLANK {
                assert_eq!((f, s), (src, src));
                continue;
            }
            assert_eq!(f.fg, [0x66, 0xcc, 0xff, src.fg[3]]);
            for (ch, tint) in [0x66_u32, 0xcc, 0xff].iter().enumerate() {
                let expected = (u32::from(src.fg[ch]) * 192 + tint * 64 + 128) >> 8;
                assert_eq!(u32::from(s.fg[ch]), expected);
            }
            assert_eq!(s.fg[3], src.fg[3], "alpha preserved");
        }
    }
}

#[test]
fn transparent_tint_is_identity() {
    let input = fixture(4, 4, true);
    let config = cfg("#ff000000", 1.0);
    assert!(config.is_identity());
    assert_eq!(apply_glyph_color(&input, config), input);
}

#[test]
fn deterministic_and_grid_preserving_for_600_steps() {
    let input = fixture(240, 68, true);
    let config = GlyphColorConfig::from_preset("soft-tint").unwrap();
    let first = apply_glyph_color(&input, config);
    for _ in 0..600 {
        let out = apply_glyph_color(&input, config);
        assert_eq!(out.content_hash(), first.content_hash());
        assert_eq!(out.grid(), input.grid());
    }
}

#[test]
fn invalid_configurations_are_rejected() {
    for bad in [
        "",
        "ff0000ff",
        "#ff0000",
        "#ff00zzff",
        "#ff0000ffff",
        "#ééééé",
    ] {
        assert!(GlyphColorConfig::parse(bad, 0.5).is_err(), "{bad}");
    }
    for strength in [f64::NAN, f64::INFINITY, -0.01, 1.01] {
        assert!(GlyphColorConfig::parse("#ffffffff", strength).is_err());
    }
    assert!(GlyphColorConfig::from_preset("nope").is_none());
}

#[test]
fn presets_and_descriptor_are_consistent() {
    assert_eq!(GLYPH_COLOR_DESCRIPTOR.input_slots, 1);
    let descriptor = GLYPH_COLOR_DESCRIPTOR;
    assert_eq!(
        (
            descriptor.allocates_history,
            descriptor.allocates_offscreen_target
        ),
        (false, false)
    );
    assert!(
        GlyphColorConfig::from_preset("neutral")
            .unwrap()
            .is_identity()
    );
    for preset in GLYPH_COLOR_PRESETS {
        assert!(GlyphColorConfig::from_preset(preset.id).is_some());
        assert!(!preset.tooltip.is_empty());
    }
    let max = GlyphColorConfig::from_preset("full-tint").unwrap();
    assert_eq!(max.resource_bytes(240 * 68), 240 * 68 * 12);
}
