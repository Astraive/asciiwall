//! Real GIF/APNG encode, mux and reopen round trips (VID-013).
//!
//! Fixtures are generated in-test from fixed formulas (no external files): `pattern(seed)` draws
//! 4-color stripes, `gradient(seed)` draws a > 256-color ramp. Each export is reopened with the
//! `gif`/`png` crate decoders through the probes and with this crate's own animation importer.

use std::io::Cursor;
use std::time::Duration;

use ascii_core::{Budget, CancellationToken};
use ascii_media::{
    AnimatedProbeError, ApngFrameEncoder, ApngMuxer, DecodeLimits, DecodeResources, EncodeFrame,
    ExportFrameRate, FrameEncoder, GifFrameEncoder, GifMuxer, ProbeLimits, ReceiveOutcome,
    SendOutcome, VideoContainer, VideoEncodeCapabilityError, VideoEncodeMode, VideoExportAudio,
    VideoPixelFormat, VideoStreamCodec, decode_animation, probe_apng, probe_gif,
    video_encoder_capabilities,
};
use sha2::{Digest, Sha256};

const WIDTH: u32 = 24;
const HEIGHT: u32 = 10;
const LIMITS: ProbeLimits = ProbeLimits {
    max_frames: 1_000,
    max_canvas_bytes: 1 << 24,
};

fn pattern(seed: u32) -> Vec<u8> {
    let colors = [[0, 0, 0], [255, 255, 255], [40, 200, 90], [200, 30, 30]];
    (0..WIDTH * HEIGHT)
        .flat_map(|index| colors[((index / 3 + seed) % 4) as usize])
        .collect()
}

fn gradient(seed: u32) -> Vec<u8> {
    (0..WIDTH * HEIGHT)
        .flat_map(|index| {
            let (x, y) = (index % WIDTH, index / WIDTH);
            [
                (x * 10 + seed) as u8,
                (y * 25 + seed * 3) as u8,
                ((x * y + seed) * 7) as u8,
            ]
        })
        .collect()
}

fn frame(pts: u64, data: Vec<u8>) -> EncodeFrame {
    EncodeFrame {
        pts,
        duration: 1,
        width: WIDTH,
        height: HEIGHT,
        format: VideoPixelFormat::Rgb8,
        data,
    }
}

/// Encodes `frames` and returns (container bytes, per-frame reconstruction digests).
fn encode<E: FrameEncoder>(
    mut encoder: E,
    frames: &[Vec<u8>],
    mut write: impl FnMut(&ascii_media::EncodedPacket),
) -> Vec<[u8; 32]> {
    let mut reconstructions = Vec::new();
    let mut drain = |encoder: &mut E, reconstructions: &mut Vec<[u8; 32]>| {
        while let ReceiveOutcome::Packet(packet) = encoder.receive_packet().unwrap() {
            reconstructions.push(packet.reconstruction_sha256.unwrap());
            write(&packet);
        }
    };
    for (pts, data) in frames.iter().enumerate() {
        let mut pending = Some(frame(pts as u64, data.clone()));
        while let Some(offered) = pending.take() {
            if let SendOutcome::Full(returned) = encoder.send_frame(offered).unwrap() {
                drain(&mut encoder, &mut reconstructions);
                pending = Some(returned);
            }
        }
        drain(&mut encoder, &mut reconstructions);
    }
    encoder.finish_input().unwrap();
    drain(&mut encoder, &mut reconstructions);
    assert_eq!(encoder.receive_packet().unwrap(), ReceiveOutcome::Finished);
    reconstructions
}

fn gif_bytes(frames: &[Vec<u8>], rate: ExportFrameRate) -> (Vec<u8>, Vec<[u8; 32]>) {
    let mut muxer = GifMuxer::new(Vec::new(), WIDTH, HEIGHT, frames.len() as u64).unwrap();
    let encoder = GifFrameEncoder::new(WIDTH, HEIGHT, rate)
        .unwrap()
        .with_queue_capacity(1);
    let digests = encode(encoder, frames, |packet| {
        muxer.write_packet(packet).unwrap()
    });
    muxer.finish().unwrap();
    (std::mem::take(muxer.get_mut()), digests)
}

