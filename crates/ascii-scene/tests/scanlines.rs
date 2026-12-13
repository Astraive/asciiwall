use ascii_scene::{SCANLINES_DESCRIPTOR, SCANLINES_PRESETS, ScanlinesConfig, apply_scanlines};

fn image(width: u32, height: u32) -> Vec<u8> {
    let mut data = Vec::new();
    for i in 0..width * height {
        let v = u8::try_from(i % 251).unwrap();
        data.extend_from_slice(&[v, 255 - v, 200, u8::try_from(i % 256).unwrap()]);
    }
    data
}

fn cfg(enabled: bool, strength: f64) -> ScanlinesConfig {
    ScanlinesConfig::parse(enabled, strength).unwrap()
}

fn hash(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3)
    })
}

#[test]
fn disabled_and_zero_strength_are_identity() {
    for (w, h) in [(4, 4), (240, 68)] {
        let input = image(w, h);
        for config in [cfg(false, 0.5), cfg(true, 0.0), cfg(false, 0.0)] {
            assert!(config.is_identity());
            let mut out = input.clone();
            apply_scanlines(&mut out, w, h, 0, 100, config).unwrap();
            assert_eq!(out, input);
            assert_eq!(config.resource_bytes(u64::from(w * h)), 0);
        }
    }
}

#[test]
fn endpoints_match_reference_luminance_and_keep_alpha() {
    let input = image(4, 4);
    for (strength, keep) in [(0.5, 128_u32), (0.1, 256 - 26)] {
        let mut out = input.clone();
        apply_scanlines(&mut out, 4, 4, 0, 100, cfg(true, strength)).unwrap();
        for (i, (src, dst)) in input.chunks(4).zip(out.chunks(4)).enumerate() {
            let row = i / 4;
            assert_eq!(src[3], dst[3], "alpha preserved");
            for c in 0..3 {
                let expected = if row % 2 == 1 {
                    ((u32::from(src[c]) * keep + 128) >> 8) as u8
                } else {
                    src[c]
                };
                assert_eq!(dst[c], expected);
            }
        }
    }
}

#[test]
fn line_spacing_follows_dpi_and_origin() {
    assert_eq!(ScanlinesConfig::line_pitch(100).unwrap(), 2);
    assert_eq!(ScanlinesConfig::line_pitch(50).unwrap(), 2);
    assert_eq!(ScanlinesConfig::line_pitch(200).unwrap(), 4);
    assert_eq!(ScanlinesConfig::line_pitch(150).unwrap(), 3);
    let flat = vec![200_u8; 4 * 8 * 4];
    let mut a = flat.clone();
    apply_scanlines(&mut a, 4, 8, 0, 200, cfg(true, 0.5)).unwrap();
    let dark: Vec<usize> = (0..8).filter(|r| a[r * 16] != 200).collect();
    assert_eq!(dark, vec![2, 3, 6, 7]);
    // A tile starting at display row 2 keeps the same phase.
    let mut b = vec![200_u8; 4 * 2 * 4];
    apply_scanlines(&mut b, 4, 2, 2, 200, cfg(true, 0.5)).unwrap();
    assert!(b[0] != 200 && b[16] != 200);
    let mut c = vec![200_u8; 4 * 2 * 4];
    apply_scanlines(&mut c, 4, 2, 4, 200, cfg(true, 0.5)).unwrap();
    assert!(c[0] == 200 && c[16] == 200);
}

#[test]
fn deterministic_for_600_steps() {
    let input = image(240, 68);
    let config = ScanlinesConfig::from_preset("subtle").unwrap();
    let mut first = input.clone();
    apply_scanlines(&mut first, 240, 68, 0, 100, config).unwrap();
    assert_ne!(first, input);
    let expected = hash(&first);
    for _ in 0..600 {
        let mut out = input.clone();
        apply_scanlines(&mut out, 240, 68, 0, 100, config).unwrap();
        assert_eq!(hash(&out), expected);
    }
}

#[test]
fn invalid_inputs_are_rejected_before_writes() {
    for strength in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01, 0.51] {
        assert!(ScanlinesConfig::parse(true, strength).is_err());
    }
    assert!(ScanlinesConfig::line_pitch(0).is_err());
    assert!(ScanlinesConfig::line_pitch(801).is_err());
    let input = image(4, 4);
    let mut out = input.clone();
    let config = cfg(true, 0.5);
    assert!(apply_scanlines(&mut out, 4, 4, 0, 100, config).is_ok());
    let mut short = input[..60].to_vec();
    let before = short.clone();
    assert!(apply_scanlines(&mut short, 4, 4, 0, 100, config).is_err());
    assert_eq!(short, before);
    assert!(apply_scanlines(&mut out, 4, 4, 0, 0, config).is_err());
    assert!(apply_scanlines(&mut [], u32::MAX, u32::MAX, 0, 100, config).is_err());
    // Zero-size targets are a successful no-op.
    assert!(apply_scanlines(&mut [], 0, 5, 0, 100, config).is_ok());
    assert!(ScanlinesConfig::from_preset("nope").is_none());
}

#[test]
fn presets_and_descriptor_are_consistent() {
    assert_eq!(
        (
            SCANLINES_DESCRIPTOR.allocates_history,
            SCANLINES_DESCRIPTOR.allocates_offscreen_target
        ),
        (false, false)
    );
    assert_eq!(SCANLINES_DESCRIPTOR.extra_bytes, 0);
    assert!(ScanlinesConfig::from_preset("off").unwrap().is_identity());
    assert!(
        !ScanlinesConfig::from_preset("subtle")
            .unwrap()
            .is_identity()
    );
    for preset in SCANLINES_PRESETS {
        assert!(ScanlinesConfig::from_preset(preset.id).is_some());
        assert!(!preset.tooltip.is_empty());
    }
}
