//! Synthetic GPU regressions for bounded PNG export and its typed failure boundaries.
#[path = "../../ascii-convert/tests/support/synthetic_font.rs"]
mod synthetic_font;

use std::{io::Cursor, sync::Arc};

use ascii_convert::{GlyphConfig, GlyphTable, build_glyph_table};
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, CancellationToken, FrameMetadata, GlyphTableId, GridSize,
    MalformedReason,
};
use ascii_render::{
    DeviceStatus, PngColorTarget, PngExportError, PngExporter, SHADER_REVISION,
};

fn native_adapter() -> wgpu::Adapter {
    let backends = match std::env::var("ASCIIWALL_WGPU_BACKEND").as_deref() {
        Ok("vulkan") => wgpu::Backends::VULKAN,
        Ok("dx12") => wgpu::Backends::DX12,
        Ok("metal") => wgpu::Backends::METAL,
        Ok("gl") => wgpu::Backends::GL,
        Ok(other) => panic!("unsupported ASCIIWALL_WGPU_BACKEND: {other}"),
        Err(std::env::VarError::NotPresent) => wgpu::Backends::all(),
        Err(error) => panic!("invalid ASCIIWALL_WGPU_BACKEND: {error}"),
    };
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..Default::default()
    });
    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        .expect("PNG GPU evidence requires an available adapter")
}

fn exporter(
    adapter: &wgpu::Adapter,
    table: Arc<GlyphTable>,
    budget: Budget,
    cancellation: Arc<CancellationToken>,
    status: DeviceStatus,
) -> PngExporter {
    pollster::block_on(PngExporter::new(
        adapter,
        wgpu::Features::empty(),
        wgpu::Limits::downlevel_defaults(),
        table,
        budget,
        cancellation,
        status,
    ))
    .expect("selected adapter must provide the bounded PNG device")
}

fn fixtures() -> (Arc<GlyphTable>, Budget, Arc<CancellationToken>) {
    let font = synthetic_font::synthetic_font(false);
    let budget = Budget::new(32 * 1024 * 1024, 32 * 1024 * 1024, 20_000_000);
    let cancellation = Arc::new(CancellationToken::new());
    let config = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let table = build_glyph_table(&font, " AB", &config, &budget, &cancellation)
        .expect("pinned synthetic font builds");
    (Arc::new(table), budget, cancellation)
}

fn colored_frame(
    table: &GlyphTable,
    size: GridSize,
    fingerprint: [u8; 32],
    budget: &Budget,
    cancellation: &CancellationToken,
) -> AsciiFrame {
    let backgrounds = [
        [18, 72, 210, 255],
        [40, 190, 72, 255],
        [220, 42, 105, 160],
        [10, 120, 170, 255],
    ];
    let foregrounds = [
        [250, 20, 35, 220],
        [5, 240, 225, 192],
        [245, 185, 12, 255],
        [155, 30, 245, 128],
    ];
    let glyph_count = table.glyphs().len();
    let cells = (0..size.cell_count())
        .map(|index| {
            let color = index % backgrounds.len();
            AsciiCell::new(
                (index % glyph_count) as u32,
                foregrounds[color],
                backgrounds[color],
            )
        })
        .collect();
    let metadata = FrameMetadata::new(GlyphTableId::new(fingerprint), 7, 3, 120_000, 40_000);
    AsciiFrame::try_new(
        size,
        metadata,
        cells,
        u32::try_from(glyph_count).unwrap(),
        budget,
        cancellation,
    )
    .unwrap()
}

fn decode_png(bytes: &[u8]) -> (png::OutputInfo, Vec<u8>) {
    let mut reader = png::Decoder::new(Cursor::new(bytes))
        .read_info()
        .expect("exported bytes decode as PNG");
    let mut pixels = vec![0; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut pixels)
        .expect("exported PNG frame decodes");
    pixels.truncate(info.buffer_size());
    (info, pixels)
}

