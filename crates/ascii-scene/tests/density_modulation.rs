use ascii_core::GridSize;
use ascii_scene::{
    CharCell, CharFrame, DENSITY_DEFAULT_RAMP, DENSITY_MODULATION_DESCRIPTOR,
    DENSITY_MODULATION_PRESETS, DensityModulationConfig, DensityTable, apply_density_modulation,
};

fn fixture(columns: u32, rows: u32) -> CharFrame {
    let grid = GridSize::new(columns, rows);
    let ramp: Vec<char> = DENSITY_DEFAULT_RAMP.chars().collect();
    let mut cells = Vec::new();
    for index in 0..grid.cell_count() {
        let i = u8::try_from(index % 251).unwrap();
        cells.push(match index % 13 {
            0 => CharCell::BLANK,
            11 => CharCell {
                ch: 'Z', // not in the table
                fg: [i, 1, 2, 255],
                bg: [9, 9, 9, 255],
            },
            _ => CharCell {
                ch: ramp[index as usize % ramp.len()],
                fg: [i, 255 - i, 40, 255],
                bg: [1, 2, 3, 255],
            },
        });
    }
    CharFrame::try_new(grid, cells).unwrap()
}

fn cfg(gain: f64, bias: f64) -> DensityModulationConfig {
    DensityModulationConfig::parse(gain, bias).unwrap()
}

fn table() -> DensityTable {
    DensityTable::default_ramp()
}

#[test]
fn identity_is_exact_and_allocates_nothing() {
    for (c, r) in [(4, 4), (240, 68)] {
        let input = fixture(c, r);
        let config = cfg(1.0, 0.0);
        assert!(config.is_identity());
        assert_eq!(apply_density_modulation(&input, &table(), config), input);
        assert_eq!(config.resource_bytes(input.grid().cell_count()), 0);
    }
    assert!(
        DensityModulationConfig::from_preset("identity")
            .unwrap()
            .is_identity()
    );
}

#[test]
fn endpoints_and_saturated_settings_stay_in_table() {
    let t = table();
    let ramp = t.glyphs().to_vec();
    let input = fixture(240, 68);
    for (gain, bias) in [(0.0, -1.0), (0.0, 1.0), (2.0, 1.0), (2.0, -1.0), (0.0, 0.0)] {
        let out = apply_density_modulation(&input, &t, cfg(gain, bias));
        assert_eq!(out.grid(), input.grid());
        for (src, dst) in input.cells().iter().zip(out.cells()) {
            assert_eq!((dst.fg, dst.bg), (src.fg, src.bg), "colors preserved");
            if src.ch == 'Z' || *src == CharCell::BLANK {
                assert_eq!(dst, src);
            } else {
                assert!(ramp.contains(&dst.ch));
            }
        }
    }
    // bias +1 pushes every table glyph to the densest; bias -1 / gain 0 to the lightest.
    let one = CharFrame::try_new(
        GridSize::new(1, 1),
        vec![CharCell {
            ch: ':',
            fg: [1, 1, 1, 255],
            bg: [0, 0, 0, 255],
        }],
    )
    .unwrap();
    assert_eq!(
        apply_density_modulation(&one, &t, cfg(1.0, 1.0)).cells()[0].ch,
        '@'
    );
    assert_eq!(
        apply_density_modulation(&one, &t, cfg(0.0, -1.0)).cells()[0].ch,
        ' '
    );
    // gain 2 on '=' (index 4 of 10) -> 8 -> '%'.
    let eq = CharFrame::try_new(
        GridSize::new(1, 1),
        vec![CharCell {
            ch: '=',
            fg: [1, 1, 1, 255],
            bg: [0, 0, 0, 255],
        }],
    )
    .unwrap();
    assert_eq!(
        apply_density_modulation(&eq, &t, cfg(2.0, 0.0)).cells()[0].ch,
        '%'
    );
}

#[test]
fn deterministic_for_600_steps() {
    let input = fixture(240, 68);
    let config = DensityModulationConfig::from_preset("subtle").unwrap();
    let first = apply_density_modulation(&input, &table(), config);
    // Subtle quantizes to the identity on the coarse 10-glyph ramp; it only bites on finer tables.
    assert_eq!(first, input);
    for _ in 0..600 {
        let out = apply_density_modulation(&input, &table(), config);
        assert_eq!(out.content_hash(), first.content_hash());
    }
    assert_eq!(
        config.resource_bytes(240 * 68),
        240 * 68 * DENSITY_MODULATION_DESCRIPTOR.bytes_per_cell
    );
}

#[test]
fn invalid_configs_and_tables_are_rejected() {
    for (g, b) in [
        (f64::NAN, 0.0),
        (1.0, f64::NAN),
        (f64::INFINITY, 0.0),
        (1.0, f64::NEG_INFINITY),
        (-0.01, 0.0),
        (2.01, 0.0),
        (1.0, -1.01),
        (1.0, 1.01),
    ] {
        assert!(DensityModulationConfig::parse(g, b).is_err(), "{g} {b}");
    }
    assert!(DensityModulationConfig::from_preset("nope").is_none());
    for bad in ["", "a", "aab", " .\n#", &"ab".repeat(200)] {
        assert!(DensityTable::new(bad).is_err(), "{bad:?}");
    }
    assert!(DensityTable::new(" .#").is_ok());
}

#[test]
fn custom_table_order_is_respected_and_descriptors_are_consistent() {
    let t = DensityTable::new("ab").unwrap();
    let one = CharFrame::try_new(
        GridSize::new(1, 1),
        vec![CharCell {
            ch: 'a',
            fg: [1, 1, 1, 255],
            bg: [0, 0, 0, 255],
        }],
    )
    .unwrap();
    assert_eq!(
        apply_density_modulation(&one, &t, cfg(1.0, 1.0)).cells()[0].ch,
        'b'
    );
    let d = DENSITY_MODULATION_DESCRIPTOR;
    assert!(!d.is_graph_node && !d.allocates_history && !d.allocates_offscreen_target);
    for p in DENSITY_MODULATION_PRESETS {
        assert!(DensityModulationConfig::from_preset(p.id).is_some());
        assert!(!p.tooltip.is_empty());
    }
}
