use std::io::{self, Cursor, Read, Seek, SeekFrom};

use ascii_core::{Budget, CancellationToken, Error, MalformedReason, UnsupportedReason};
use ascii_media::{DecodeLimits, DecodeResources, decode_image, image_capabilities};
use sha2::{Digest, Sha256};

const WEBP_STILL_SETTINGS: &str = "pillow=12.2.0;libwebp=1.6.0;size=3x2;rgb=255,0,0|0,255,0|0,0,255|255,255,255|64,128,192|12,34,56;rgba=255,0,0,0|0,255,0,64|0,0,255,128|255,255,255,192|64,128,192,255|12,34,56,100;lossy=quality75,method6;lossless=quality100,method6;lossy_alpha=exact;animation=2frames,100ms,loop0";
const WEBP_LOSSY_RGB_HEX: &str = concat!(
    "5249464652000000574542505650382046000000b001009d012a030002000200",
    "3425a80274010efe02ec00fede3fbbb403cf6a53533d23944ac7ff26dfa6afc9",
    "dfc9bffff20cff9abe9abf277f26ffaa976b48591b180b640000",
);
const WEBP_LOSSLESS_RGB_HEX: &str = concat!(
    "524946462e000000574542505650384c210000002f024000001008105a943ab7",
    "2110200488f23f452040c892ef4cff8319e0bf520100",
);
const WEBP_LOSSY_RGBA_HEX: &str = concat!(
    "524946467400000057454250565038580a00000010000000020000010000414c",
    "50480700000000004080c0ff64005650382046000000d001009d012a03000200",
    "02003425a80274010efe038e0000fede3fbbb403cf6a53533d23944ac7ff43cc",
    "a67e7ffc9bffff380fff80a6c7cfff937fe2bdeeb7e4e6f474abdc00",
);
const WEBP_LOSSLESS_RGBA_HEX: &str = concat!(
    "5249464638000000574542505650384c2b0000002f024000101008105a943ab7",
    "2110200488f23f452040c892ef0c41004968c10c32da6607c320dc7fd5d50000",
);
const WEBP_ANIMATED_HEX: &str = concat!(
    "524946468200000057454250565038580a00000012000000020000010000414e",
    "494d06000000000000000000414e4d4626000000000000000000020000010000",
    "640000025650384c0e0000002f02400000b98ce87f20e63f2202414e4d462800",
    "0000000000000000020000010000640000025650384c0f0000002f0240001000",
    "08c2ffb689e87f015300",
);

fn limits() -> DecodeLimits {
    DecodeLimits::new(
        Budget::new(1 << 20, 1 << 20, 1 << 20),
        DecodeResources::new(1, 1 << 20),
        16,
        16,
        1 << 20,
        1 << 20,
    )
}

fn bytes_from_hex(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0);
    hex.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(core::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn checked_fixture(name: &str, hex: &str, expected_sha256: &str) -> Vec<u8> {
    let bytes = bytes_from_hex(hex);
    let digest = format!("{:x}", Sha256::digest(&bytes));
    println!("WebP fixture {name} sha256={digest}");
    assert_eq!(digest, expected_sha256, "{name} fixture bytes changed");
    bytes
}

fn decode(bytes: &[u8]) -> Result<ascii_media::DecodedFrame, Error> {
    let limits = limits();
    let result = decode_image(&mut Cursor::new(bytes), &limits, &CancellationToken::new());
    assert_eq!(limits.resources.active_decodes(), 0);
    if result.is_err() {
        assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
    }
    result
}

fn append_chunk(bytes: &mut Vec<u8>, fourcc: &[u8; 4], data: &[u8]) {
    bytes.extend_from_slice(fourcc);
    bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
    bytes.extend_from_slice(data);
    if data.len() & 1 != 0 {
        bytes.push(0);
    }
}

fn animated_lossy_alpha_fixture(flags: u8) -> Vec<u8> {
    let mut frame = [0_u8; 16].to_vec();
    frame[6] = 2; // Frame size 3x2, stored as dimension minus one.
    frame[9] = 1;
    frame[15] = flags;
    // Reuse the intact ALPH and VP8 chunks of the generated extended still fixture.
    frame.extend_from_slice(&bytes_from_hex(WEBP_LOSSY_RGBA_HEX)[30..]);
    webp_with_chunks(&[
        (b"VP8X", b"\x12\0\0\0\x02\0\0\x01\0\0"),
        (b"ANIM", &[0; 6]),
        (b"ANMF", &frame),
    ])
}

fn webp_with_chunks(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut bytes = b"RIFF\0\0\0\0WEBP".to_vec();
    for (fourcc, data) in chunks {
        append_chunk(&mut bytes, fourcc, data);
    }
    let riff_size = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&riff_size.to_le_bytes());
    bytes
}