fn linear(x: f32) -> f32 {
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

fn srgb(x: f32) -> f32 {
    if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

fn unorm(x: f32) -> u8 {
    (x.clamp(0.0, 1.0) * 255.0).round() as u8
}

// Match the presenter's linear-light blend, including sRGB quantization after its background pass.
fn reference_premultiplied(cell: AsciiCell, coverage: u8) -> [u8; 4] {
    let foreground = cell.fg_srgba8();
    let background = cell.bg_srgba8();
    let foreground_alpha = f32::from(foreground[3]) / 255.0 * f32::from(coverage) / 255.0;
    let background_alpha = f32::from(background[3]) / 255.0;
    let mut output = [0; 4];
    for channel in 0..3 {
        let stored_background = unorm(srgb(
            linear(f32::from(background[channel]) / 255.0) * background_alpha,
        ));
        let linear_background = linear(f32::from(stored_background) / 255.0);
        let linear_foreground = linear(f32::from(foreground[channel]) / 255.0) * foreground_alpha;
        output[channel] = unorm(srgb(
            linear_foreground + linear_background * (1.0 - foreground_alpha),
        ));
    }
    output[3] = unorm(foreground_alpha + background_alpha * (1.0 - foreground_alpha));
    output
}

fn straight_rgba(premultiplied: [u8; 4]) -> [u8; 4] {
    if premultiplied[3] == 0 {
        return [0; 4];
    }
    let alpha = f32::from(premultiplied[3]) / 255.0;
    let mut output = [0; 4];
    for channel in 0..3 {
        output[channel] = unorm(srgb(
            (linear(f32::from(premultiplied[channel]) / 255.0) / alpha).clamp(0.0, 1.0),
        ));
    }
    output[3] = premultiplied[3];
    output
}

fn compare_to_renderer_reference(
    frame: &AsciiFrame,
    table: &GlyphTable,
    pixels: &[u8],
    width: usize,
    height: usize,
) {
    assert_eq!(pixels.len(), width * height * 4);
    let columns = usize::try_from(frame.size().columns()).unwrap();
    let cell_width = usize::try_from(table.cell_width()).unwrap();
    let cell_height = usize::try_from(table.cell_height()).unwrap();
    for y in 0..height {
        for x in 0..width {
            let cell_index = (y / cell_height) * columns + x / cell_width;
            let cell = frame.cells()[cell_index];
            let mask = table.glyphs()[cell.glyph() as usize].mask();
            let coverage = mask[(y % cell_height) * cell_width + x % cell_width];
            let expected = straight_rgba(reference_premultiplied(cell, coverage));
            let offset = (y * width + x) * 4;
            for channel in 0..4 {
                assert!(
                    pixels[offset + channel].abs_diff(expected[channel]) <= 4,
                    "pixel ({x}, {y}) channel {channel}: got {}, expected {}",
                    pixels[offset + channel],
                    expected[channel]
                );
            }
        }
    }
}

#[test]
#[ignore = "requires a real wgpu adapter; record backend, driver, OS, and synthetic fixture identity"]
fn exports_colored_multicell_png_and_removes_padded_readback_bytes() {
    let adapter = native_adapter();
    let (table, budget, cancellation) = fixtures();
    let size = GridSize::new(2, 2);
    let frame = colored_frame(
        &table,
        size,
        *table.fingerprint(),
        &budget,
        &cancellation,
    );
    let status = DeviceStatus::new();
    let mut exporter = exporter(
        &adapter,
        table.clone(),
        budget,
        cancellation,
        status,
    );
    let mut first_pixels = None;
    for target in [PngColorTarget::SrgbRgba8, PngColorTarget::SrgbBgra8] {
        let still = exporter.export(&frame, target).expect("frame exports through wgpu");
        let receipt = still.receipt();
        assert_eq!((receipt.width, receipt.height), (16, 24));
        assert_eq!(receipt.grid, size);
        assert_eq!(receipt.font_fingerprint, *table.fingerprint());
        assert_eq!((receipt.cell_width, receipt.cell_height), (8, 12));
        assert_eq!(receipt.color_target, target);
        assert_eq!(receipt.renderer.name, "AsciiWall wgpu glyph presenter");
        assert_eq!(receipt.renderer.shader_revision, SHADER_REVISION);
        assert_eq!(receipt.renderer.backend, adapter.get_info().backend);
        assert_eq!(receipt.renderer.adapter_name, adapter.get_info().name);

        let (info, pixels) = decode_png(still.bytes());
        assert_eq!((info.width, info.height), (16, 24));
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        // This row is 64 bytes and must have been copied out of a 256-byte GPU readback pitch.
        assert_ne!((receipt.width * 4) % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT, 0);
        compare_to_renderer_reference(&frame, &table, &pixels, 16, 24);
        if let Some(previous) = &first_pixels {
            assert_eq!(&pixels, previous, "RGBA/BGRA targets encode the same sRGB image");
        } else {
            first_pixels = Some(pixels);
        }
    }
}

#[test]
#[ignore = "requires a real wgpu adapter; exercises host cancellation, loss, budget, and font identity outcomes"]
fn cancellation_device_loss_budget_and_font_mismatch_do_not_return_png() {
    let adapter = native_adapter();
    let (table, budget, cancellation) = fixtures();
    let frame = colored_frame(
        &table,
        GridSize::new(2, 2),
        *table.fingerprint(),
        &budget,
        &cancellation,
    );

    cancellation.cancel();
    let mut cancelled = exporter(
        &adapter,
        table.clone(),
        budget,
        cancellation,
        DeviceStatus::new(),
    );
    assert_eq!(
        cancelled.export(&frame, PngColorTarget::SrgbRgba8),
        Err(PngExportError::Core(ascii_core::Error::Cancelled))
    );
    drop(cancelled);

    let healthy_token = Arc::new(CancellationToken::new());
    let lost_status = DeviceStatus::new();
    lost_status.mark_lost();
    let mut lost = exporter(
        &adapter,
        table.clone(),
        budget,
        healthy_token.clone(),
        lost_status,
    );
    assert_eq!(
        lost.export(&frame, PngColorTarget::SrgbRgba8),
        Err(PngExportError::DeviceLost)
    );
    drop(lost);

    let too_small = Budget::new(32 * 1024 * 1024, 1, 20_000_000);
    let mut bounded = exporter(
        &adapter,
        table.clone(),
        too_small,
        healthy_token.clone(),
        DeviceStatus::new(),
    );
    assert_eq!(
        bounded.export(&frame, PngColorTarget::SrgbRgba8),
        Err(PngExportError::Core(ascii_core::Error::BudgetExceeded(
            ascii_core::BudgetKind::RasterBytes
        )))
    );
    drop(bounded);
    let low_work = Budget::new(32 * 1024 * 1024, 32 * 1024 * 1024, 1_000);
    let mut work_limited = exporter(
        &adapter,
        table.clone(),
        low_work,
        healthy_token.clone(),
        DeviceStatus::new(),
    );
    assert_eq!(
        work_limited.export(&frame, PngColorTarget::SrgbRgba8),
        Err(PngExportError::Core(ascii_core::Error::BudgetExceeded(
            ascii_core::BudgetKind::WorkUnits
        )))
    );
    drop(work_limited);

    let wrong_frame = colored_frame(
        &table,
        GridSize::new(2, 2),
        [0xA5; 32],
        &budget,
        &healthy_token,
    );
    let mut wrong_font = exporter(
        &adapter,
        table,
        budget,
        healthy_token.clone(),
        DeviceStatus::new(),
    );
    assert_eq!(
        wrong_font.export(&wrong_frame, PngColorTarget::SrgbRgba8),
        Err(PngExportError::Core(ascii_core::Error::Malformed(
            MalformedReason::GlyphTableMismatch
        )))
    );
}

