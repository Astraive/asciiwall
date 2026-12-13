use std::{io::Cursor, time::Duration};

use ascii_core::{Budget, CancellationToken, Error, MalformedReason, UnsupportedReason};
use ascii_media::{AnimationLoops, DecodeLimits, DecodeResources, decode_animation, decode_image};
use sha2::{Digest, Sha256};

const APNG_SETTINGS: &str = "png=0.18.0;canvas=2x1;frames=5;sample=rgba8;frame0=full:[10,20,30,255,0,255,0,255],dispose=none,blend=source,delay=0/100;frame1=rect(1,0,1,1):[255,0,0,128],dispose=previous,blend=over,delay=1/100;frame2=rect(1,0,1,1):[0,255,0,255],dispose=none,blend=source,delay=1/100;frame3=rect(0,0,1,1):[255,255,0,255],dispose=background,blend=source,delay=1/100;frame4=rect(1,0,1,1):[0,0,255,128],dispose=none,blend=over,delay=1/100;plays=2";
const GIF_SETTINGS: &str = "gif=0.14.0;canvas=2x1;frames=4;palette=0:black,1:red,2:green,3:blue;frame0=full:[1,1],keep,delay=0;frame1=rect(1,0,1,1):[2],previous,delay=1;frame2=rect(1,0,1,1):[3],background,delay=2;frame3=rect(0,0,1,1):[0],transparent=0,any,delay=0;repeat=1";
fn assert_sha256(bytes: &[u8], expected: &str) {
    assert_eq!(format!("{:x}", Sha256::digest(bytes)), expected);
}

fn partial_disposal_gif(repeat: Option<gif::Repeat>) -> Vec<u8> {
    let palette = [0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255];
    let mut encoded = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut encoded, 2, 1, &palette).unwrap();
        if let Some(repeat) = repeat {
            encoder.set_repeat(repeat).unwrap();
        }
        let mut frame = gif::Frame::from_indexed_pixels(2, 1, vec![1, 1], None);
        frame.delay = 0;
        encoder.write_frame(&frame).unwrap();

        let mut frame = gif::Frame::from_indexed_pixels(1, 1, vec![2], None);
        frame.left = 1;
        frame.dispose = gif::DisposalMethod::Previous;
        frame.delay = 1;
        encoder.write_frame(&frame).unwrap();

        let mut frame = gif::Frame::from_indexed_pixels(1, 1, vec![3], None);
        frame.left = 1;
        frame.dispose = gif::DisposalMethod::Background;
        frame.delay = 2;
        encoder.write_frame(&frame).unwrap();

        let mut frame = gif::Frame::from_indexed_pixels(1, 1, vec![0], Some(0));
        frame.dispose = gif::DisposalMethod::Any;
        frame.delay = 0;
        encoder.write_frame(&frame).unwrap();
    }
    encoded
}

#[test]
fn gif_without_global_background_uses_transparent_fallback() {
    let mut encoded = Vec::new();
    {
        let palette = vec![0, 0, 0, 255, 0, 0];
        let mut encoder = gif::Encoder::new(&mut encoded, 2, 1, &[]).unwrap();
        let mut first = gif::Frame::from_indexed_pixels(1, 1, vec![1], Some(0));
        first.palette = Some(palette.clone());
        first.left = 1;
        first.dispose = gif::DisposalMethod::Background;
        encoder.write_frame(&first).unwrap();
        let mut second = gif::Frame::from_indexed_pixels(1, 1, vec![0], Some(0));
        second.palette = Some(palette);
        encoder.write_frame(&second).unwrap();
    }
    // gif 0.14 writes a padded global table even when given an empty palette.
    // Remove that table and clear its flag to construct a true local-only GIF.
    assert_ne!(encoded[10] & 0x80, 0);
    let table_len = 3_usize << ((encoded[10] & 7) + 1);
    encoded.drain(13..13 + table_len);
    encoded[10] &= 0x7f;
    let resources = DecodeResources::new(1, 1 << 20);
    let animation = decode_animation(
        &mut Cursor::new(&encoded),
        &limits(resources.clone()),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        animation.frames()[0].image().pixels(),
        &[0, 0, 0, 0, 255, 0, 0, 255]
    );
    assert_eq!(animation.frames()[1].image().pixels(), &[0; 8]);
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn gif_background_policy_handles_distinct_indices_and_local_palettes() {
    let palette = [20, 30, 40, 255, 0, 0, 0, 255, 0, 0, 0, 255];
    for (local_palette, transparent) in [
        (false, Some(0)),
        (false, Some(2)),
        (true, Some(0)),
        (true, Some(2)),
        (false, None),
        (true, None),
    ] {
        let mut encoded = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut encoded, 2, 1, &palette).unwrap();
            let mut first = gif::Frame::from_indexed_pixels(1, 1, vec![1], transparent);
            if local_palette {
                first.palette = Some(vec![99, 88, 77, 0, 0, 255, 255, 255, 0, 0, 255, 0]);
            }
            first.left = 1;
            first.dispose = gif::DisposalMethod::Background;
            encoder.write_frame(&first).unwrap();
            let second = gif::Frame::from_indexed_pixels(1, 1, vec![2], Some(2));
            encoder.write_frame(&second).unwrap();
        }
        let resources = DecodeResources::new(1, 1 << 20);
        let animation = decode_animation(
            &mut Cursor::new(encoded),
            &limits(resources.clone()),
            &CancellationToken::new(),
        )
        .unwrap();
        let background = [20, 30, 40, 255];
        let foreground = if local_palette {
            [0, 0, 255, 255]
        } else {
            [255, 0, 0, 255]
        };
        assert_eq!(&animation.frames()[0].image().pixels()[..4], &background);
        assert_eq!(&animation.frames()[0].image().pixels()[4..], &foreground);
        assert_eq!(&animation.frames()[1].image().pixels()[..4], &background);
        assert_eq!(&animation.frames()[1].image().pixels()[4..], &background);
        drop(animation);
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }
}

#[test]
fn gif_reserved_disposals_are_rejected_before_decoding() {
    let original = partial_disposal_gif(None);
    let controls: Vec<_> = original
        .windows(3)
        .enumerate()
        .filter_map(|(position, bytes)| (bytes == [0x21, 0xf9, 4]).then_some(position))
        .collect();
    assert!(controls.len() >= 2);
    for position in [controls[0], controls[1]] {
        for disposal in 4..=7 {
            let mut encoded = original.clone();
            encoded[position + 3] = (encoded[position + 3] & !0x1c) | (disposal << 2);
            let resources = DecodeResources::new(1, 1 << 20);
            assert!(matches!(
                decode_animation(
                    &mut Cursor::new(encoded),
                    &limits(resources.clone()),
                    &CancellationToken::new(),
                ),
                Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat))
            ));
            assert_eq!(resources.cpu_bytes_in_use(), 0);
            assert_eq!(resources.active_decodes(), 0);
        }
    }
}

#[test]
fn gif_rejects_plain_text_graphics_with_scoped_control() {
    let original = partial_disposal_gif(None);
    let palette_end = 13 + (3_usize << ((original[10] & 7) + 1));
    let second_control = original
        .windows(3)
        .enumerate()
        .filter_map(|(position, bytes)| (bytes == [0x21, 0xf9, 4]).then_some(position))
        .nth(1)
        .unwrap();
    // A GCE with disposal and transparency applies to the following text graphic.
    let graphic = [
        0x21, 0xf9, 4, 0x09, 1, 0, 0, 0, // GCE
        0x21, 0x01, 12, 0, 0, 0, 0, 1, 0, 1, 0, 1, 1, 1, 0, // text grid
        1, b'A', 0, // text sub-block and terminator
    ];
    for position in [palette_end, second_control] {
        let mut encoded = original.clone();
        encoded.splice(position..position, graphic);
        let resources = DecodeResources::new(1, 1 << 20);
        assert!(matches!(
            decode_animation(
                &mut Cursor::new(encoded),
                &limits(resources.clone()),
                &CancellationToken::new(),
            ),
            Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat))
        ));
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }
}

