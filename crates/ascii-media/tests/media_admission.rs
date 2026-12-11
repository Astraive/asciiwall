use std::io::Cursor;

use ascii_core::{Budget, BudgetKind, CancellationToken, Error};
use ascii_media::{DecodeLimits, DecodeResources, decode_animation, decode_image};
use image::ImageEncoder;

const MUTATIONS_PER_FIXTURE: usize = 12;

#[derive(Clone, Copy)]
enum FixtureKind {
    Png,
    Jpeg,
    Apng,
    Gif,
}

fn limits(resources: DecodeResources) -> DecodeLimits {
    DecodeLimits::new(
        Budget::new(1 << 20, 1 << 20, 1 << 20),
        resources,
        8,
        8,
        1 << 20,
        1 << 20,
    )
}

fn png() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes)
        .write_image(&[10, 20, 30], 1, 1, image::ColorType::Rgb8.into())
        .unwrap();
    bytes
}

fn jpeg() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 100)
        .encode(&[255, 0, 0, 0, 255, 0], 2, 1, image::ColorType::Rgb8.into())
        .unwrap();
    bytes
}

fn apng() -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_animated(1, 0).unwrap();
        encoder.validate_sequence(true);
        let mut writer = encoder.write_header().unwrap();
        writer.set_frame_delay(1, 10).unwrap();
        writer.set_dispose_op(png::DisposeOp::None).unwrap();
        writer.set_blend_op(png::BlendOp::Source).unwrap();
        writer.write_image_data(&[10, 20, 30, 255]).unwrap();
        writer.finish().unwrap();
    }
    bytes
}

fn gif() -> Vec<u8> {
    let palette = [0, 0, 0, 255, 0, 0];
    let mut bytes = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut bytes, 1, 1, &palette).unwrap();
        let frame = gif::Frame::from_indexed_pixels(1, 1, vec![1], None);
        encoder.write_frame(&frame).unwrap();
    }
    bytes
}

fn decode(kind: FixtureKind, bytes: &[u8], limits: &DecodeLimits) -> Result<(), Error> {
    let token = CancellationToken::new();
    match kind {
        FixtureKind::Png | FixtureKind::Jpeg => {
            decode_image(&mut Cursor::new(bytes), limits, &token).map(drop)
        }
        FixtureKind::Apng | FixtureKind::Gif => {
            decode_animation(&mut Cursor::new(bytes), limits, &token).map(drop)
        }
    }
}

fn next(seed: &mut u32) -> u32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    *seed
}

fn mutation_fuzz(kind: FixtureKind, valid: &[u8], initial_seed: u32) {
    const SEEDS: [u32; 4] = [0x1357_9bdf, 0x2468_ace1, 0xdead_beef, 0x5eed_cafe];
    assert!(!valid.is_empty());
    let resources = DecodeResources::new(1, 1 << 20);
    let decode_limits = limits(resources.clone());
    let baseline = (resources.cpu_bytes_in_use(), resources.active_decodes());

    assert!(decode(kind, valid, &decode_limits).is_ok());
    let mut bad_header = valid.to_vec();
    bad_header[0] ^= 1;
    assert!(matches!(
        decode(kind, &bad_header, &decode_limits),
        Err(Error::Unsupported(
            ascii_core::UnsupportedReason::UnsupportedFormat
        ))
    ));
    assert_eq!(
        (resources.cpu_bytes_in_use(), resources.active_decodes()),
        baseline,
        "known-invalid header retained admission resources"
    );
    assert!(decode(kind, valid, &decode_limits).is_ok());
    assert_eq!(
        (resources.cpu_bytes_in_use(), resources.active_decodes()),
        baseline,
        "valid recovery after known-invalid header retained resources"
    );

    for iteration in 1..MUTATIONS_PER_FIXTURE {
        let mut seed = initial_seed ^ SEEDS[iteration % SEEDS.len()];
        let mut mutated = valid.to_vec();
        let offset = if iteration == 1 {
            mutated.len() - 1
        } else {
            (next(&mut seed) as usize) % mutated.len()
        };
        let bit = 1_u8 << (next(&mut seed) % 8);
        mutated[offset] ^= bit;

        let result = decode(kind, &mutated, &decode_limits);
        match result {
            Ok(()) => {}
            Err(Error::Malformed(_) | Error::Unsupported(_) | Error::BudgetExceeded(_)) => {}
            Err(other) => panic!("mutation returned unexpected error: {other:?}"),
        }
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            baseline,
            "mutation iteration {iteration} retained admission resources"
        );

        assert!(decode(kind, valid, &decode_limits).is_ok());
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            baseline,
            "valid recovery iteration {iteration} retained resources"
        );
    }
}

#[test]
fn bounded_seeded_mutations_reclaim_admission_and_recover() {
    mutation_fuzz(FixtureKind::Png, &png(), 0x0040_0001);
    mutation_fuzz(FixtureKind::Jpeg, &jpeg(), 0x0040_0002);
    mutation_fuzz(FixtureKind::Gif, &gif(), 0x0040_0003);
    mutation_fuzz(FixtureKind::Apng, &apng(), 0x0040_0004);
}

#[test]
fn encoded_input_budget_failure_reclaims_admission_and_recovers() {
    let valid = png();
    let resources = DecodeResources::new(1, 1 << 20);
    let constrained_limits = DecodeLimits::new(
        Budget::new(1 << 20, 0, 1 << 20),
        resources.clone(),
        8,
        8,
        1 << 20,
        1 << 20,
    );
    let baseline = (resources.cpu_bytes_in_use(), resources.active_decodes());
    assert!(matches!(
        decode_image(
            &mut Cursor::new(&valid),
            &constrained_limits,
            &CancellationToken::new()
        ),
        Err(Error::BudgetExceeded(BudgetKind::RasterBytes))
    ));
    assert_eq!(
        (resources.cpu_bytes_in_use(), resources.active_decodes()),
        baseline
    );
    assert!(decode(FixtureKind::Png, &valid, &limits(resources.clone())).is_ok());
    assert_eq!(
        (resources.cpu_bytes_in_use(), resources.active_decodes()),
        baseline
    );
}
