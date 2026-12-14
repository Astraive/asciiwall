use ascii_media::{
    VideoCapabilityError, VideoContainer, VideoDynamicRange, VideoPixelFormat, VideoStreamCodec,
    VideoStreamDescription, check_video_stream, video_capabilities,
};

fn stream(container: VideoContainer, codec: VideoStreamCodec) -> VideoStreamDescription {
    VideoStreamDescription {
        container,
        codec,
        pixel_format: VideoPixelFormat::Yuv420P8,
        profile: Some(0),
        dynamic_range: VideoDynamicRange::Sdr,
    }
}

const BUILT: bool = cfg!(all(
    feature = "video-ffmpeg",
    target_arch = "x86_64",
    target_os = "windows",
    target_env = "msvc"
));

#[test]
fn report_lists_exactly_what_check_accepts() {
    let capabilities = video_capabilities();
    assert_eq!(capabilities.build.decoder_built, BUILT);
    assert_eq!(capabilities.build.crate_version, env!("CARGO_PKG_VERSION"));
    for container in VideoContainer::ALL {
        for codec in VideoStreamCodec::ALL {
            let listed = capabilities
                .decode
                .iter()
                .any(|entry| entry.container == container && entry.codec == codec);
            let checked = check_video_stream(&stream(container, codec));
            assert_eq!(listed, checked.is_ok(), "{container:?} {codec:?}");
        }
    }
    println!("{}", capabilities.doctor_lines().join("\n"));
}

#[test]
fn container_support_never_implies_codec_support() {
    for container in [
        VideoContainer::Mp4,
        VideoContainer::Mov,
        VideoContainer::Matroska,
        VideoContainer::WebM,
        VideoContainer::Avi,
    ] {
        for codec in VideoStreamCodec::ALL {
            let error = check_video_stream(&stream(container, codec)).unwrap_err();
            assert_eq!(
                error,
                if BUILT {
                    VideoCapabilityError::ContainerUnsupported(container)
                } else {
                    VideoCapabilityError::DecoderNotBuilt
                }
            );
            assert!(error.to_string().contains("re-encode") || error.to_string().contains("build"));
        }
    }
    if BUILT {
        for codec in [
            VideoStreamCodec::H264,
            VideoStreamCodec::Hevc,
            VideoStreamCodec::Av1,
        ] {
            assert_eq!(
                check_video_stream(&stream(VideoContainer::Ivf, codec)),
                Err(VideoCapabilityError::CodecUnsupported {
                    container: VideoContainer::Ivf,
                    codec
                })
            );
        }
    }
}

#[test]
fn pixel_format_profile_and_hdr_have_explicit_errors() {
    let base = stream(VideoContainer::Ivf, VideoStreamCodec::Vp9);
    let cases = [
        (
            VideoStreamDescription {
                dynamic_range: VideoDynamicRange::Hdr,
                ..base
            },
            VideoCapabilityError::HdrUnsupported,
        ),
        (
            VideoStreamDescription {
                pixel_format: VideoPixelFormat::Yuv420HighDepth,
                ..base
            },
            VideoCapabilityError::PixelFormatUnsupported(VideoPixelFormat::Yuv420HighDepth),
        ),
        (
            VideoStreamDescription {
                pixel_format: VideoPixelFormat::Yuv444,
                ..base
            },
            VideoCapabilityError::PixelFormatUnsupported(VideoPixelFormat::Yuv444),
        ),
        (
            VideoStreamDescription {
                profile: Some(2),
                ..base
            },
            VideoCapabilityError::ProfileUnsupported(Some(2)),
        ),
        (
            VideoStreamDescription {
                profile: None,
                ..base
            },
            VideoCapabilityError::ProfileUnsupported(None),
        ),
    ];
    for (description, expected) in cases {
        let actual = check_video_stream(&description).unwrap_err();
        assert_eq!(
            actual,
            if BUILT {
                expected
            } else {
                VideoCapabilityError::DecoderNotBuilt
            }
        );
        assert!(!actual.to_string().is_empty());
    }
    let vp8 = VideoStreamDescription {
        codec: VideoStreamCodec::Vp8,
        profile: Some(3),
        ..base
    };
    assert_eq!(check_video_stream(&vp8).is_ok(), BUILT);
}