#[test]
fn gif_rejects_icc_extensions_anywhere_and_large_xmp_before_decoder_allocation() {
    let original = partial_disposal_gif(None);
    let palette_end = 13 + (3_usize << ((original[10] & 7) + 1));
    let second_control = original
        .windows(3)
        .enumerate()
        .filter(|(_, bytes)| *bytes == [0x21, 0xf9, 4])
        .nth(1)
        .unwrap()
        .0;
    let icc = b"\x21\xff\x0bICCRGBG1012\x03abc\x00".to_vec();
    let mut xmp = b"\x21\xff\x0bXMP DataXMP".to_vec();
    for _ in 0..512 {
        xmp.push(255);
        xmp.extend_from_slice(&[42; 255]);
    }
    xmp.push(0);
    for (extension, position, expected) in [
        (&icc, palette_end, UnsupportedReason::ColorDescription),
        (&icc, second_control, UnsupportedReason::ColorDescription),
        (
            &icc,
            original.len() - 1,
            UnsupportedReason::ColorDescription,
        ),
        (&xmp, palette_end, UnsupportedReason::UnsupportedFormat),
    ] {
        let mut encoded = original.clone();
        encoded.splice(position..position, extension.iter().copied());
        let resources = DecodeResources::new(1, 1 << 20);
        let result = decode_animation(
            &mut Cursor::new(encoded),
            &limits(resources.clone()),
            &CancellationToken::new(),
        );
        assert!(matches!(result, Err(Error::Unsupported(reason)) if reason == expected));
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }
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

// Original, rights-cleared synthetic PNG chunks generated with Python's zlib level 9.
// Canvas 2x1, network-order 16-bit samples, 1/100 s delays, two plays; no profiles.
// RGBA: full [1234,abcd,0102,ffff;001d,0300,0500,ffff], then
// [ffff,0000,0000,0064] over at x=1/previous, [ffff,ffff,0000,ffff]
// source at x=0/background, [0000,0000,ffff,8000] over at x=1.
const RGBA16_APNG: &str = concat!(
    "89504e470d0a1a0a0000000d4948445200000002000000011006000000a4b2a3c9000000086163544c000000040000000292c307fc",
    "0000001a6663544c0000000000000002000000010000000000000000000100640000bb605053000000194944415478da631032597d9691e9ff7f065966065686ffff012efd05e3dfd3a7a8",
    "0000001a6663544c000000010000000100000001000000010000000000010064020107fab1fa00000012666441540000000278da63f8ff9f010452000f5e0263d5a3b113",
    "0000001a6663544c000000030000000100000001000000000000000000010064010077c8de8600000014666441540000000478da63f80f040c0cffff03001cec05fb95d1a90c",
    "0000001a6663544c0000000500000001000000010000000100000000000100640001359072eb00000013666441540000000678da63600082ffff1b18000802027f32a97dd90000000049454e44ae426082"
);
// Gray: full [1234,12ff] with tRNS=1234, then 1234 over at x=0.
const GRAY16_APNG: &str = concat!(
    "89504e470d0a1a0a0000000d494844520000000200000001100000000081d9fc15000000086163544c00000002000000021d83f25c0000000274524e5312342fd3495e",
    "0000001a6663544c0000000000000002000000010000000000000000000100640000bb6050530000000d4944415478da63103211fa0f00020c0158a4259a84",
    "0000001a6663544c0000000100000001000000010000000000000000000100640001f4420cb80000000f666441540000000278da6310320100005b004783fea11d0000000049454e44ae426082"
);
// Gray-alpha: full [1280,8000;abcd,ffff], then [1111,0000] source at x=1.
const GRAY_ALPHA16_APNG: &str = concat!(
    "89504e470d0a1a0a0000000d49484452000000020000000110040000000ebb6b42000000086163544c00000002000000021d83f25c",
    "0000001a6663544c0000000000000002000000010000000000000000000100640000bb605053000000114944415478da63106a6860587df6ff7f000f290489894e7aac",
    "0000001a6663544c000000010000000100000001000000010000000000010064000042cbe3ee00000011666441540000000278da63101464600000007c002338a8f2a90000000049454e44ae426082"
);

fn fixture_hex(hex: &str, sha256: &str) -> Vec<u8> {
    let bytes: Vec<u8> = hex
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect();
    assert_sha256(&bytes, sha256);
    bytes
}

#[test]
fn apng_16bit_composes_before_rounding_and_preserves_disposal_history() {
    let encoded = fixture_hex(
        RGBA16_APNG,
        "93ed1a60f5cf71acbb75e89ad75c9326d2b11973b8194702b6d4294f88845665",
    );
    let resources = DecodeResources::new(1, 1 << 20);
    let animation = decode_animation(
        &mut Cursor::new(&encoded),
        &limits(resources.clone()),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(animation.loops(), AnimationLoops::Finite(2));
    let expected: [[u8; 8]; 4] = [
        [18, 171, 1, 255, 0, 3, 5, 255],
        [18, 171, 1, 255, 5, 3, 5, 255],
        [255, 255, 0, 255, 0, 3, 5, 255],
        [0, 0, 0, 0, 0, 1, 188, 255],
    ];
    assert_eq!(animation.frames().len(), expected.len());
    for (frame, pixels) in animation.frames().iter().zip(expected) {
        assert_eq!(frame.image().pixels(), &pixels);
        assert_eq!(frame.duration(), Duration::from_millis(10));
    }
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);

    let mut constrained = limits(resources.clone());
    constrained.max_decoder_bytes = 1;
    assert!(matches!(
        decode_animation(
            &mut Cursor::new(&encoded),
            &constrained,
            &CancellationToken::new()
        ),
        Err(Error::BudgetExceeded(_))
    ));
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        decode_animation(
            &mut Cursor::new(&encoded),
            &limits(resources.clone()),
            &cancelled
        ),
        Err(Error::Cancelled)
    ));
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn apng_16bit_grayscale_and_transparency_are_expanded_before_composition() {
    for (hex, hash, expected) in [
        (
            GRAY16_APNG,
            "f0937c535bb507cd3b4c66e5fbd52943cd35f8971de8f40c8a779ff6eca972db",
            [
                [18, 18, 18, 0, 19, 19, 19, 255],
                [0, 0, 0, 0, 19, 19, 19, 255],
            ],
        ),
        (
            GRAY_ALPHA16_APNG,
            "975b8054dd912e44850f7290309cae7ff7103e3ec06f39c1b00a7a7115cf2a14",
            [
                [18, 18, 18, 128, 171, 171, 171, 255],
                [18, 18, 18, 128, 17, 17, 17, 0],
            ],
        ),
    ] {
        let encoded = fixture_hex(hex, hash);
        let resources = DecodeResources::new(1, 1 << 20);
        let animation = decode_animation(
            &mut Cursor::new(encoded),
            &limits(resources.clone()),
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(animation.frames().len(), expected.len());
        for (frame, pixels) in animation.frames().iter().zip(expected) {
            assert_eq!(frame.image().pixels(), &pixels);
        }
        drop(animation);
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }
}

#[test]
fn apng_over_uses_linear_light_for_translucent_layers_at_both_depths() {
    // Reference values were calculated independently from IEC 61966-2-1:
    // decode sRGB, compose straight colors with linear alpha, encode sRGB, round.
    // Frame 1 uses PREVIOUS; transparent frame 2 exposes the restored frame 0.
    for (depth, first, second, transparent) in [
        (
            png::BitDepth::Eight,
            vec![63, 127, 191, 85],
            vec![191, 31, 127, 170],
            vec![0, 0, 0, 0],
        ),
        (
            png::BitDepth::Sixteen,
            vec![0x3f, 0xff, 0x7f, 0xff, 0xbf, 0xff, 0x55, 0x55],
            vec![0xbf, 0xff, 0x1f, 0xff, 0x7f, 0xff, 0xaa, 0xaa],
            vec![0; 8],
        ),
    ] {
        let mut encoded = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut encoded, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(depth);
            encoder.set_animated(3, 1).unwrap();
            encoder.validate_sequence(true);
            let mut writer = encoder.write_header().unwrap();
            writer.set_blend_op(png::BlendOp::Source).unwrap();
            writer.write_image_data(&first).unwrap();
            writer.set_blend_op(png::BlendOp::Over).unwrap();
            writer.set_dispose_op(png::DisposeOp::Previous).unwrap();
            writer.write_image_data(&second).unwrap();
            writer.set_dispose_op(png::DisposeOp::None).unwrap();
            writer.write_image_data(&transparent).unwrap();
            writer.finish().unwrap();
        }
        let resources = DecodeResources::new(1, 1 << 20);
        let animation = decode_animation(
            &mut Cursor::new(encoded),
            &limits(resources.clone()),
            &CancellationToken::new(),
        )
        .unwrap();
        let original = if depth == png::BitDepth::Eight {
            [63, 127, 191, 85]
        } else {
            [64, 127, 191, 85]
        };
        assert_eq!(animation.frames()[0].image().pixels(), &original);
        assert_eq!(animation.frames()[1].image().pixels(), &[180, 58, 139, 198]);
        assert_eq!(animation.frames()[2].image().pixels(), &original);
        drop(animation);
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }
}