fn apng_bytes(frames: &[Vec<u8>], rate: ExportFrameRate) -> (Vec<u8>, Vec<[u8; 32]>) {
    let mut muxer = ApngMuxer::new(Vec::new(), WIDTH, HEIGHT, frames.len() as u64, rate).unwrap();
    let encoder = ApngFrameEncoder::new(WIDTH, HEIGHT, rate).unwrap();
    let digests = encode(encoder, frames, |packet| {
        muxer.write_packet(packet).unwrap()
    });
    muxer.finish().unwrap();
    (std::mem::take(muxer.get_mut()), digests)
}

fn importer_frames(bytes: &[u8]) -> Vec<(Vec<u8>, Duration)> {
    importer_frames_sized(bytes, WIDTH, HEIGHT)
}

fn importer_frames_sized(bytes: &[u8], width: u32, height: u32) -> Vec<(Vec<u8>, Duration)> {
    let limits = DecodeLimits::new(
        Budget::new(1 << 24, 1 << 24, 1 << 24),
        DecodeResources::new(4, 1 << 26),
        256,
        256,
        1 << 24,
        1 << 24,
    );
    let animation =
        decode_animation(&mut Cursor::new(bytes), &limits, &CancellationToken::new()).unwrap();
    animation
        .frames()
        .iter()
        .map(|frame| {
            let image = frame.image();
            assert_eq!((image.width(), image.height()), (width, height));
            let rgb = image
                .pixels()
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
                .collect();
            (rgb, frame.duration())
        })
        .collect()
}

#[test]
fn shipped_capabilities_are_exactly_gif_and_apng() {
    let capabilities = video_encoder_capabilities();
    let lines = capabilities.doctor_lines();
    assert_eq!(
        lines,
        vec![
            "encode: gif gif-lzw rgb8 profile<=0 alpha=false lossless=false",
            "encode: apng png-deflate rgb8 profile<=0 alpha=false lossless=true",
        ]
    );
    let mode = |container, codec| VideoEncodeMode {
        container,
        codec,
        pixel_format: VideoPixelFormat::Rgb8,
        profile: 0,
        alpha: false,
        lossless: false,
        audio: VideoExportAudio::Off,
    };
    let gif = mode(VideoContainer::Gif, VideoStreamCodec::GifLzw);
    let apng = mode(VideoContainer::Apng, VideoStreamCodec::PngDeflate);
    assert_eq!(capabilities.check(&gif), Ok(()));
    assert_eq!(
        capabilities.check(&VideoEncodeMode {
            lossless: true,
            ..apng
        }),
        Ok(())
    );
    assert_eq!(
        capabilities.check(&mode(VideoContainer::Mp4, VideoStreamCodec::H264)),
        Err(VideoEncodeCapabilityError::ContainerUnsupported(
            VideoContainer::Mp4
        ))
    );
    assert_eq!(
        capabilities.check(&mode(VideoContainer::Gif, VideoStreamCodec::Av1)),
        Err(VideoEncodeCapabilityError::CodecUnsupported {
            container: VideoContainer::Gif,
            codec: VideoStreamCodec::Av1
        })
    );
    assert_eq!(
        capabilities.check(&VideoEncodeMode {
            pixel_format: VideoPixelFormat::Yuv420P8,
            ..gif
        }),
        Err(VideoEncodeCapabilityError::PixelFormatUnsupported(
            VideoPixelFormat::Yuv420P8
        ))
    );
    assert_eq!(
        capabilities.check(&VideoEncodeMode { profile: 1, ..gif }),
        Err(VideoEncodeCapabilityError::ProfileUnsupported(1))
    );
    assert_eq!(
        capabilities.check(&VideoEncodeMode {
            alpha: true,
            ..apng
        }),
        Err(VideoEncodeCapabilityError::AlphaUnsupported)
    );
    assert_eq!(
        capabilities.check(&VideoEncodeMode {
            lossless: true,
            ..gif
        }),
        Err(VideoEncodeCapabilityError::LosslessUnsupported)
    );
    for audio in [
        VideoExportAudio::Retain,
        VideoExportAudio::Reencode,
        VideoExportAudio::Drop,
    ] {
        assert_eq!(
            capabilities.check(&VideoEncodeMode { audio, ..gif }),
            Err(VideoEncodeCapabilityError::AudioModeUnsupported(audio))
        );
    }
}