fn assert_malformed_webp_chunks(chunks: &[(&[u8; 4], &[u8])]) {
    assert!(matches!(
        decode(&webp_with_chunks(chunks)),
        Err(Error::Malformed(MalformedReason::InvalidEncodedData))
    ));
}

#[test]
fn empty_animation_chunk_is_malformed() {
    let vp8x = *b"\x02\0\0\0\0\0\0\0\0\0";
    assert_malformed_webp_chunks(&[(b"VP8X", &vp8x), (b"ANIM", &[])]);
}

#[test]
fn short_animation_chunk_is_malformed() {
    let vp8x = *b"\x02\0\0\0\0\0\0\0\0\0";
    assert_malformed_webp_chunks(&[(b"VP8X", &vp8x), (b"ANIM", &[0; 5])]);
}

#[test]
fn animation_frame_before_animation_control_is_malformed() {
    let vp8x = *b"\x02\0\0\0\0\0\0\0\0\0";
    assert_malformed_webp_chunks(&[(b"VP8X", &vp8x), (b"ANMF", &[0; 24]), (b"ANIM", &[0; 6])]);
}

#[test]
fn short_animation_frame_chunk_is_malformed() {
    let vp8x = *b"\x02\0\0\0\0\0\0\0\0\0";
    assert_malformed_webp_chunks(&[(b"VP8X", &vp8x), (b"ANIM", &[0; 6]), (b"ANMF", &[0; 16])]);
}

#[test]
fn malformed_webp_container_is_rejected() {
    assert!(matches!(
        decode(b"RIFF\0\0\0\0WEBP"),
        Err(Error::Malformed(MalformedReason::InvalidEncodedData))
    ));
}

#[test]
fn empty_size_consistent_webp_container_is_malformed() {
    let fixture = b"RIFF\x04\0\0\0WEBP";
    assert!(matches!(
        decode(fixture),
        Err(Error::Malformed(MalformedReason::InvalidEncodedData))
    ));
}

#[test]
fn still_webp_requires_one_image_chunk_with_a_complete_header() {
    let lossy = bytes_from_hex(WEBP_LOSSY_RGB_HEX);
    let lossy_payload = &lossy[20..];
    assert_malformed_webp_chunks(&[(b"JUNK", &[0])]);
    assert_malformed_webp_chunks(&[(b"VP8X", &[0; 10])]);
    assert_malformed_webp_chunks(&[(b"VP8 ", &lossy_payload[..10])]);
    assert_malformed_webp_chunks(&[(b"VP8L", &[0x2f, 0, 0, 0, 0])]);
    assert_malformed_webp_chunks(&[(b"VP8L", &[0x2f, 0, 0, 0, 0x20, 0])]);
    assert_malformed_webp_chunks(&[(b"VP8 ", lossy_payload), (b"VP8 ", lossy_payload)]);

    let mut overlong_partition = lossy_payload.to_vec();
    overlong_partition[..3].copy_from_slice(&[0xf0, 0xff, 0xff]);
    assert_malformed_webp_chunks(&[(b"VP8 ", &overlong_partition)]);
    assert!(matches!(
        decode(&lossy[..lossy.len() - 1]),
        Err(Error::Malformed(MalformedReason::InvalidEncodedData))
    ));
}

#[test]
fn extended_still_webp_canvas_must_match_image_dimensions() {
    let canvas = *b"\0\0\0\0\x02\0\0\x01\0\0"; // 3x2
    for (fourcc, fixture) in [
        (b"VP8 ", WEBP_LOSSY_RGB_HEX),
        (b"VP8L", WEBP_LOSSLESS_RGB_HEX),
    ] {
        let image = bytes_from_hex(fixture);
        let size = u32::from_le_bytes(image[16..20].try_into().unwrap()) as usize;
        let payload = &image[20..20 + size];
        let matching = webp_with_chunks(&[(b"VP8X", &canvas), (fourcc, payload)]);
        assert!(matches!(
            decode(&matching),
            Err(Error::Unsupported(UnsupportedReason::StillWebp))
        ));
        for byte in [4, 7] {
            let mut mismatch = canvas;
            mismatch[byte] += 1;
            assert_malformed_webp_chunks(&[(b"VP8X", &mismatch), (fourcc, payload)]);
        }
    }
}

#[test]
fn still_webp_alpha_must_precede_the_lossy_image_chunk() {
    let lossy = bytes_from_hex(WEBP_LOSSY_RGB_HEX);
    let payload = &lossy[20..];
    let vp8x = b"\x10\0\0\0\x02\0\0\x01\0\0";
    assert_malformed_webp_chunks(&[(b"VP8X", vp8x), (b"VP8 ", payload), (b"ALPH", &[0, 1])]);
    assert_malformed_webp_chunks(&[(b"VP8X", vp8x), (b"ALPH", &[0]), (b"VP8 ", payload)]);
}