#[test]
fn hardware_zero_copy_and_audio_are_never_claimed() {
    let capabilities = video_capabilities();
    assert!(!capabilities.hardware.is_empty());
    for backend in capabilities.hardware {
        assert!(!backend.readback_evidence);
        assert_eq!(
            backend.state,
            ascii_media::HardwareBackendState::NotImplemented
        );
    }
    assert!(!capabilities.zero_copy_interop);
    assert_eq!(
        capabilities.encoders,
        [VideoStreamCodec::GifLzw, VideoStreamCodec::PngDeflate]
    );
    let shipped: Vec<VideoStreamCodec> = ascii_media::video_encoder_capabilities()
        .combinations
        .iter()
        .map(|combination| combination.codec)
        .collect();
    assert_eq!(capabilities.encoders, shipped.as_slice());
    let audio = capabilities.audio;
    for mode in [audio.playback, audio.analysis, audio.capture] {
        assert!(!mode.implemented);
        assert!(!mode.enabled_by_default);
        assert!(mode.requires_explicit_permission);
    }
    assert!(!audio.export_includes_audio);
}

#[test]
fn build_identity_is_present_only_with_the_decoder() {
    let build = video_capabilities().build;
    assert_eq!(build.binding.is_some(), BUILT);
    assert_eq!(build.ffmpeg_release.is_some(), BUILT);
    assert_eq!(build.ffmpeg_configuration.is_some(), BUILT);
    if BUILT {
        assert!(
            build
                .ffmpeg_configuration
                .unwrap()
                .contains("--disable-hwaccels")
        );
    }
}

// Doctor must agree with the real admission path. Header-level refusals happen before any
// worker launches; these need the `video-ffmpeg` build (staged FFmpeg) to compile.
#[cfg(all(
    feature = "video-ffmpeg",
    target_arch = "x86_64",
    target_os = "windows",
    target_env = "msvc"
))]
mod actual_open {
    use std::io::Cursor;

    use ascii_core::{Budget, CancellationToken, Error, UnsupportedReason};
    use ascii_media::{
        DecodeLimits, DecodeResources,
        video::{VideoDecodeLimits, VideoDecoder},
    };

    use super::*;

    fn limits() -> VideoDecodeLimits {
        VideoDecodeLimits {
            decode: DecodeLimits::new(
                Budget::new(0, 64 << 20, 100_000),
                DecodeResources::new(1, 64 << 20),
                128,
                128,
                10_000,
                32 << 20,
            ),
            max_packet_bytes: 1_000,
            max_packets: 20,
            max_frames: 20,
        }
    }

    fn ivf_header(fourcc: &[u8; 4]) -> Vec<u8> {
        let mut bytes = Vec::from(b"DKIF\0\0\x20\0".as_slice());
        bytes.extend_from_slice(fourcc);
        bytes.extend_from_slice(&18u16.to_le_bytes());
        bytes.extend_from_slice(&10u16.to_le_bytes());
        bytes.extend_from_slice(&30000u32.to_le_bytes());
        bytes.extend_from_slice(&1001u32.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes
    }

    #[test]
    fn unavailable_codecs_and_containers_are_refused_as_unsupported() {
        let unsupported = Some(Error::Unsupported(UnsupportedReason::UnsupportedFormat));
        let cancel = CancellationToken::new();
        for (fourcc, codec) in [
            (b"AV01", VideoStreamCodec::Av1),
            (b"H264", VideoStreamCodec::H264),
            (b"HEVC", VideoStreamCodec::Hevc),
        ] {
            let opened =
                VideoDecoder::open(&mut Cursor::new(ivf_header(fourcc)), &limits(), &cancel);
            assert_eq!(opened.err(), unsupported);
            assert!(check_video_stream(&stream(VideoContainer::Ivf, codec)).is_err());
        }
        let containers: [(&[u8], VideoContainer); 3] = [
            (b"\0\0\0\x18ftypisom\0\0\0\0isom", VideoContainer::Mp4),
            (
                b"\x1a\x45\xdf\xa3\x01\0\0\0\0\0\0\x1f\x42\x86\x81\x01",
                VideoContainer::Matroska,
            ),
            (b"RIFF\x10\0\0\0AVI LIST", VideoContainer::Avi),
        ];
        for (bytes, container) in containers {
            let opened = VideoDecoder::open(&mut Cursor::new(bytes.to_vec()), &limits(), &cancel);
            assert_eq!(opened.err(), unsupported, "{container:?}");
            assert!(check_video_stream(&stream(container, VideoStreamCodec::Vp9)).is_err());
        }
    }
}