#[test]
fn frame_rate_limits_are_enforced_per_container() {
    let capabilities = video_encoder_capabilities();
    for (container, numerator, denominator, ok) in [
        (VideoContainer::Gif, 30_000, 1001, true),
        (VideoContainer::Gif, 50, 1, true),
        (VideoContainer::Gif, 60, 1, false),
        (VideoContainer::Gif, 1, 700, false),
        (VideoContainer::Apng, 60_000, 1001, true),
        (VideoContainer::Apng, 240, 1, true),
        (VideoContainer::Apng, 100_000, 3333, false),
    ] {
        let result = capabilities.check_frame_rate(container, numerator, denominator);
        assert_eq!(
            result.is_ok(),
            ok,
            "{container:?} {numerator}/{denominator}"
        );
        if !ok {
            assert!(matches!(
                result,
                Err(VideoEncodeCapabilityError::FrameRateUnsupported { .. })
            ));
        }
    }
    assert_eq!(
        capabilities.check_frame_rate(VideoContainer::WebM, 30, 1),
        Err(VideoEncodeCapabilityError::ContainerUnsupported(
            VideoContainer::WebM
        ))
    );
}

#[test]
fn gif_timeline_rounds_cumulatively_without_drift() {
    let rate = ExportFrameRate::new(30_000, 1001).unwrap();
    let delays: Vec<u16> = (0..30).map(|i| rate.gif_delay_cs(i).unwrap()).collect();
    assert!(delays.iter().all(|delay| *delay == 3 || *delay == 4));
    // 30 frames at 30000/1001 fps last 1.001 s: 100.1 cs rounds to 100 cs.
    assert_eq!(
        delays.iter().map(|delay| u32::from(*delay)).sum::<u32>(),
        100
    );
    assert_eq!(rate.gif_start_cs(30_000), 100_100);
    assert_eq!(rate.time_base().numerator, 1001);
    assert_eq!(rate.time_base().denominator, 30_000);
}

#[test]
fn gif_round_trips_exact_colors_and_timeline_through_two_decoders() {
    let rate = ExportFrameRate::new(30_000, 1001).unwrap();
    let frames: Vec<Vec<u8>> = (0..7).map(pattern).collect();
    let (bytes, reconstructions) = gif_bytes(&frames, rate);
    let probe = probe_gif(
        Cursor::new(&bytes),
        rate,
        &LIMITS,
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        (probe.width, probe.height, probe.frame_count),
        (WIDTH, HEIGHT, 7)
    );
    assert!(probe.loops_forever && probe.timeline_exact);
    assert_eq!(probe.frame_rgb_sha256, reconstructions);
    for (decoded, source) in probe.frame_rgb_sha256.iter().zip(&frames) {
        assert_eq!(
            *decoded,
            <[u8; 32]>::from(Sha256::digest(source)),
            "lossless"
        );
    }
    let imported = importer_frames(&bytes);
    assert_eq!(imported.len(), 7);
    for (index, (rgb, duration)) in imported.iter().enumerate() {
        assert_eq!(rgb, &frames[index]);
        let delay = rate.gif_delay_cs(index as u64).unwrap();
        assert_eq!(*duration, Duration::from_millis(u64::from(delay) * 10));
    }
    // A different expected rate is reported as an inexact timeline, not silently accepted.
    let other = ExportFrameRate::new(25, 1).unwrap();
    let mismatched = probe_gif(
        Cursor::new(&bytes),
        other,
        &LIMITS,
        &CancellationToken::new(),
    )
    .unwrap();
    assert!(!mismatched.timeline_exact);
}