#[test]
fn still_webp_variants_report_disabled_instead_of_publishing_pixels() {
    let settings_digest = format!("{:x}", Sha256::digest(WEBP_STILL_SETTINGS.as_bytes()));
    println!("WebP fixture settings_sha256={settings_digest} settings={WEBP_STILL_SETTINGS}");
    assert_eq!(
        settings_digest,
        "5a96886b8f939d20359a0cf06da1b79385170b048c1274427839ff029d4c9999"
    );
    for (name, hex, digest) in [
        (
            "lossy_rgb",
            WEBP_LOSSY_RGB_HEX,
            "6572694ee1d61d75c576ac2a06814aad5d22bc764dbad28dbf80cf9d4c52a14e",
        ),
        (
            "lossless_rgb",
            WEBP_LOSSLESS_RGB_HEX,
            "c5328c391d6e687347f7700507725d74544f36dadadf4042dcb2bb2d2133bda2",
        ),
        (
            "lossy_rgba",
            WEBP_LOSSY_RGBA_HEX,
            "531d0a9bd04a054844397ec748604127c91e45545a8f32aff13331a9591e75e3",
        ),
        (
            "lossless_rgba",
            WEBP_LOSSLESS_RGBA_HEX,
            "7e0d46bb4497d2c65804e12947b5fb2ac0d621108979fccd14bc8ce91d4e52c9",
        ),
    ] {
        let error = decode(&checked_fixture(name, hex, digest)).unwrap_err();
        assert_eq!(error, Error::Unsupported(UnsupportedReason::StillWebp));
        assert_eq!(
            error.to_string(),
            "still WebP decoding is disabled in this build; provide PNG or JPEG input"
        );
    }
    assert!(matches!(
        decode(b"unrecognized image"),
        Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat))
    ));
}

#[test]
fn animated_webp_cannot_include_a_top_level_still_image() {
    let vp8x = *b"\x02\0\0\0\0\0\0\0\0\0";
    assert_malformed_webp_chunks(&[(b"VP8X", &vp8x), (b"ANIM", &[0; 6]), (b"VP8 ", &[0])]);
}

#[test]
fn nonzero_odd_riff_chunk_padding_is_rejected() {
    let fixture = b"RIFF\x0e\0\0\0WEBPJUNK\x01\0\0\0\0\x01";
    assert!(matches!(
        decode(fixture),
        Err(Error::Malformed(MalformedReason::InvalidEncodedData))
    ));
}

fn png_fixture(animated: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    if animated {
        encoder.set_animated(2, 0).unwrap();
    }
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[10, 20, 30]).unwrap();
    if animated {
        writer.write_image_data(&[30, 20, 10]).unwrap();
    }
    writer.finish().unwrap();
    bytes
}

#[test]
fn apng_does_not_enter_the_static_decode_path() {
    assert!(matches!(
        decode(&png_fixture(true)),
        Err(Error::Unsupported(UnsupportedReason::AnimatedImage))
    ));
}

#[test]
fn cancelled_webp_snapshot_releases_resources_for_a_subsequent_decode() {
    struct CancelOnSnapshotRead<'a> {
        bytes: Cursor<&'a [u8]>,
        cancel: &'a CancellationToken,
        resources: &'a DecodeResources,
    }

    impl Read for CancelOnSnapshotRead<'_> {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            let count = self.bytes.read(output)?;
            if self.resources.cpu_bytes_in_use() != 0 {
                self.cancel.cancel();
            }
            Ok(count)
        }
    }

    impl Seek for CancelOnSnapshotRead<'_> {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.bytes.seek(position)
        }
    }

    let bytes = bytes_from_hex(WEBP_LOSSY_RGB_HEX);
    let limits = limits();
    let cancel = CancellationToken::new();
    let mut input = CancelOnSnapshotRead {
        bytes: Cursor::new(&bytes),
        cancel: &cancel,
        resources: &limits.resources,
    };
    assert!(matches!(
        decode_image(&mut input, &limits, &cancel),
        Err(Error::Cancelled)
    ));
    assert_eq!(limits.resources.active_decodes(), 0);
    assert_eq!(limits.resources.cpu_bytes_in_use(), 0);

    let recovered = decode_image(
        &mut Cursor::new(png_fixture(false)),
        &limits,
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(recovered.pixels(), &[10, 20, 30]);
    drop(recovered);
    assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
}

