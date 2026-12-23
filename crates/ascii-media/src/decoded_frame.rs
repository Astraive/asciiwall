use ascii_core::{
    AlphaMode, Budget, CancellationToken, ColorDescription, Error, PixelChannels, PixelFormat,
    RasterFrameView, RasterOrientation, validate_raster_frame,
};

/// An owned, normalized image and its already-validated raster view.
///
/// `view()` borrows from this value; the pixel backing cannot outlive the frame.
#[derive(Debug)]
pub struct DecodedFrame {
    width: u32,
    height: u32,
    row_stride: usize,
    format: PixelFormat,
    color: ColorDescription,
    pixels: Vec<u8>,
}

impl DecodedFrame {
    pub(crate) fn new(
        width: u32,
        height: u32,
        row_stride: usize,
        channels: PixelChannels,
        alpha: AlphaMode,
        pixels: Vec<u8>,
        budget: &Budget,
        cancel: &CancellationToken,
    ) -> Result<Self, Error> {
        let frame = Self {
            width,
            height,
            row_stride,
            format: PixelFormat::new(channels, 8),
            color: ColorDescription::srgb(alpha),
            pixels,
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
