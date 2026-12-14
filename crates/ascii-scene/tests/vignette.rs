use ascii_scene::{
    MAX_VIGNETTE_DIMENSION, VIGNETTE_DESCRIPTOR, VIGNETTE_PRESETS, VignetteConfig, apply_vignette,
    apply_vignette_in_place,
};

fn fixture(width: u32, height: u32) -> Vec<u8> {
    let mut data = Vec::new();
    for index in 0..u64::from(width) * u64::from(height) {
        let i = u8::try_from(index % 251).unwrap();
        data.extend_from_slice(&[255 - i, 200, i, if index % 5 == 0 { 128 } else { 255 }]);
    }
    data
}

fn white(width: u32, height: u32) -> Vec<u8> {
    vec![255; usize::try_from(width * height * 4).unwrap()]
}

fn cfg(strength: f64) -> VignetteConfig {
    VignetteConfig::parse(strength).unwrap()
}

fn fnv(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[test]
fn zero_strength_is_identity_and_default() {
    assert_eq!(VignetteConfig::default(), cfg(0.0));
    for (w, h) in [(4, 4), (240, 68), (1, 1), (7, 300)] {
        let input = fixture(w, h);
        let config = cfg(0.0);
        assert!(config.is_identity());
        assert_eq!(apply_vignette(&input, w, h, config).unwrap(), input);
        assert_eq!(config.resource_bytes(u64::from(w * h)), 0);
        let mut copy = input.clone();
        apply_vignette_in_place(&mut copy, w, h, config).unwrap();
        assert_eq!(copy, input);
    }
}

#[test]
fn full_strength_is_finite_clamped_and_alpha_preserving() {
    for (w, h) in [(240, 68), (68, 240), (4, 4)] {
        let input = fixture(w, h);
        let out = apply_vignette(&input, w, h, cfg(1.0)).unwrap();
        assert_eq!(out.len(), input.len());
        for (src, dst) in input.chunks(4).zip(out.chunks(4)) {
            assert_eq!(src[3], dst[3], "alpha preserved");
            assert!(dst[..3].iter().zip(&src[..3]).all(|(d, s)| d <= s));
        }
    }
}

#[test]
fn falloff_is_symmetric_on_wide_and_tall_targets() {
    for (w, h) in [(240, 68), (68, 240), (5, 9)] {
        let out = apply_vignette(&white(w, h), w, h, cfg(1.0)).unwrap();
        let px = |x: u32, y: u32| out[usize::try_from((y * w + x) * 4).unwrap()];
        for y in 0..h {
            for x in 0..w {
                assert_eq!(px(x, y), px(w - 1 - x, y), "horizontal mirror {w}x{h}");
                assert_eq!(px(x, y), px(x, h - 1 - y), "vertical mirror {w}x{h}");
            }
        }
        // Center is untouched, corners are darkest.
        assert_eq!(px(w / 2, h / 2), 255);
        assert!(px(0, 0) < 64);
        assert!(px(0, 0) <= px(w / 2, 0) || w < 8);
    }
}

#[test]
fn gentle_preset_is_subtle_and_off_is_identity() {
    let off = VignetteConfig::from_preset("off").unwrap();
    assert!(off.is_identity());
    let gentle = VignetteConfig::from_preset("gentle").unwrap();
    let out = apply_vignette(&white(240, 68), 240, 68, gentle).unwrap();
    // 0.15 strength: corner darkening is at most ~15%.
    assert!(out[0] >= 255 - 40 && out[0] < 255);
    assert!(VignetteConfig::from_preset("nope").is_none());
    for preset in VIGNETTE_PRESETS {
        assert!(!preset.tooltip.is_empty());
        assert!(VignetteConfig::from_preset(preset.id).is_some());
    }
}

#[test]
fn invalid_configs_and_rasters_are_rejected_before_allocation() {
    for strength in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.001, 1.001] {
        assert!(VignetteConfig::parse(strength).is_err());
    }
    let config = cfg(0.5);
    assert!(apply_vignette(&[], 0, 4, config).is_err());
    assert!(apply_vignette(&[], 4, 0, config).is_err());
    assert!(apply_vignette(&[0; 12], 4, 4, config).is_err(), "short");
    assert!(apply_vignette(&[0; 68], 4, 4, config).is_err(), "long");
    // Extreme aspect ratio / area is rejected without touching the (tiny) buffer.
    assert!(apply_vignette(&[0; 4], MAX_VIGNETTE_DIMENSION + 1, 1, config).is_err());
    assert!(apply_vignette(&[0; 4], u32::MAX, u32::MAX, config).is_err());
    assert!(apply_vignette(&[0; 4], 16_384, 16_384, config).is_err());
    // Even identity validates shape.
    assert!(apply_vignette(&[0; 4], 0, 0, cfg(0.0)).is_err());
}

#[test]
fn extreme_aspect_never_divides_by_zero() {
    for (w, h) in [(1, 1), (1, 4096), (4096, 1), (2, 1)] {
        let out = apply_vignette(&white(w, h), w, h, cfg(1.0)).unwrap();
        assert_eq!(out.len(), usize::try_from(w * h * 4).unwrap());
    }
}

#[test]
fn deterministic_for_600_steps_with_pinned_hashes() {
    let descriptor = VIGNETTE_DESCRIPTOR;
    assert!(!descriptor.allocates_history && !descriptor.allocates_offscreen_target);
    let mut hashes = Vec::new();
    for (w, h) in [(4, 4), (240, 68)] {
        let input = fixture(w, h);
        for strength in [0.0, 0.15, 1.0] {
            let config = cfg(strength);
            let first = apply_vignette(&input, w, h, config).unwrap();
            for _ in 0..600 {
                assert_eq!(apply_vignette(&input, w, h, config).unwrap(), first);
            }
            hashes.push(fnv(&first));
        }
    }
    assert_eq!(hashes, EXPECTED);
}

const EXPECTED: [u64; 6] = [
    9_827_134_005_224_440_733,
    8_745_438_875_079_289_957,
    1_351_702_572_684_449_709,
    3_715_773_988_188_164_557,
    9_818_366_605_504_089_716,
    3_635_116_401_621_544_878,
];
