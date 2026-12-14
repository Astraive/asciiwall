use crate::resources::MemoryPermit;
use ascii_core::{
    Budget, CancellationToken, ColorDescription, Error, PixelChannels, PixelFormat,
    RasterFrameView, RasterOrientation, validate_raster_frame,
};

/// An owned, normalized image and its already-validated raster view.
///
/// `view()` borrows from this value; the pixel backing cannot outlive the frame.
///
/// A view cannot escape the lifetime of its owner:
///
/// ```compile_fail
/// use ascii_core::RasterFrameView;
/// use ascii_media::DecodedFrame;
/// fn escape(frame: &DecodedFrame) -> RasterFrameView<'static> {
///     frame.view()
/// }
/// ```
#[derive(Debug)]
pub struct DecodedFrame {
    width: u32,
    height: u32,
    row_stride: usize,
    format: PixelFormat,
    color: ColorDescription,
    pixels: Vec<u8>,
    #[cfg(all(
        feature = "video-ffmpeg",
        target_arch = "x86_64",
        target_os = "windows",
        target_env = "msvc"
    ))]
    video_metadata: Option<crate::video::VideoFrameMetadata>,
    // Declared after pixels so the allocation is freed before its charge is released.
    _memory_permit: MemoryPermit,
}
pub(crate) struct DecodedFrameData {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) row_stride: usize,
    pub(crate) channels: PixelChannels,
    pub(crate) color: ColorDescription,
    pub(crate) pixels: Vec<u8>,
    pub(crate) memory_permit: MemoryPermit,
}