#[test]
fn adam7_16bit_apng_expands_partial_subframe_rows() {
    // Original synthetic 3x3 RGBA16, Python zlib level 9, Adam7 pass order.
    // First frame opaque gradient, second frame opaque 2x2 SOURCE at (1,1).
    let encoded = fixture_hex(
        concat!(
            "89504e470d0a1a0a0000000d494844520000000300000003100600000171bf596a000000086163544c0000000200000001848aa3e6",
            "0000001a6663544c0000000000000003000000030000000000000000000100640000c404619a",
            "000000464944415478da63607ec17e817bc7ffff0cdc3bf8178019411cec17843bfeff8fbcc1bf00443380148065423f70ef008b68fd60bfc0bfe0ff7fbd07205dffff1b9de05f00a201b92f2770ca4389a9",
            "0000001a6663544c00000001000000020000000200000001000000010001006401004f8c35cb",
            "0000002b666441540000000278da63381cc0fc42b8e3ff7f06f182390ed2114086bc83b2c6e180ff60c0c0f0ff3f001d861221ccadb94b0000000049454e44ae426082"
        ),
        "1e3b598849b77fa6505f9bfcb40f48f3bba4a763278958bbe22a6dbecccb2436",
    );
    let resources = DecodeResources::new(1, 1 << 20);
    let animation = decode_animation(
        &mut Cursor::new(encoded),
        &limits(resources.clone()),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        animation.frames()[0].image().pixels(),
        &[
            4, 8, 12, 255, 8, 12, 12, 255, 12, 16, 12, 255, 43, 8, 16, 255, 47, 12, 16, 255, 51,
            16, 16, 255, 82, 8, 19, 255, 86, 12, 19, 255, 89, 16, 19, 255,
        ]
    );
    assert_eq!(
        animation.frames()[1].image().pixels(),
        &[
            4, 8, 12, 255, 8, 12, 12, 255, 12, 16, 12, 255, 43, 8, 16, 255, 195, 4, 19, 255, 23,
            156, 27, 255, 82, 8, 19, 255, 31, 35, 195, 255, 255, 255, 0, 255,
        ]
    );
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn separate_default_rgb16_trns_compares_all_sample_bits() {
    // Original synthetic 2x1 RGB16, zlib level 9. Separate default is opaque
    // red; animation starts transparent. tRNS is (1234,5678,9abc); 12ff is
    // intentionally non-matching although it shares the first byte.
    let encoded = fixture_hex(
        concat!(
            "89504e470d0a1a0a0000000d49484452000000020000000110020000002bd0349e000000086163544c0000000200000001848aa3e60000000674524e53123456789abc89e44ee6",
            "0000000f4944415478da63f8ff9f010820240021eb03fd9851e8e1",
            "0000001a6663544c0000000000000001000000010000000100000000000100640000d9b8093a00000013666441540000000178da63103209ab98b507000627026b51fe8293",
            "0000001a6663544c0000000200000001000000010000000000000000000100640000f5a0051300000013666441540000000378da6310fa1f56316b0f000a1e03364f3dc4da0000000049454e44ae426082"
        ),
        "6ea50bf55a8fde0d63dd0283b5270dc191a0be7efc20afc9ed7c27ba243bea7b",
    );
    let resources = DecodeResources::new(1, 1 << 20);
    let animation = decode_animation(
        &mut Cursor::new(encoded),
        &limits(resources.clone()),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        animation.frames()[0].image().pixels(),
        &[0, 0, 0, 0, 18, 86, 154, 0]
    );
    assert_eq!(
        animation.frames()[1].image().pixels(),
        &[19, 86, 154, 255, 18, 86, 154, 0]
    );
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

fn partial_rect_previous_apng(play_count: u32) -> Vec<u8> {
    let mut encoded = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut encoded, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_animated(5, play_count).unwrap();
        encoder.validate_sequence(true);
        let mut writer = encoder.write_header().unwrap();
        writer.set_frame_delay(0, 100).unwrap();
        writer.set_dispose_op(png::DisposeOp::None).unwrap();
        writer.set_blend_op(png::BlendOp::Source).unwrap();
        writer
            .write_image_data(&[10, 20, 30, 255, 0, 255, 0, 255])
            .unwrap();

        writer.set_frame_dimension(1, 1).unwrap();
        writer.set_frame_position(1, 0).unwrap();
        writer.set_frame_delay(1, 100).unwrap();
        writer.set_dispose_op(png::DisposeOp::Previous).unwrap();
        writer.set_blend_op(png::BlendOp::Over).unwrap();
        writer.write_image_data(&[255, 0, 0, 128]).unwrap();

        writer.reset_frame_position().unwrap();
        writer.set_frame_dimension(1, 1).unwrap();
        writer.set_frame_position(1, 0).unwrap();
        writer.set_frame_delay(1, 100).unwrap();
        writer.set_dispose_op(png::DisposeOp::None).unwrap();
        writer.set_blend_op(png::BlendOp::Source).unwrap();
        writer.write_image_data(&[0, 255, 0, 255]).unwrap();

        writer.reset_frame_position().unwrap();
        writer.set_frame_dimension(1, 1).unwrap();
        writer.set_frame_position(0, 0).unwrap();
        writer.set_frame_delay(1, 100).unwrap();
        writer.set_dispose_op(png::DisposeOp::Background).unwrap();
        writer.set_blend_op(png::BlendOp::Source).unwrap();
        writer.write_image_data(&[255, 255, 0, 255]).unwrap();

        writer.reset_frame_position().unwrap();
        writer.set_frame_dimension(1, 1).unwrap();
        writer.set_frame_position(1, 0).unwrap();
        writer.set_frame_delay(1, 100).unwrap();
        writer.set_dispose_op(png::DisposeOp::None).unwrap();
        writer.set_blend_op(png::BlendOp::Over).unwrap();
        writer.write_image_data(&[0, 0, 255, 128]).unwrap();
        writer.finish().unwrap();
    }
    encoded
}

#[test]
fn separate_default_apng_starts_animation_on_transparent_canvas() {
    const SETTINGS: &str = "png=0.18.0;canvas=2x1;rgba8;separate_default=[10,20,30,255,10,20,30,255];frames=2;frame0=rect(1,0,1,1):[255,0,0,255],source,delay=1/100;frame1=rect(0,0,1,1):[0,255,0,255],source,delay=1/100;plays=1";
    assert_sha256(
        SETTINGS.as_bytes(),
        "46aa5e367368baa1ef7e7d8827122c3e8678937893d0ac1ba726155d80862df1",
    );
    let mut encoded = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut encoded, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_animated(2, 1).unwrap();
        encoder.set_sep_def_img(true).unwrap();
        encoder.validate_sequence(true);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&[10, 20, 30, 255, 10, 20, 30, 255])
            .unwrap();
        writer.set_frame_dimension(1, 1).unwrap();
        writer.set_frame_position(1, 0).unwrap();
        writer.set_frame_delay(1, 100).unwrap();
        writer.set_blend_op(png::BlendOp::Source).unwrap();
        writer.write_image_data(&[255, 0, 0, 255]).unwrap();
        writer.reset_frame_position().unwrap();
        writer.set_frame_dimension(1, 1).unwrap();
        writer.write_image_data(&[0, 255, 0, 255]).unwrap();
        writer.finish().unwrap();
    }
    println!(
        "separate-default APNG fixture_sha256={:x}",
        Sha256::digest(&encoded)
    );
    let resources = DecodeResources::new(1, 1 << 20);
    let animation = decode_animation(
        &mut Cursor::new(&encoded),
        &limits(resources.clone()),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(animation.loops(), AnimationLoops::Finite(1));
    assert_eq!(animation.frames().len(), 2);
    assert_eq!(animation.loop_duration(), Duration::from_millis(20));
    assert_eq!(
        animation.frames()[0].image().pixels(),
        &[0, 0, 0, 0, 255, 0, 0, 255]
    );
    assert_eq!(
        animation.frames()[1].image().pixels(),
        &[0, 255, 0, 255, 255, 0, 0, 255]
    );
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);

    encoded.truncate(encoded.len() - 5);
    assert!(
        decode_animation(
            &mut Cursor::new(&encoded),
            &limits(resources.clone()),
            &CancellationToken::new(),
        )
        .is_err()
    );
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn apng_subframes_compose_full_canvas_and_share_a_bounded_timeline() {
    let resources = DecodeResources::new(1, 1 << 20);
    let encoded = partial_rect_previous_apng(2);
    println!(
        "APNG config_sha256={:x} settings={APNG_SETTINGS}",
        Sha256::digest(APNG_SETTINGS.as_bytes())
    );
    println!("APNG fixture_sha256={:x}", Sha256::digest(&encoded));
    assert_sha256(
        APNG_SETTINGS.as_bytes(),
        "4960c500b02bfa20654df299568b29dea2554e0ace6299284b8e9e175e82f28f",
    );
    assert_sha256(
        &encoded,
        "9a2efd0e082adadd8e166d92a8dd2724bf27484378375c9fac7fa91d5bd5e079",
    );

    let animation = decode_animation(
        &mut Cursor::new(&encoded),
        &limits(resources.clone()),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(animation.frames().len(), 5);
    assert_eq!(animation.loops(), AnimationLoops::Finite(2));
    assert_eq!(animation.loop_duration(), Duration::from_millis(50));
    assert_eq!(animation.frames()[0].duration(), Duration::from_millis(10));
    assert_eq!(
        animation.frames()[0].image().pixels(),
        &[10, 20, 30, 255, 0, 255, 0, 255]
    );
    assert_eq!(
        animation.frames()[1].image().pixels(),
        &[10, 20, 30, 255, 188, 187, 0, 255]
    );
    assert_eq!(
        animation.frames()[2].image().pixels(),
        &[10, 20, 30, 255, 0, 255, 0, 255]
    );
    assert_eq!(
        animation.frames()[3].image().pixels(),
        &[255, 255, 0, 255, 0, 255, 0, 255]
    );
    assert_eq!(
        animation.frames()[4].image().pixels(),
        &[0, 0, 0, 0, 0, 187, 188, 255]
    );
    assert_eq!(
        animation.frame_at(Duration::ZERO).image().pixels(),
        animation.frames()[0].image().pixels()
    );
    assert_eq!(
        animation
            .frame_at(Duration::from_millis(10))
            .image()
            .pixels(),
        animation.frames()[1].image().pixels()
    );
    assert_eq!(
        animation
            .frame_at(Duration::from_millis(20))
            .image()
            .pixels(),
        animation.frames()[2].image().pixels()
    );
    assert_eq!(
        animation
            .frame_at(Duration::from_millis(40))
            .image()
            .pixels(),
        animation.frames()[4].image().pixels()
    );
    assert_eq!(
        animation
            .frame_at(Duration::from_millis(100))
            .image()
            .pixels(),
        animation.frames()[4].image().pixels()
    );
    assert!(resources.cpu_bytes_in_use() > 0);
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn malformed_apng_is_rejected_without_retaining_canvas_memory() {
    let resources = DecodeResources::new(1, 1 << 20);
    let mut encoded = partial_rect_previous_apng(2);
    let end = encoded.len();
    encoded.truncate(end.saturating_sub(5));
    assert!(matches!(
        decode_animation(
            &mut Cursor::new(&encoded),
            &limits(resources.clone()),
            &CancellationToken::new(),
        ),
        Err(Error::Malformed(MalformedReason::InvalidEncodedData))
    ));
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn static_decode_never_publishes_an_apng_subframe() {
    let encoded = partial_rect_previous_apng(2);
    assert!(matches!(
        decode_image(
            &mut Cursor::new(&encoded),
            &limits(DecodeResources::new(1, 1 << 20)),
            &CancellationToken::new(),
        ),
        Err(Error::Unsupported(UnsupportedReason::AnimatedImage))
    ));
}

fn update_chunk_crc(bytes: &mut [u8], chunk_start: usize) {
    let chunk_len = u32::from_be_bytes(
        bytes[chunk_start..chunk_start + 4]
            .try_into()
            .expect("four-byte PNG chunk length"),
    ) as usize;
    let crc_start = chunk_start + 8 + chunk_len;
    let mut crc = !0_u32;
    for byte in &bytes[chunk_start + 4..crc_start] {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0_u32.wrapping_sub(crc & 1)));
        }
    }
    bytes[crc_start..crc_start + 4].copy_from_slice(&(!crc).to_be_bytes());
}

