use std::io::{Cursor, Seek, SeekFrom};

use ascii_core::{Budget, BudgetKind, CancellationToken};
use ascii_media::{DecodeLimits, decode_image};
use image::ImageEncoder;

fn limits() -> DecodeLimits {
    DecodeLimits::new(
        Budget::new(1 << 20, 1 << 20, 1 << 20),
        1024,
        1024,
        1 << 20,
        1 << 20,
    )
}

fn png(width: u32, height: u32, color: image::ColorType, samples: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes)
        .write_image(samples, width, height, color.into())
        .unwrap();
    bytes
}

fn jpeg(width: u32, height: u32, samples: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 100)
        .encode(samples, width, height, image::ColorType::Rgb8.into())
        .unwrap();
    bytes
}

// The SOF advertises a large raster while the rights-cleared 2x1 JPEG entropy payload stays tiny.

fn jpeg_with_dimensions(bytes: &[u8], width: u16, height: u16) -> Vec<u8> {
    let mut patched = bytes.to_vec();
    let mut offset = 2;
    while offset < patched.len() {
        assert_eq!(patched[offset], 0xff);
        while offset < patched.len() && patched[offset] == 0xff {
            offset += 1;
        }
        let marker = *patched.get(offset).expect("JPEG marker must exist");
        offset += 1;
        if marker == 0xda || marker == 0xd9 {
            break;
        }
        if marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
            continue;
        }

        let length_end = offset.checked_add(2).expect("segment offset fits");
        let segment_length = usize::from(u16::from_be_bytes(
            patched
                .get(offset..length_end)
                .expect("JPEG segment length must exist")
                .try_into()
                .expect("JPEG segment length has two bytes"),
        ));
        let segment_end = offset
            .checked_add(segment_length)
            .expect("JPEG segment extent fits");
        assert!(segment_end <= patched.len());
        if marker == 0xc0 {
            let height_start = offset.checked_add(3).expect("SOF offset fits");
            let width_start = offset.checked_add(5).expect("SOF offset fits");
            patched[height_start..height_start + 2].copy_from_slice(&height.to_be_bytes());
            patched[width_start..width_start + 2].copy_from_slice(&width.to_be_bytes());
            return patched;
        }
        offset = segment_end;
    }
    panic!("baseline JPEG must contain a SOF0 marker");
}

fn decode(bytes: &[u8]) -> Result<ascii_media::DecodedFrame, ascii_core::Error> {
    decode_image(
        &mut Cursor::new(bytes),
        &limits(),
        &CancellationToken::new(),
    )
}

#[test]
fn png_rgb_rgba_grayscale_and_sixteen_bit_normalize() {
    let rgb = decode(&png(1, 1, image::ColorType::Rgb8, &[10, 20, 30])).unwrap();
    assert_eq!((rgb.width(), rgb.height(), rgb.row_stride()), (1, 1, 3));
    assert_eq!(rgb.pixels(), &[10, 20, 30]);

    let rgba = decode(&png(1, 1, image::ColorType::Rgba8, &[11, 22, 33, 44])).unwrap();
    assert_eq!(rgba.pixels(), &[11, 22, 33, 44]);
    assert_eq!(rgba.view().pixels(), rgba.pixels());

    let gray = decode(&png(1, 1, image::ColorType::L8, &[77])).unwrap();
    assert_eq!(gray.pixels(), &[77, 77, 77]);
    let gray16 = decode(&png(1, 1, image::ColorType::L16, &[0x34, 0x12])).unwrap();
    assert_eq!(gray16.pixels(), &[0x12, 0x12, 0x12]);
}

#[test]
fn baseline_jpeg_and_signature_not_suffix() {
    let bytes = jpeg(2, 1, &[255, 0, 0, 0, 255, 0]);
    let mut input = Cursor::new(bytes);
    let frame = decode_image(&mut input, &limits(), &CancellationToken::new()).unwrap();
    assert_eq!((frame.width(), frame.height()), (2, 1));
    assert_eq!(frame.pixels().len(), 6);
}

#[test]
fn current_position_and_encoded_extent_are_bounded() {
    let bytes = png(1, 1, image::ColorType::Rgb8, &[1, 2, 3]);
    let mut stream = Cursor::new([b"prefix".as_slice(), bytes.as_slice(), b"trailing"].concat());
    stream.seek(SeekFrom::Start(6)).unwrap();
    let frame = decode_image(&mut stream, &limits(), &CancellationToken::new()).unwrap();
    assert_eq!(frame.pixels(), &[1, 2, 3]);

    let mut bounded = limits();
    bounded.max_encoded_bytes = 8;
    let error =
        decode_image(&mut Cursor::new(bytes), &bounded, &CancellationToken::new()).unwrap_err();
    assert!(matches!(error, ascii_core::Error::BudgetExceeded(_)));
}

#[test]
fn malformed_unsupported_and_truncated_are_distinct() {
    assert!(matches!(
        decode(b"not an image"),
        Err(ascii_core::Error::Unsupported(_))
    ));
    assert!(matches!(
        decode(b"\x89PNG\r\n\x1a\n"),
        Err(ascii_core::Error::Malformed(_))
    ));
    let valid = png(1, 1, image::ColorType::Rgb8, &[10, 20, 30]);
    let mut chunk_offset = 8;
    let (idat_start, idat_length) = loop {
        let length = u32::from_be_bytes([
            valid[chunk_offset],
            valid[chunk_offset + 1],
            valid[chunk_offset + 2],
            valid[chunk_offset + 3],
        ]) as usize;
        let chunk_type = &valid[chunk_offset + 4..chunk_offset + 8];
        if chunk_type == b"IDAT" {
            break (chunk_offset + 8, length);
        }
        chunk_offset += 12 + length;
    };
    assert!(idat_length > 2);
    // Keep only the zlib header, omitting the required compressed image data.
    assert!(matches!(
        decode(&valid[..idat_start + 2]),
        Err(ascii_core::Error::Malformed(_))
    ));
}

#[test]
fn small_jpeg_with_large_dimensions_is_rejected_before_raster_allocation() {
    let bytes = jpeg_with_dimensions(
        &jpeg(2, 1, &[255, 0, 0, 0, 255, 0]),
        4096,
        4096,
    );
    assert!(bytes.len() < 1024);

    let mut decode_limits = limits();
    decode_limits.max_width = 8192;
    decode_limits.max_height = 8192;
    let error = decode_image(
        &mut Cursor::new(bytes),
        &decode_limits,
        &CancellationToken::new(),
    )
    .unwrap_err();
    assert_eq!(
        error,
        ascii_core::Error::BudgetExceeded(BudgetKind::RasterBytes)
    );
}

#[test]
fn cancellation_before_decode_and_view_borrows_owned_pixels() {
    let token = CancellationToken::new();
    token.cancel();
    assert!(matches!(
        decode_image(&mut Cursor::new(b"anything"), &limits(), &token),
        Err(ascii_core::Error::Cancelled)
    ));
    let frame = decode(&png(1, 1, image::ColorType::Rgb8, &[4, 5, 6])).unwrap();
    let view = frame.view();
    assert_eq!(view.pixels(), frame.pixels());
    drop(frame);
    // `view` remains lexically tied to frame and therefore cannot be used after its drop.
}