#[test]
fn gif_quantizes_busy_frames_deterministically_and_decoders_agree() {
    let rate = ExportFrameRate::new(12, 1).unwrap();
    let frames: Vec<Vec<u8>> = (0..3).map(gradient).collect();
    let (first, reconstructions) = gif_bytes(&frames, rate);
    let (second, _) = gif_bytes(&frames, rate);
    assert_eq!(first, second, "same frames give byte-identical GIFs");
    let probe = probe_gif(
        Cursor::new(&first),
        rate,
        &LIMITS,
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(probe.frame_rgb_sha256, reconstructions);
    for (index, (rgb, _)) in importer_frames(&first).iter().enumerate() {
        assert_eq!(
            <[u8; 32]>::from(Sha256::digest(rgb)),
            reconstructions[index]
        );
        let max_error = rgb
            .iter()
            .zip(&frames[index])
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(max_error <= 48, "median cut error {max_error}");
    }
}

/// Multi-sub-block LZW streams across sizes and palette sizes; regression for exports the
/// importer used to reject with a spurious "end code not found" from gif 0.14.
#[test]
fn gif_exports_of_many_sizes_reopen_through_probe_and_importer() {
    let rate = ExportFrameRate::new(12, 1).unwrap();
    for (width, height) in [(32_u32, 36_u32), (64, 64), (97, 41), (200, 120)] {
        for colors in [2_u32, 4, 100, 300, 5_000] {
            let frames: Vec<Vec<u8>> = (0..3)
                .map(|seed| {
                    (0..width * height)
                        .flat_map(|index| {
                            let color = (index * 7 + seed) % colors;
                            [
                                (color % 256) as u8,
                                (color / 256 * 40) as u8,
                                (color * 3) as u8,
                            ]
                        })
                        .collect()
                })
                .collect();
            let mut muxer = GifMuxer::new(Vec::new(), width, height, 3).unwrap();
            let encoder = GifFrameEncoder::new(width, height, rate).unwrap();
            let sized = |pts: u64, data: Vec<u8>| EncodeFrame {
                pts,
                duration: 1,
                width,
                height,
                format: VideoPixelFormat::Rgb8,
                data,
            };
            let mut encoder = encoder;
            let mut reconstructions = Vec::new();
            for (pts, data) in frames.iter().enumerate() {
                assert!(matches!(
                    encoder.send_frame(sized(pts as u64, data.clone())).unwrap(),
                    SendOutcome::Accepted
                ));
                while let ReceiveOutcome::Packet(packet) = encoder.receive_packet().unwrap() {
                    reconstructions.push(packet.reconstruction_sha256.unwrap());
                    muxer.write_packet(&packet).unwrap();
                }
            }
            muxer.finish().unwrap();
            let bytes = std::mem::take(muxer.get_mut());
            let probe = probe_gif(
                Cursor::new(&bytes),
                rate,
                &LIMITS,
                &CancellationToken::new(),
            )
            .unwrap_or_else(|error| panic!("{width}x{height}/{colors}: {error}"));
            assert_eq!(probe.frame_rgb_sha256, reconstructions);
            let imported = importer_frames_sized(&bytes, width, height);
            assert_eq!(imported.len(), 3);
            for (index, (rgb, _)) in imported.iter().enumerate() {
                assert_eq!(
                    <[u8; 32]>::from(Sha256::digest(rgb)),
                    reconstructions[index],
                    "{width}x{height}/{colors} frame {index}"
                );
                if colors <= 256 {
                    assert_eq!(rgb, &frames[index], "exact palette is lossless");
                }
            }
            // A stream cut inside the last frame's LZW data is still refused.
            let limits = DecodeLimits::new(
                Budget::new(1 << 24, 1 << 24, 1 << 24),
                DecodeResources::new(4, 1 << 26),
                256,
                256,
                1 << 24,
                1 << 24,
            );
            let cut = &bytes[..bytes.len() - 6];
            assert!(
                decode_animation(&mut Cursor::new(cut), &limits, &CancellationToken::new())
                    .is_err(),
                "{width}x{height}/{colors}: truncated GIF imported"
            );
        }
    }
}

#[test]
fn apng_is_lossless_with_exact_rational_delays() {
    let rate = ExportFrameRate::new(60_000, 2002).unwrap();
    let frames: Vec<Vec<u8>> = (0..5).map(gradient).collect();
    let (bytes, reconstructions) = apng_bytes(&frames, rate);
    let (again, _) = apng_bytes(&frames, rate);
    assert_eq!(bytes, again, "same frames give byte-identical APNGs");
    let probe = probe_apng(
        Cursor::new(&bytes),
        rate,
        &LIMITS,
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        (probe.width, probe.height, probe.frame_count),
        (WIDTH, HEIGHT, 5)
    );
    assert!(probe.loops_forever && probe.timeline_exact);
    assert_eq!(probe.frame_rgb_sha256, reconstructions);
    let imported = importer_frames(&bytes);
    assert_eq!(imported.len(), 5);
    for (index, (rgb, duration)) in imported.iter().enumerate() {
        assert_eq!(rgb, &frames[index], "lossless frame {index}");
        // The importer keeps millisecond precision; the stored fraction is exactly 1001/30000 s.
        let exact = Duration::from_nanos(1_001_000_000 / 30);
        assert!(
            exact.abs_diff(*duration) < Duration::from_millis(1),
            "{duration:?}"
        );
    }
}

#[test]
fn probes_reject_damaged_and_oversized_exports() {
    let rate = ExportFrameRate::new(10, 1).unwrap();
    let frames: Vec<Vec<u8>> = (0..3).map(pattern).collect();
    let cancel = CancellationToken::new();
    let (apng, _) = apng_bytes(&frames, rate);
    let truncated = &apng[..apng.len() - 20];
    assert!(matches!(
        probe_apng(Cursor::new(truncated), rate, &LIMITS, &cancel),
        Err(AnimatedProbeError::Decode(_))
    ));
    let mut corrupt = apng.clone();
    let middle = corrupt.len() / 2;
    corrupt[middle] ^= 0xFF;
    assert!(probe_apng(Cursor::new(&corrupt), rate, &LIMITS, &cancel).is_err());
    let small = ProbeLimits {
        max_frames: 2,
        ..LIMITS
    };
    assert_eq!(
        probe_apng(Cursor::new(&apng), rate, &small, &cancel),
        Err(AnimatedProbeError::Limit("frame count"))
    );
    let (gif, _) = gif_bytes(&frames, rate);
    assert_eq!(
        probe_gif(Cursor::new(&gif), rate, &small, &cancel),
        Err(AnimatedProbeError::Limit("frame count"))
    );
    assert!(probe_gif(Cursor::new(&gif[..gif.len() / 2]), rate, &LIMITS, &cancel).is_err());
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(
        probe_gif(Cursor::new(&gif), rate, &LIMITS, &cancelled),
        Err(AnimatedProbeError::Cancelled)
    );
}

#[test]
fn encoders_apply_backpressure_and_validate_input() {
    let rate = ExportFrameRate::new(10, 1).unwrap();
    let mut encoder = GifFrameEncoder::new(WIDTH, HEIGHT, rate)
        .unwrap()
        .with_queue_capacity(1);
    assert_eq!(
        encoder.send_frame(frame(0, pattern(0))).unwrap(),
        SendOutcome::Accepted
    );
    assert!(matches!(
        encoder.send_frame(frame(1, pattern(1))).unwrap(),
        SendOutcome::Full(returned) if returned.pts == 1
    ));
    assert!(matches!(
        encoder.receive_packet().unwrap(),
        ReceiveOutcome::Packet(packet) if packet.pts == 0
    ));
    assert_eq!(encoder.receive_packet().unwrap(), ReceiveOutcome::NeedInput);
    let mut wrong = frame(1, pattern(1));
    wrong.format = VideoPixelFormat::Yuv420P8;
    assert!(encoder.send_frame(wrong).is_err());
    let mut short = frame(1, pattern(1));
    short.data.pop();
    assert!(encoder.send_frame(short).is_err());

    let mut apng = ApngFrameEncoder::new(WIDTH, HEIGHT, rate).unwrap();
    apng.finish_input().unwrap();
    assert!(apng.send_frame(frame(0, pattern(0))).is_err());
    assert!(GifFrameEncoder::new(WIDTH, HEIGHT, ExportFrameRate::new(60, 1).unwrap()).is_err());
    assert!(ApngFrameEncoder::new(0, HEIGHT, rate).is_err());
}

#[test]
fn muxers_refuse_out_of_order_or_incomplete_streams() {
    let rate = ExportFrameRate::new(10, 1).unwrap();
    let mut gif = GifMuxer::new(Vec::new(), WIDTH, HEIGHT, 2).unwrap();
    assert!(gif.finish().is_err(), "no frames written");
    let mut encoder = GifFrameEncoder::new(WIDTH, HEIGHT, rate).unwrap();
    encoder.send_frame(frame(1, pattern(1))).unwrap();
    let ReceiveOutcome::Packet(late) = encoder.receive_packet().unwrap() else {
        panic!("packet expected");
    };
    assert!(gif.write_packet(&late).is_err(), "pts 1 before pts 0");
    assert!(
        gif.get_mut().is_empty(),
        "nothing written for a refused packet"
    );

    let mut apng = ApngMuxer::new(Vec::new(), WIDTH, HEIGHT, 1, rate).unwrap();
    let mut encoder = ApngFrameEncoder::new(WIDTH, HEIGHT, rate).unwrap();
    encoder.send_frame(frame(0, pattern(0))).unwrap();
    let ReceiveOutcome::Packet(packet) = encoder.receive_packet().unwrap() else {
        panic!("packet expected");
    };
    apng.write_packet(&packet).unwrap();
    assert!(
        apng.write_packet(&packet).is_err(),
        "more frames than declared"
    );
    apng.finish().unwrap();
    assert!(
        ApngMuxer::new(
            Vec::new(),
            WIDTH,
            HEIGHT,
            1,
            ExportFrameRate::new(100_000, 3333).unwrap()
        )
        .is_err()
    );
}