// Source-generated PNG chunks with uncompressed zlib streams. The Adam7 pass
// rows use filter 0 and are small enough for one DEFLATE stored block.
fn fixture_png_chunk(encoded: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    let start = encoded.len();
    encoded.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
    encoded.extend_from_slice(kind);
    encoded.extend_from_slice(data);
    encoded.extend_from_slice(&[0; 4]);
    update_chunk_crc(encoded, start);
}

fn fixture_adam7_zlib(width: usize, height: usize, pixels: &[[u8; 4]]) -> Vec<u8> {
    assert_eq!(pixels.len(), width * height);
    let passes = [
        (0, 0, 8, 8),
        (4, 0, 8, 8),
        (0, 4, 4, 8),
        (2, 0, 4, 4),
        (0, 2, 2, 4),
        (1, 0, 2, 2),
        (0, 1, 1, 2),
    ];
    let mut scanlines = Vec::new();
    for (start_x, start_y, step_x, step_y) in passes {
        if start_x >= width {
            continue;
        }
        for y in (start_y..height).step_by(step_y) {
            scanlines.push(0);
            for x in (start_x..width).step_by(step_x) {
                scanlines.extend_from_slice(&pixels[y * width + x]);
            }
        }
    }
    let len = u16::try_from(scanlines.len()).unwrap();
    let mut zlib = vec![0x78, 0x01, 0x01];
    zlib.extend_from_slice(&len.to_le_bytes());
    zlib.extend_from_slice(&(!len).to_le_bytes());
    zlib.extend_from_slice(&scanlines);
    let (mut a, mut b) = (1_u32, 0_u32);
    for byte in scanlines {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());
    zlib
}

fn separate_default_adam7_apng() -> Vec<u8> {
    let mut encoded = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&3_u32.to_be_bytes());
    ihdr.extend_from_slice(&2_u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 1]);
    fixture_png_chunk(&mut encoded, b"IHDR", &ihdr);
    fixture_png_chunk(&mut encoded, b"acTL", &[0, 0, 0, 2, 0, 0, 0, 1]);
    let default = [[90, 80, 70, 255]; 6];
    fixture_png_chunk(&mut encoded, b"IDAT", &fixture_adam7_zlib(3, 2, &default));
    for (sequence, x, dispose, pixels) in [
        (0_u32, 1_u32, 2_u8, [[255, 0, 0, 255], [0, 0, 255, 255]]),
        (2_u32, 2_u32, 0_u8, [[0, 255, 0, 255], [255, 255, 0, 255]]),
    ] {
        let mut control = Vec::new();
        for value in [sequence, 1, 2, x, 0] {
            control.extend_from_slice(&value.to_be_bytes());
        }
        control.extend_from_slice(&[0, 1, 0, 100, dispose, 0]);
        fixture_png_chunk(&mut encoded, b"fcTL", &control);
        let mut data = (sequence + 1).to_be_bytes().to_vec();
        data.extend_from_slice(&fixture_adam7_zlib(1, 2, &pixels));
        fixture_png_chunk(&mut encoded, b"fdAT", &data);
    }
    fixture_png_chunk(&mut encoded, b"IEND", &[]);
    encoded
}