impl DecodedFrame {
    pub(crate) fn new(
        data: DecodedFrameData,
        budget: &Budget,
        cancel: &CancellationToken,
    ) -> Result<Self, Error> {
        let DecodedFrameData {
            width,
            height,
            row_stride,
            channels,
            color,
            pixels,
            memory_permit,
        } = data;
        let capacity = u64::try_from(pixels.capacity()).map_err(|_| Error::SizeOverflow)?;
        if memory_permit.bytes() != capacity {
            return Err(Error::Malformed(
                ascii_core::MalformedReason::InvalidConfiguration,
            ));
        }
        let frame = Self {
            width,
            height,
            row_stride,
            format: PixelFormat::new(channels, 8),
            color,
            pixels,
            #[cfg(all(
                feature = "video-ffmpeg",
                target_arch = "x86_64",
                target_os = "windows",
                target_env = "msvc"
            ))]
            video_metadata: None,
            _memory_permit: memory_permit,
        };
        validate_raster_frame(
            RasterFrameView::new(
                frame.width,
                frame.height,
                frame.row_stride,
                frame.format,
                frame.color,
                RasterOrientation::TopDown,
                &frame.pixels,
            ),
            budget,
            cancel,
        )?;
        Ok(frame)
    }

    #[cfg(all(
        feature = "video-ffmpeg",
        target_arch = "x86_64",
        target_os = "windows",
        target_env = "msvc"
    ))]
    pub(crate) fn with_video_metadata(
        mut self,
        metadata: crate::video::VideoFrameMetadata,
    ) -> Self {
        self.video_metadata = Some(metadata);
        self
    }

    /// Returns presentation timing and original source metadata for a video frame.
    #[cfg(all(
        feature = "video-ffmpeg",
        target_arch = "x86_64",
        target_os = "windows",
        target_env = "msvc"
    ))]
    #[must_use]
    pub const fn video_metadata(&self) -> Option<crate::video::VideoFrameMetadata> {
        self.video_metadata
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub const fn row_stride(&self) -> usize {
        self.row_stride
    }

    #[must_use]
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    #[must_use]
    pub const fn color(&self) -> ColorDescription {
        self.color
    }

    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Returns a borrowed raster view of the already-validated frame.
    ///
    /// The pixel slice in the returned view cannot outlive this borrow.
    #[must_use]
    pub fn view(&self) -> RasterFrameView<'_> {
        RasterFrameView::new(
            self.width,
            self.height,
            self.row_stride,
            self.format,
            self.color,
            RasterOrientation::TopDown,
            &self.pixels,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resources::DecodeResources;
    use ascii_core::AlphaMode;

    #[test]
    fn padded_backing_is_charged_including_final_row_padding() {
        let resources = DecodeResources::new(1, 64);
        let pixels = vec![1u8; 16];
        let capacity = u64::try_from(pixels.capacity()).unwrap();
        let permit = resources.try_reserve_memory(capacity).unwrap();
        let frame = DecodedFrame::new(
            DecodedFrameData {
                width: 2,
                height: 2,
                row_stride: 8,
                channels: PixelChannels::Rgb,
                color: ColorDescription::srgb(AlphaMode::Opaque),
                pixels,
                memory_permit: permit,
            },
            &Budget::new(64, 64, 64),
            &CancellationToken::new(),
        )
        .unwrap();

        assert_eq!(frame.view().row_stride(), 8);
        assert_eq!(frame.view().pixels().len(), 16);
        assert_eq!(resources.cpu_bytes_in_use(), capacity);
        drop(frame);
        assert_eq!(resources.cpu_bytes_in_use(), 0);
    }

    fn decoded_rgb(pixels: &[u8], row_stride: usize, resources: &DecodeResources) -> DecodedFrame {
        let pixels = pixels.to_vec();
        let capacity = u64::try_from(pixels.capacity()).unwrap();
        DecodedFrame::new(
            DecodedFrameData {
                width: 3,
                height: 2,
                row_stride,
                channels: PixelChannels::Rgb,
                color: ColorDescription::srgb(AlphaMode::Opaque),
                pixels,
                memory_permit: resources.try_reserve_memory(capacity).unwrap(),
            },
            &Budget::new(1_000, 1_000, 1_000),
            &CancellationToken::new(),
        )
        .unwrap()
    }

    /// EC-008 (QA-102): a decoder that pads each row beyond `width * channels` (as native
    /// video decoders do) must hand the converter a frame whose active pixels match the
    /// tightly packed equivalent, whatever bytes occupy the padding, including the padding
    /// that trails the final row.
    #[test]
    fn decoder_added_row_padding_is_ignored_by_normalization() {
        use ascii_convert::{
            LinearPremultipliedRgba, NormalizedRasterResources, normalize_raster,
        };

        // Visible rows: black, white, mid-red / white, black, mid-blue.
        let tight = [
            0, 0, 0, 255, 255, 255, 200, 0, 0, //
            255, 255, 255, 0, 0, 0, 0, 0, 200,
        ];
        // Stride 12 leaves three padding bytes after every row, the last row included.
        let padded = |poison: [u8; 3]| {
            let mut bytes = Vec::new();
            for row in tight.chunks_exact(9) {
                bytes.extend_from_slice(row);
                bytes.extend_from_slice(&poison);
            }
            bytes
        };
        let resources = DecodeResources::new(4, 4096);
        let reference = decoded_rgb(&tight, 9, &resources);
        let first = decoded_rgb(&padded([0x7C, 0xE1, 0x33]), 12, &resources);
        let second = decoded_rgb(&padded([0x00, 0xFF, 0x80]), 12, &resources);

        for frame in [&first, &second] {
            assert_eq!(frame.view().row_stride(), 12);
            assert_eq!(frame.view().pixels().len(), 24);
            assert_eq!((frame.width(), frame.height()), (3, 2));
        }

        let budget = Budget::new(1_000_000, 2_000_000, 2_000_000);
        let cancel = CancellationToken::new();
        let normalized_resources = NormalizedRasterResources::new(
            u64::try_from(3 * 6 * std::mem::size_of::<LinearPremultipliedRgba>()).unwrap(),
        );
        let expected = normalize_raster(reference.view(), &budget, &cancel, &normalized_resources)
            .expect("tight reference normalizes");
        for frame in [&first, &second] {
            let actual = normalize_raster(frame.view(), &budget, &cancel, &normalized_resources)
                .expect("padded decoder output normalizes with its stride");
            assert_eq!(actual, expected);
            assert_eq!(actual.pixels().len(), 6);
        }
    }

    /// A stride that cannot hold one visible row is a typed refusal, not a misread.
    #[test]
    fn decoder_stride_shorter_than_a_visible_row_is_rejected() {
        let resources = DecodeResources::new(1, 4096);
        let pixels = vec![0u8; 18];
        let capacity = u64::try_from(pixels.capacity()).unwrap();
        let result = DecodedFrame::new(
            DecodedFrameData {
                width: 3,
                height: 2,
                row_stride: 8,
                channels: PixelChannels::Rgb,
                color: ColorDescription::srgb(AlphaMode::Opaque),
                pixels,
                memory_permit: resources.try_reserve_memory(capacity).unwrap(),
            },
            &Budget::new(1_000, 1_000, 1_000),
            &CancellationToken::new(),
        );
        assert!(result.is_err());
    }
}