#[test]
fn animated_webp_is_identified_without_publishing_a_static_frame() {
    let bytes = checked_fixture(
        "animated_two_frame",
        WEBP_ANIMATED_HEX,
        "441f56c14aa8f83a84bf7f57c6624834b22de219cc6f18b363c8590e24de5280",
    );
    assert!(matches!(
        decode(&bytes),
        Err(Error::Unsupported(UnsupportedReason::AnimatedImage))
    ));
}

#[test]
fn animated_lossy_alpha_frame_is_classified_as_animated() {
    assert!(matches!(
        decode(&animated_lossy_alpha_fixture(0)),
        Err(Error::Unsupported(UnsupportedReason::AnimatedImage))
    ));
}

#[test]
fn reserved_animation_frame_flags_are_ignored() {
    for bit in [0x04, 0x08, 0x10, 0x20, 0x40, 0x80] {
        assert!(matches!(
            decode(&animated_lossy_alpha_fixture(bit)),
            Err(Error::Unsupported(UnsupportedReason::AnimatedImage))
        ));
    }
}

#[test]
fn animated_webp_frame_geometry_must_fit_canvas_and_match_bitstream() {
    let fixture = animated_lossy_alpha_fixture(0);
    // ANMF starts after the RIFF, VP8X, and ANIM headers and payloads.
    let frame = 12 + 18 + 14 + 8;
    for (offset, value) in [
        (0, 1),    // x = 2; frame extends beyond the 3-pixel canvas.
        (3, 1),    // y = 2; frame extends beyond the 2-pixel canvas.
        (6, 1),    // Advertise width 2 while the VP8 header says 3.
        (9, 0),    // Advertise height 1 while the VP8 header says 2.
        (2, 0xff), // Large x coordinate must not wrap into the canvas.
        (8, 0xff), // Large frame width must not wrap.
    ] {
        let mut invalid = fixture.clone();
        invalid[frame + offset] = value;
        assert!(matches!(
            decode(&invalid),
            Err(Error::Malformed(MalformedReason::InvalidEncodedData))
        ));
    }
}

#[test]
fn extended_webp_reserved_header_bits_are_ignored() {
    let fixture = animated_lossy_alpha_fixture(0);
    for (offset, value) in [(0, 0x80), (0, 0x40), (0, 0x01), (1, 1), (2, 1), (3, 1)] {
        let mut invalid = fixture.clone();
        invalid[20 + offset] |= value;
        assert!(matches!(
            decode(&invalid),
            Err(Error::Unsupported(UnsupportedReason::AnimatedImage))
        ));
    }
    let lossy = bytes_from_hex(WEBP_LOSSY_RGB_HEX);
    let canvas = *b"\0\0\0\0\x02\0\0\x01\0\0";
    for (offset, value) in [(0, 0x80), (0, 0x40), (0, 0x01), (1, 1), (2, 1), (3, 1)] {
        let mut invalid = canvas;
        invalid[offset] |= value;
        assert!(matches!(
            decode(&webp_with_chunks(&[
                (b"VP8X", &invalid),
                (b"VP8 ", &lossy[20..])
            ])),
            Err(Error::Unsupported(UnsupportedReason::StillWebp))
        ));
    }
}

#[test]
fn animated_webp_canvas_pixel_product_is_bounded_by_format() {
    for (width, height, valid) in [
        (65_535_u32, 65_537_u32, true), // Exactly u32::MAX pixels.
        (65_536, 65_536, false),
        (16_777_216, 16_777_216, false),
    ] {
        let mut input = animated_lossy_alpha_fixture(0);
        input[24..27].copy_from_slice(&(width - 1).to_le_bytes()[..3]);
        input[27..30].copy_from_slice(&(height - 1).to_le_bytes()[..3]);
        let result = decode(&input);
        if valid {
            assert!(matches!(
                result,
                Err(Error::Unsupported(UnsupportedReason::AnimatedImage))
            ));
        } else {
            assert!(matches!(
                result,
                Err(Error::Malformed(MalformedReason::InvalidEncodedData))
            ));
        }
    }
}

#[test]
fn reports_only_variants_implemented_by_this_build() {
    let capabilities = image_capabilities();

    assert!(capabilities.png.still);
    assert!(capabilities.png.animated);
    assert!(capabilities.png.apng_8bit);
    assert!(capabilities.png.apng_16bit);
    assert!(capabilities.png.apng_separate_default_image);
    assert!(capabilities.jpeg.baseline);
    assert!(!capabilities.gif.still);
    assert!(capabilities.gif.animated);
    assert!(capabilities.jpeg.progressive);
    assert!(!capabilities.webp.lossy);
    assert!(!capabilities.webp.lossless);
    assert!(!capabilities.webp.alpha);
    assert!(!capabilities.webp.animated);
}