#[test]
fn separate_default_adam7_partial_rows_compose_with_canvas_stride() {
    let encoded = separate_default_adam7_apng();
    println!(
        "Adam7 separate-default APNG fixture_sha256={:x}",
        Sha256::digest(&encoded)
    );
    assert_sha256(
        &encoded,
        "4e29ef6454dd5d34a32482a7102685b2abfd9ed85d93ccb1079cd8d3ab34db34",
    );
    let resources = DecodeResources::new(1, 1 << 20);
    let animation = decode_animation(
        &mut Cursor::new(&encoded),
        &limits(resources.clone()),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(animation.frames().len(), 2);
    assert_eq!(animation.loops(), AnimationLoops::Finite(1));
    assert_eq!(animation.loop_duration(), Duration::from_millis(20));
    assert_eq!(
        animation.frames()[0].image().pixels(),
        &[
            0, 0, 0, 0, 255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 0, 0, 0, 0,
        ]
    );
    assert_eq!(
        animation.frames()[1].image().pixels(),
        &[
            0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 0, 255,
        ]
    );
    assert_eq!(resources.cpu_bytes_in_use(), 48);
    assert_eq!(resources.active_decodes(), 0);
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);

    let mut malformed = encoded.clone();
    let control = malformed
        .windows(4)
        .position(|bytes| bytes == b"fcTL")
        .unwrap();
    malformed[control + 16..control + 20].copy_from_slice(&3_u32.to_be_bytes());
    update_chunk_crc(&mut malformed, control - 4);
    assert!(matches!(
        decode_animation(
            &mut Cursor::new(malformed),
            &limits(resources.clone()),
            &CancellationToken::new(),
        ),
        Err(Error::Malformed(MalformedReason::InvalidEncodedData))
    ));
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);

    for declared in [1_u32, 3] {
        let mut malformed = encoded.clone();
        let control = malformed
            .windows(4)
            .position(|bytes| bytes == b"acTL")
            .unwrap();
        malformed[control + 4..control + 8].copy_from_slice(&declared.to_be_bytes());
        update_chunk_crc(&mut malformed, control - 4);
        assert!(matches!(
            decode_animation(
                &mut Cursor::new(malformed),
                &limits(resources.clone()),
                &CancellationToken::new(),
            ),
            Err(Error::Malformed(MalformedReason::InvalidEncodedData))
        ));
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }
}

#[test]
fn separate_default_noninterlaced_subframes_address_rows_and_restore_history() {
    let mut encoded = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut encoded, 2, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_animated(3, 1).unwrap();
        encoder.set_sep_def_img(true).unwrap();
        encoder.validate_sequence(true);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[90; 16]).unwrap();
        writer.set_frame_dimension(1, 2).unwrap();
        writer.set_blend_op(png::BlendOp::Source).unwrap();
        writer
            .write_image_data(&[255, 0, 0, 255, 0, 0, 255, 255])
            .unwrap();
        writer.reset_frame_position().unwrap();
        writer.set_frame_dimension(2, 1).unwrap();
        writer.set_frame_position(0, 1).unwrap();
        writer.set_dispose_op(png::DisposeOp::Previous).unwrap();
        writer
            .write_image_data(&[0, 255, 0, 255, 255, 255, 255, 255])
            .unwrap();
        writer.reset_frame_position().unwrap();
        writer.set_frame_dimension(1, 1).unwrap();
        writer.set_frame_position(1, 0).unwrap();
        writer.set_dispose_op(png::DisposeOp::None).unwrap();
        writer.write_image_data(&[255, 255, 0, 255]).unwrap();
        writer.finish().unwrap();
    }
    let resources = DecodeResources::new(1, 1 << 20);
    let animation = decode_animation(
        &mut Cursor::new(&encoded),
        &limits(resources.clone()),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(animation.frames().len(), 3);
    assert_eq!(
        animation.frames()[0].image().pixels(),
        &[255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 255, 255, 0, 0, 0, 0]
    );
    assert_eq!(
        animation.frames()[1].image().pixels(),
        &[
            255, 0, 0, 255, 0, 0, 0, 0, 0, 255, 0, 255, 255, 255, 255, 255
        ]
    );
    assert_eq!(
        animation.frames()[2].image().pixels(),
        &[255, 0, 0, 255, 255, 255, 0, 255, 0, 0, 255, 255, 0, 0, 0, 0]
    );
    assert_eq!(resources.cpu_bytes_in_use(), 48);
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn invalid_subframe_rectangle_is_rejected_without_retained_memory() {
    let resources = DecodeResources::new(1, 1 << 20);
    let mut encoded = partial_rect_previous_apng(2);
    let control_type = encoded
        .windows(4)
        .position(|bytes| bytes == b"fcTL")
        .expect("APNG frame control");
    let chunk_start = control_type - 4;
    let x_offset = control_type + 4 + 12;
    encoded[x_offset..x_offset + 4].copy_from_slice(&2_u32.to_be_bytes());
    update_chunk_crc(&mut encoded, chunk_start);
    assert!(matches!(
        decode_animation(
            &mut Cursor::new(&encoded),
            &limits(resources.clone()),
            &CancellationToken::new(),
        ),
        Err(Error::Malformed(MalformedReason::InvalidEncodedData))
    ));
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}
#[test]
fn apng_zero_play_count_means_infinite() {
    let encoded = partial_rect_previous_apng(0);
    let animation = decode_animation(
        &mut Cursor::new(&encoded),
        &limits(DecodeResources::new(1, 1 << 20)),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(animation.loops(), AnimationLoops::Infinite);
    assert_eq!(
        animation
            .frame_at(Duration::from_millis(50))
            .image()
            .pixels(),
        animation.frames()[0].image().pixels()
    );
    assert_eq!(
        animation
            .frame_at(Duration::from_millis(60))
            .image()
            .pixels(),
        animation.frames()[1].image().pixels()
    );
}

#[test]
fn excessive_declared_frame_count_is_rejected_before_canvas_allocation() {
    let resources = DecodeResources::new(1, 1 << 20);
    let mut encoded = partial_rect_previous_apng(2);
    let animation_type = encoded
        .windows(4)
        .position(|bytes| bytes == b"acTL")
        .expect("APNG animation control");
    let chunk_start = animation_type - 4;
    let frame_count = animation_type + 4;
    encoded[frame_count..frame_count + 4].copy_from_slice(&257_u32.to_be_bytes());
    update_chunk_crc(&mut encoded, chunk_start);
    assert!(matches!(
        decode_animation(
            &mut Cursor::new(&encoded),
            &limits(resources.clone()),
            &CancellationToken::new(),
        ),
        Err(Error::BudgetExceeded(ascii_core::BudgetKind::WorkUnits))
    ));
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn gif_decode_uses_bytes_after_the_sniff_prefix() {
    let resources = DecodeResources::new(1, 1 << 20);
    let encoded = partial_disposal_gif(None);
    assert!(
        encoded.len() > 12,
        "fixture must extend beyond the sniff prefix"
    );

    let animation = decode_animation(
        &mut Cursor::new(&encoded),
        &limits(resources.clone()),
        &CancellationToken::new(),
    )
    .unwrap();

    assert_eq!(animation.frames().len(), 4);
    assert_eq!(
        animation.frames()[0].image().pixels(),
        &[255, 0, 0, 255, 255, 0, 0, 255]
    );
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn gif_subframes_compose_disposal_transparency_and_repeat_timeline() {
    let resources = DecodeResources::new(1, 1 << 20);
    let encoded = partial_disposal_gif(Some(gif::Repeat::Finite(1)));
    println!(
        "GIF config_sha256={:x} settings={GIF_SETTINGS}",
        Sha256::digest(GIF_SETTINGS.as_bytes())
    );
    println!("GIF fixture_sha256={:x}", Sha256::digest(&encoded));
    assert_sha256(
        GIF_SETTINGS.as_bytes(),
        "dc797df0c1e556719cea89374be0017617b45ac9abb97cd7acb4ca71f65b1092",
    );
    assert_sha256(
        &encoded,
        "d5a5dc5f85f99530aab8862e84a9c5b4c8536dec155cda61bc1bb013edf8be29",
    );
    let animation = decode_animation(
        &mut Cursor::new(&encoded),
        &limits(resources.clone()),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(animation.frames().len(), 4);
    assert_eq!(animation.loops(), AnimationLoops::Finite(2));
    assert_eq!(animation.loop_duration(), Duration::from_millis(50));
    assert_eq!(animation.frames()[0].duration(), Duration::from_millis(10));
    assert_eq!(animation.frames()[1].duration(), Duration::from_millis(10));
    assert_eq!(animation.frames()[2].duration(), Duration::from_millis(20));
    assert_eq!(animation.frames()[3].duration(), Duration::from_millis(10));
    assert_eq!(
        animation.frames()[0].image().pixels(),
        &[255, 0, 0, 255, 255, 0, 0, 255]
    );
    assert_eq!(
        animation.frames()[1].image().pixels(),
        &[255, 0, 0, 255, 0, 255, 0, 255]
    );
    assert_eq!(
        animation.frames()[2].image().pixels(),
        &[255, 0, 0, 255, 0, 0, 255, 255]
    );
    assert_eq!(
        animation.frames()[3].image().pixels(),
        &[255, 0, 0, 255, 0, 0, 0, 255]
    );
    assert_eq!(
        animation
            .frame_at(Duration::from_millis(50))
            .image()
            .pixels(),
        animation.frames()[0].image().pixels()
    );
    assert_eq!(
        animation
            .frame_at(Duration::from_millis(60))
            .image()
            .pixels(),
        animation.frames()[1].image().pixels()
    );
    assert_eq!(
        animation
            .frame_at(Duration::from_millis(100))
            .image()
            .pixels(),
        animation.frames()[3].image().pixels()
    );
    assert!(resources.cpu_bytes_in_use() > 0);
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn gif_exact_budget_does_not_double_charge_the_encoded_snapshot() {
    let encoded = partial_disposal_gif(Some(gif::Repeat::Finite(1)));
    let encoded_bytes = u64::try_from(encoded.len()).unwrap();
    let canvas_pixels = 2_u64;
    let canvas_bytes = canvas_pixels * 4;
    let workspace_bytes = canvas_bytes * 3 + canvas_pixels + 64 * 1024;
    let retained_frame_bytes = canvas_bytes * 4;
    let raster_budget = encoded_bytes + workspace_bytes + retained_frame_bytes;
    let resources = DecodeResources::new(1, raster_budget);
    let limits = DecodeLimits::new(
        Budget::new(1 << 20, raster_budget, 1 << 20),
        resources.clone(),
        8,
        8,
        encoded_bytes,
        workspace_bytes,
    );

    let animation = decode_animation(
        &mut Cursor::new(&encoded),
        &limits,
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(animation.frames().len(), 4);
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn gif_initial_canvas_work_is_checked_before_allocation_without_double_charge() {
    let mut encoded = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut encoded, 256, 256, &[0, 0, 0, 255, 0, 0]).unwrap();
        let frame = gif::Frame::from_indexed_pixels(1, 1, vec![1], None);
        encoder.write_frame(&frame).unwrap();
    }
    let pixels = 256_u64 * 256;
    let encoded_work = 2 * u64::try_from(encoded.len()).unwrap();
    let initial_work = encoded_work + 2 * pixels;
    let full_work = encoded_work + 6 * pixels + 1;
    for (work_budget, succeeds) in [
        (initial_work - 1, false),
        (full_work - 1, false),
        (full_work, true),
    ] {
        let resources = DecodeResources::new(1, 16 << 20);
        let limits = DecodeLimits::new(
            Budget::new(16 << 20, 16 << 20, work_budget),
            resources.clone(),
            256,
            256,
            1 << 20,
            16 << 20,
        );
        let result = decode_animation(
            &mut Cursor::new(&encoded),
            &limits,
            &CancellationToken::new(),
        );
        if succeeds {
            let animation = result.unwrap();
            assert_eq!(animation.frames().len(), 1);
            drop(animation);
        } else {
            assert!(matches!(
                result,
                Err(Error::BudgetExceeded(ascii_core::BudgetKind::WorkUnits))
            ));
        }
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }

    // A structurally scanned GIF without any image must also pass the initial
    // work check before decoder initialization or canvas allocation.
    let palette_end = 13 + (3_usize << ((encoded[10] & 7) + 1));
    encoded.truncate(palette_end);
    encoded.push(0x3b);
    let resources = DecodeResources::new(1, 16 << 20);
    let work_budget = 2 * u64::try_from(encoded.len()).unwrap() + 2 * pixels - 1;
    let limits = DecodeLimits::new(
        Budget::new(16 << 20, 16 << 20, work_budget),
        resources.clone(),
        256,
        256,
        1 << 20,
        16 << 20,
    );
    assert!(matches!(
        decode_animation(
            &mut Cursor::new(&encoded),
            &limits,
            &CancellationToken::new()
        ),
        Err(Error::BudgetExceeded(ascii_core::BudgetKind::WorkUnits))
    ));
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn gif_infinite_repeat_and_static_still_gate_are_truthful() {
    let resources = DecodeResources::new(1, 1 << 20);
    let encoded = partial_disposal_gif(Some(gif::Repeat::Infinite));
    let animation = decode_animation(
        &mut Cursor::new(&encoded),
        &limits(resources.clone()),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(animation.loops(), AnimationLoops::Infinite);
    drop(animation);
    assert!(matches!(
        decode_image(
            &mut Cursor::new(&encoded),
            &limits(resources.clone()),
            &CancellationToken::new(),
        ),
        Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat))
    ));
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn invalid_gif_rectangle_releases_all_decode_resources() {
    let resources = DecodeResources::new(1, 1 << 20);
    let mut encoded = partial_disposal_gif(None);
    let image_descriptor = encoded
        .iter()
        .position(|byte| *byte == 0x2c)
        .expect("first GIF image descriptor");
    encoded[image_descriptor + 1..image_descriptor + 3].copy_from_slice(&2_u16.to_le_bytes());
    assert!(matches!(
        decode_animation(
            &mut Cursor::new(&encoded),
            &limits(resources.clone()),
            &CancellationToken::new(),
        ),
        Err(Error::Malformed(MalformedReason::InvalidEncodedData))
    ));
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn gif_excessive_frame_count_releases_all_decode_resources() {
    let resources = DecodeResources::new(1, 1 << 20);
    let palette = [0, 0, 0, 255, 0, 0];
    let mut encoded = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut encoded, 1, 1, &palette).unwrap();
        for _ in 0..=ascii_media::MAX_ANIMATION_FRAMES {
            let mut frame = gif::Frame::from_indexed_pixels(1, 1, vec![1], None);
            frame.delay = 1;
            encoder.write_frame(&frame).unwrap();
        }
    }
    assert!(matches!(
        decode_animation(
            &mut Cursor::new(&encoded),
            &limits(resources.clone()),
            &CancellationToken::new(),
        ),
        Err(Error::BudgetExceeded(ascii_core::BudgetKind::WorkUnits))
    ));
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn apng_first_previous_disposal_restores_the_initial_canvas() {
    let resources = DecodeResources::new(1, 1 << 20);
    let mut encoded = partial_rect_previous_apng(2);
    let frame_control = encoded
        .windows(4)
        .position(|bytes| bytes == b"fcTL")
        .expect("first APNG frame control");
    let chunk_start = frame_control - 4;
    encoded[frame_control + 4 + 24] = 2;
    update_chunk_crc(&mut encoded, chunk_start);
    let settings = format!("{APNG_SETTINGS};mutation=frame0.dispose=previous;fcTL-crc=updated");
    assert_sha256(
        &encoded,
        "90446459a823e11715c4e128960ece9b97cb820e7876aa92e31e7b7dfa85f5ca",
    );
    assert_sha256(
        settings.as_bytes(),
        "a17c43ba4d9d5d33e02c1eb270db702f96a3a2ac4a3c8dedee9ae4ddef9644aa",
    );
    println!(
        "APNG first_previous config_sha256={:x} settings={settings}",
        Sha256::digest(settings.as_bytes())
    );
    println!(
        "APNG first_previous fixture_sha256={:x}",
        Sha256::digest(&encoded)
    );
    let animation = decode_animation(
        &mut Cursor::new(&encoded),
        &limits(resources.clone()),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        animation.frames()[1].image().pixels(),
        &[0, 0, 0, 0, 255, 0, 0, 128]
    );
    assert_eq!(
        animation.frames()[2].image().pixels(),
        &[0, 0, 0, 0, 0, 255, 0, 255]
    );
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
}

#[test]
fn fuzz_corpus_apng_and_gif_seeds_decode_as_animations() {
    let resources = DecodeResources::new(1, 1 << 20);

    for (encoded, width, height) in [
        (
            &include_bytes!("../../../fuzz/corpus/image_decode/repo-apng-1x1")[..],
            1,
            1,
        ),
        (
            &include_bytes!("../../../fuzz/corpus/image_decode/repo-gif-1x1")[..],
            1,
            1,
        ),
    ] {
        let animation = decode_animation(
            &mut Cursor::new(encoded),
            &limits(resources.clone()),
            &CancellationToken::new(),
        )
        .expect("fuzz corpus animation seed must decode through decode_animation");
        assert_eq!(animation.frames().len(), 1);
        assert_eq!(
            (
                animation.frames()[0].image().width(),
                animation.frames()[0].image().height()
            ),
            (width, height)
        );
        assert!(resources.cpu_bytes_in_use() > 0);
        drop(animation);
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }
}

/// Deterministic reference compositor and golden checks for the GIF/APNG canvas model.
mod canvas_semantics {
    use super::*;

    const W: usize = 4;
    const H: usize = 3;
    const BACKGROUND: [u8; 4] = [20, 30, 40, 255];
    // Global palette: index 0 is the logical-screen background; index 3 is the transparent index.
    const PALETTE: [[u8; 3]; 4] = [[20, 30, 40], [255, 0, 0], [0, 255, 0], [0, 0, 255]];
    const TRANSPARENT: u8 = 3;

    #[derive(Clone, Copy)]
    struct Rect {
        x: usize,
        y: usize,
        w: usize,
        h: usize,
    }

    struct Step {
        rect: Rect,
        indices: Vec<u8>,
        dispose: gif::DisposalMethod,
    }

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self, bound: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            usize::try_from((self.0 >> 33) % bound as u64).unwrap()
        }
    }

    fn plan(seed: u64, frames: usize) -> Vec<Step> {
        let mut rng = Lcg(seed);
        (0..frames)
            .map(|index| {
                let x = rng.next(W);
                let y = rng.next(H);
                let w = 1 + rng.next(W - x);
                let h = 1 + rng.next(H - y);
                let indices = (0..w * h)
                    .map(|_| u8::try_from(rng.next(4)).unwrap())
                    .collect();
                // The first frame never restores to "previous": there is no previous canvas.
                let dispose = match if index == 0 { rng.next(3) } else { rng.next(4) } {
                    0 => gif::DisposalMethod::Keep,
                    1 => gif::DisposalMethod::Any,
                    2 => gif::DisposalMethod::Background,
                    _ => gif::DisposalMethod::Previous,
                };
                Step {
                    rect: Rect { x, y, w, h },
                    indices,
                    dispose,
                }
            })
            .collect()
    }

    fn encode(steps: &[Step]) -> Vec<u8> {
        let palette: Vec<u8> = PALETTE.iter().flatten().copied().collect();
        let mut encoded = Vec::new();
        {
            let mut encoder =
                gif::Encoder::new(&mut encoded, W as u16, H as u16, &palette).unwrap();
            for step in steps {
                let mut frame = gif::Frame::from_indexed_pixels(
                    step.rect.w as u16,
                    step.rect.h as u16,
                    step.indices.clone(),
                    Some(TRANSPARENT),
                );
                frame.left = step.rect.x as u16;
                frame.top = step.rect.y as u16;
                frame.dispose = step.dispose;
                frame.delay = 5;
                encoder.write_frame(&frame).unwrap();
            }
        }
        encoded
    }

    /// Independent model: what every composed canvas must contain, per GIF89a disposal rules.
    fn reference(steps: &[Step]) -> Vec<Vec<u8>> {
        let mut canvas = BACKGROUND.repeat(W * H);
        let mut out = Vec::new();
        for step in steps {
            let before = canvas.clone();
            for row in 0..step.rect.h {
                for column in 0..step.rect.w {
                    let index = step.indices[row * step.rect.w + column];
                    if index == TRANSPARENT {
                        continue;
                    }
                    let at = ((step.rect.y + row) * W + step.rect.x + column) * 4;
                    let [r, g, b] = PALETTE[usize::from(index)];
                    canvas[at..at + 4].copy_from_slice(&[r, g, b, 255]);
                }
            }
            out.push(canvas.clone());
            match step.dispose {
                gif::DisposalMethod::Keep | gif::DisposalMethod::Any => {}
                gif::DisposalMethod::Background => {
                    for row in 0..step.rect.h {
                        for column in 0..step.rect.w {
                            let at = ((step.rect.y + row) * W + step.rect.x + column) * 4;
                            canvas[at..at + 4].copy_from_slice(&BACKGROUND);
                        }
                    }
                }
                gif::DisposalMethod::Previous => canvas = before,
            }
        }
        out
    }

    #[test]
    fn every_composed_gif_canvas_pixel_matches_the_reference_model() {
        for seed in 0..64_u64 {
            let steps = plan(seed, 6);
            let encoded = encode(&steps);
            let expected = reference(&steps);
            let resources = DecodeResources::new(1, 1 << 20);
            let animation = decode_animation(
                &mut Cursor::new(&encoded),
                &limits(resources.clone()),
                &CancellationToken::new(),
            )
            .unwrap_or_else(|error| panic!("seed {seed}: {error:?}"));
            assert_eq!(animation.frames().len(), expected.len(), "seed {seed}");
            for (index, (frame, canvas)) in animation.frames().iter().zip(&expected).enumerate() {
                assert_eq!(
                    (frame.image().width(), frame.image().height()),
                    (W as u32, H as u32)
                );
                assert_eq!(
                    frame.image().pixels(),
                    canvas.as_slice(),
                    "seed {seed} frame {index}"
                );
            }
            // Retained history is one canvas per published frame plus bounded scratch.
            let canvas_bytes = W * H * 4;
            assert!(resources.cpu_bytes_in_use() >= (expected.len() * canvas_bytes) as u64);
            drop(animation);
            assert_eq!(resources.cpu_bytes_in_use(), 0, "seed {seed}");
            assert_eq!(resources.active_decodes(), 0);
        }
    }

    #[test]
    fn retained_history_cannot_exceed_the_decode_resource_cap() {
        let steps = plan(7, 6);
        let encoded = encode(&steps);
        // Room for the canvas and previous-restore scratch but not six retained frames.
        let resources = DecodeResources::new(1, (W * H * 4 * 3) as u64);
        let result = decode_animation(
            &mut Cursor::new(&encoded),
            &limits(resources.clone()),
            &CancellationToken::new(),
        );
        assert!(
            matches!(result, Err(Error::BudgetExceeded(_))),
            "{result:?}"
        );
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }
}

/// Timeline normalization, loop semantics and preview/export frame selection.
mod normalized_timeline {
    use super::*;

    fn gif_with_delays(delays: &[u16], repeat: Option<gif::Repeat>) -> Vec<u8> {
        let palette = [0, 0, 0, 255, 255, 255];
        let mut encoded = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut encoded, 1, 1, &palette).unwrap();
            if let Some(repeat) = repeat {
                encoder.set_repeat(repeat).unwrap();
            }
            for (index, delay) in delays.iter().enumerate() {
                let mut frame =
                    gif::Frame::from_indexed_pixels(1, 1, vec![(index % 2) as u8], None);
                frame.delay = *delay;
                encoder.write_frame(&frame).unwrap();
            }
        }
        encoded
    }

    fn decode(
        encoded: &[u8],
        resources: &DecodeResources,
    ) -> Result<ascii_media::Animation, Error> {
        decode_animation(
            &mut Cursor::new(encoded),
            &limits(resources.clone()),
            &CancellationToken::new(),
        )
    }

    #[test]
    fn zero_and_short_durations_are_floored_and_the_timeline_is_positive() {
        let resources = DecodeResources::new(1, 1 << 20);
        let animation = decode(
            &gif_with_delays(&[0, 0, 1, 2, 0], Some(gif::Repeat::Infinite)),
            &resources,
        )
        .unwrap();
        let mut expected_start = Duration::ZERO;
        for (frame, centiseconds) in animation.frames().iter().zip([0_u64, 0, 1, 2, 0]) {
            assert_eq!(frame.presentation_time(), expected_start);
            assert!(frame.duration() >= ascii_media::MIN_FRAME_DURATION);
            assert_eq!(
                frame.duration(),
                Duration::from_millis(centiseconds * 10).max(ascii_media::MIN_FRAME_DURATION)
            );
            expected_start += frame.duration();
        }
        assert_eq!(animation.loop_duration(), expected_start);
        assert!(animation.loop_duration() > Duration::ZERO);
        assert_eq!(animation.loops(), AnimationLoops::Infinite);
    }

    #[test]
    fn selection_is_total_wraps_when_infinite_and_holds_when_finite() {
        let resources = DecodeResources::new(1, 1 << 20);
        let infinite = decode(
            &gif_with_delays(&[3, 1, 2], Some(gif::Repeat::Infinite)),
            &resources,
        )
        .unwrap();
        let total = infinite.loop_duration();
        for loop_index in [0_u32, 1, 7, 1_000_000] {
            for (index, frame) in infinite.frames().iter().enumerate() {
                let at = total * loop_index + frame.presentation_time();
                assert!(std::ptr::eq(
                    infinite.frame_at(at),
                    &infinite.frames()[index]
                ));
            }
        }
        // Absurd elapsed times neither panic nor spin.
        assert!(std::ptr::eq(
            infinite.frame_at(Duration::MAX),
            infinite.frame_at(Duration::from_nanos(
                u64::try_from(Duration::MAX.as_nanos() % total.as_nanos()).unwrap()
            )),
        ));

        // `Repeat::Finite(1)` means one repetition after the first play: two plays total.
        let finite = decode(
            &gif_with_delays(&[3, 1, 2], Some(gif::Repeat::Finite(1))),
            &resources,
        )
        .unwrap();
        assert_eq!(finite.loops(), AnimationLoops::Finite(2));
        let end = finite.loop_duration() * 2;
        let last = finite.frames().last().unwrap();
        for elapsed in [end, end + Duration::from_millis(1), Duration::MAX] {
            assert!(std::ptr::eq(finite.frame_at(elapsed), last));
        }
        assert!(std::ptr::eq(
            finite.frame_at(end - Duration::from_millis(1)),
            last
        ));
        assert!(std::ptr::eq(
            finite.frame_at(finite.loop_duration()),
            &finite.frames()[0]
        ));
    }

    #[test]
    fn preview_and_export_select_identical_composed_frames() {
        let resources = DecodeResources::new(1, 1 << 20);
        let animation = decode(
            &gif_with_delays(&[0, 7, 1, 13, 2], Some(gif::Repeat::Finite(2))),
            &resources,
        )
        .unwrap();
        // Preview samples a wall clock at an irregular 16.6 ms cadence; export steps frame
        // indices at 30 fps. Both go through `frame_at`; each must equal an independent
        // lookup over the normalized interval table.
        let by_intervals = |elapsed: Duration| {
            let end = animation.loop_duration() * 3;
            if elapsed >= end {
                return animation.frames().len() - 1;
            }
            let offset = Duration::from_nanos(
                u64::try_from(elapsed.as_nanos() % animation.loop_duration().as_nanos()).unwrap(),
            );
            animation
                .frames()
                .iter()
                .position(|frame| {
                    offset >= frame.presentation_time()
                        && offset < frame.presentation_time() + frame.duration()
                })
                .unwrap()
        };
        let horizon = animation.loop_duration() * 4;
        let mut preview = Duration::ZERO;
        while preview < horizon {
            let picked = animation.frame_at(preview);
            assert!(std::ptr::eq(
                picked,
                &animation.frames()[by_intervals(preview)]
            ));
            preview += Duration::from_micros(16_600);
        }
        let mut export_index = 0_u32;
        loop {
            let elapsed = Duration::from_nanos(u64::from(export_index) * 1_000_000_000 / 30);
            if elapsed >= horizon {
                break;
            }
            assert!(std::ptr::eq(
                animation.frame_at(elapsed),
                &animation.frames()[by_intervals(elapsed)]
            ));
            export_index += 1;
        }
    }

    #[test]
    fn accumulated_duration_over_the_cap_is_rejected_without_retaining_canvases() {
        // 140 frames at the 65.535 s GIF maximum exceed the 24 h loop bound.
        let resources = DecodeResources::new(1, 1 << 20);
        let encoded = gif_with_delays(&[u16::MAX; 140], None);
        let result = decode(&encoded, &resources);
        assert!(
            matches!(result, Err(Error::BudgetExceeded(_))),
            "{result:?}"
        );
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
        // 131 frames stay inside the cap and decode on the same resources afterwards.
        let ok = decode(&gif_with_delays(&[u16::MAX; 131], None), &resources).unwrap();
        assert!(ok.loop_duration() <= ascii_media::MAX_ANIMATION_DURATION);
        assert_eq!(ok.loops(), AnimationLoops::Finite(1));
    }
}

/// Malformed/oversized work is rejected, cancellation is honoured, and nothing leaks.
mod bounds_and_cancel {
    use super::*;

    fn decode_with(
        encoded: &[u8],
        resources: &DecodeResources,
        cancel: &CancellationToken,
    ) -> Result<ascii_media::Animation, Error> {
        decode_animation(
            &mut Cursor::new(encoded),
            &limits(resources.clone()),
            cancel,
        )
    }

    #[test]
    fn every_truncation_of_an_animation_fails_without_leaks_and_recovers() {
        let resources = DecodeResources::new(1, 1 << 20);
        let valid = partial_disposal_gif(Some(gif::Repeat::Finite(1)));
        for length in 0..valid.len() - 1 {
            let result = decode_with(&valid[..length], &resources, &CancellationToken::new());
            assert!(
                result.is_err(),
                "truncation at {length} produced a successful animation"
            );
            assert_eq!(resources.cpu_bytes_in_use(), 0, "length {length}");
            assert_eq!(resources.active_decodes(), 0);
        }
        let ok = decode_with(&valid, &resources, &CancellationToken::new()).unwrap();
        assert_eq!(ok.frames().len(), 4);
    }

    #[test]
    fn precancelled_jobs_never_admit_or_publish() {
        let resources = DecodeResources::new(1, 1 << 20);
        let cancel = CancellationToken::new();
        cancel.cancel();
        let valid = partial_disposal_gif(None);
        let result = decode_with(&valid, &resources, &cancel);
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
        assert!(decode_with(&valid, &resources, &CancellationToken::new()).is_ok());
    }

    #[test]
    fn out_of_canvas_rectangles_are_rejected_for_gif_and_apng() {
        let resources = DecodeResources::new(1, 1 << 20);
        // A 2x1 GIF whose second frame starts at x=2 (outside the logical screen).
        let palette = [0, 0, 0, 255, 0, 0];
        let mut encoded = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut encoded, 2, 1, &palette).unwrap();
            encoder
                .write_frame(&gif::Frame::from_indexed_pixels(2, 1, vec![1, 1], None))
                .unwrap();
            let mut frame = gif::Frame::from_indexed_pixels(1, 1, vec![1], None);
            frame.left = 2;
            encoder.write_frame(&frame).unwrap();
        }
        let result = decode_with(&encoded, &resources, &CancellationToken::new());
        assert!(result.is_err(), "{result:?}");
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }
}
