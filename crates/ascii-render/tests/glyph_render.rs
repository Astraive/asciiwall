//! Explicit native GPU evidence procedure. These tests never stand in for host-surface evidence.
#[path = "../../ascii-convert/tests/support/synthetic_font.rs"]
mod synthetic_font;

use std::{sync::Arc, time::Instant};

use ascii_convert::{
    ColorFitStrategy, ConversionSettings, DitherMode, EncodedSrgb, ErrorDiffusionKernel,
    GlyphConfig, GlyphRepertoire, GlyphTable, GridSizing, LinearRgb, NormalizedRasterResources,
    OrderedPattern, Palette, PaletteDefinition, PaletteDistanceSpace, build_glyph_table,
    convert_density_detailed, decode_srgb,
};
use ascii_core::{
    AlphaMode, AsciiCell, AsciiFrame, Budget, CancellationToken, ColorDescription, FrameMetadata,
    GlyphTableId, GridSize, MalformedReason, PixelFormat, RasterFrameView, RasterOrientation,
};
use ascii_render::{
    AtlasCache, AtlasSamplingMode, DeviceStatus, Error, PresentOutcome, RecoverableReason,
    RenderTarget, Renderer, SHADER_REVISION, SkippedReason,
};
use ascii_scene::{
    ExportContext, ExportSignalTrack, MatrixRainConfig, MatrixRainGenerator, NoiseFieldConfig,
    NoiseFieldGenerator, SceneDimensions, SceneParameters, SceneResourceBudget, WaveFieldConfig,
    WaveFieldGenerator,
};
use sha2::{Digest, Sha256};

fn native_device() -> (Arc<wgpu::Device>, Arc<wgpu::Queue>) {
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
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .expect("native evidence requires an available adapter; unavailable is not a pass");
    let info = adapter.get_info();
    println!(
        "adapter={info:?}; shader={SHADER_REVISION}; shader_sha256={:x}; os={} arch={}",
        Sha256::digest(include_bytes!("../src/presenter.wgsl")),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let (device, queue) = pollster::block_on(adapter.request_device(
        &wgpu::DeviceDescriptor {
            label: Some("ascii presenter evidence"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults(),
        },
        None,
    ))
    .expect("native evidence requires a compatible device");
    (Arc::new(device), Arc::new(queue))
}

fn fixtures() -> (Arc<GlyphTable>, Budget, Arc<CancellationToken>) {
    let budget = Budget::new(32 * 1024 * 1024, 32 * 1024 * 1024, 20_000_000);
    let token = Arc::new(CancellationToken::new());
    let table = synthetic_table(false, &budget, &token);
    (table, budget, token)
}

fn synthetic_table(narrow_b: bool, budget: &Budget, token: &CancellationToken) -> Arc<GlyphTable> {
    let font = synthetic_font::synthetic_font(narrow_b);
    let config = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let repertoire = GlyphRepertoire::new(" AB").unwrap();
    let table = build_glyph_table(&font, &repertoire, &config, budget, token)
        .expect("pinned synthetic font builds");
    println!(
        "font_sha256={:x}; table_fingerprint={:02x?}; raster=8 cell=8x12 baseline=9 repertoire=space,A,B",
        Sha256::digest(&font),
        table.fingerprint()
    );
    Arc::new(table)
}

fn frame(
    table: &GlyphTable,
    size: GridSize,
    budget: &Budget,
    token: &CancellationToken,
) -> AsciiFrame {
    let cells = (0..size.cell_count())
        .map(|index| {
            let fg = match index % 4 {
                0 => [255, 50, 20, 255],
                1 => [0, 255, 80, 128],
                2 => [20, 40, 255, 0],
                _ => [220, 180, 40, 255],
            };
            let bg = match (index / 4) % 4 {
                0 => [0, 0, 0, 0],
                1 => [20, 60, 100, 255],
                2 => [160, 30, 200, 128],
                _ => [0, 0, 0, 255],
            };
            AsciiCell::new((index % table.glyphs().len() as u64) as u32, fg, bg)
        })
        .collect();
    let metadata = FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0);
    AsciiFrame::try_new(
        size,
        metadata,
        cells,
        table.glyphs().len() as u32,
        budget,
        token,
    )
    .unwrap()
}

fn texture(device: &wgpu::Device, size: GridSize) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("native evidence target"),
        size: wgpu::Extent3d {
            width: size.columns() * 8,
            height: size.rows() * 12,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

fn map_buffer(device: &wgpu::Device, buffer: &wgpu::Buffer) -> Vec<u8> {
    let slice = buffer.slice(..);
    let (send, receive) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        send.send(result).unwrap();
    });
    let _ = device.poll(wgpu::Maintain::Wait);
    receive
        .recv()
        .unwrap()
        .expect("GPU readback mapping succeeds");
    let bytes = slice.get_mapped_range().to_vec();
    buffer.unmap();
    bytes
}

fn read_pixels(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
) -> (Vec<u8>, usize) {
    let stride = (texture.width() * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("test-only image readback"),
        size: u64::from(stride) * u64::from(texture.height()),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("test image copy"),
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::ImageCopyBuffer {
            buffer: &buffer,
            layout: wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: Some(texture.height()),
            },
        },
        texture.size(),
    );
    queue.submit(Some(encoder.finish()));
    (map_buffer(device, &buffer), stride as usize)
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

fn pixel_candidates(value: f32, extent: usize) -> ([usize; 2], usize) {
    let value = value.clamp(0.0, extent as f32 - 1.0e-6);
    let lower = value.floor() as usize;
    let rounded = value.round() as usize;
    if rounded > 0 && rounded < extent && (value - rounded as f32).abs() < 1.0e-4 {
        ([rounded - 1, rounded], 2)
    } else {
        ([lower, lower], 1)
    }
}

// Reference includes quantization between the background and glyph passes in the sRGB target.
fn reference_pixel(cell: AsciiCell, coverage: f32) -> [u8; 4] {
    let fg = cell.fg_srgba8();
    let bg = cell.bg_srgba8();
    let fa = f32::from(fg[3]) / 255.0 * coverage;
    let ba = f32::from(bg[3]) / 255.0;
    let mut out = [0; 4];
    for c in 0..3 {
        let bg_stored = unorm(srgb(linear(f32::from(bg[c]) / 255.0) * ba));
        let background = linear(f32::from(bg_stored) / 255.0);
        let foreground = linear(f32::from(fg[c]) / 255.0) * fa;
        out[c] = unorm(srgb(foreground + background * (1.0 - fa)));
    }
    out[3] = unorm(fa + ba * (1.0 - fa));
    out
}

fn compare_golden(frame: &AsciiFrame, table: &GlyphTable, pixels: &[u8], stride: usize) {
    let width = frame.size().columns() as usize * 8;
    let height = frame.size().rows() as usize * 12;
    let mut max_delta = 0u8;
    let mut sum_delta = 0u64;
    let mut weighted_sum = 0.0f64;
    let mut weighted_max = 0.0f64;
    for y in 0..height {
        for x in 0..width {
            let index = (y / 12) * frame.size().columns() as usize + x / 8;
            let cell = frame.cells()[index];
            let coverage = table.glyphs()[cell.glyph() as usize].mask()[(y % 12) * 8 + x % 8];
            let expected = reference_pixel(cell, f32::from(coverage) / 255.0);
            let actual = &pixels[y * stride + x * 4..y * stride + x * 4 + 4];
            let delta = |channel: usize| f64::from(actual[channel].abs_diff(expected[channel]));
            let weighted =
                (0.2126 * delta(0).powi(2) + 0.7152 * delta(1).powi(2) + 0.0722 * delta(2).powi(2))
                    .sqrt();
            weighted_sum += weighted;
            weighted_max = weighted_max.max(weighted);
            for channel in 0..4 {
                let delta = actual[channel].abs_diff(expected[channel]);
                max_delta = max_delta.max(delta);
                sum_delta += u64::from(delta);
            }
        }
    }
    let mean = sum_delta as f64 / (width * height * 4) as f64;
    let weighted_mean = weighted_sum / (width * height) as f64;
    println!(
        "golden={}x{} max_channel_delta={max_delta} mean_channel_delta={mean:.4} weighted_max={weighted_max:.4} weighted_mean={weighted_mean:.4}",
        frame.size().columns(),
        frame.size().rows()
    );
    assert!(
        max_delta <= 4 && mean <= 1.0 && weighted_max <= 4.0 && weighted_mean <= 1.0,
        "sRGB perceptually weighted golden tolerance exceeded"
    );
}

#[test]
#[ignore = "requires a real offscreen wgpu adapter"]
fn fitted_density_png_decodes_resolved_foreground_and_background() {
    let (table, budget, token) = fixtures();
    let glyph = table
        .glyphs()
        .iter()
        .find(|glyph| glyph.character() == 'A')
        .unwrap();
    let mask = glyph.mask();
    let (rows, remainder) = mask.as_chunks::<8>();
    assert!(remainder.is_empty());
    assert_eq!(rows.len(), 12);
    assert!(
        rows.iter()
            .zip(rows.iter().rev())
            .any(|(top, bottom)| top != bottom),
        "the pinned coverage must distinguish top-down from vertically flipped"
    );
    let foreground_pixel = mask.iter().position(|&coverage| coverage == 255).unwrap();
    let background_pixel = mask.iter().position(|&coverage| coverage == 0).unwrap();
    let source_cell = AsciiCell::new(0, [208, 173, 77, 255], [30, 74, 139, 255]);
    let mut input = [0; 8 * 12 * 3];
    let (source_pixels, remainder) = input.as_chunks_mut::<3>();
    assert!(remainder.is_empty());
    for (pixel, &coverage) in source_pixels.iter_mut().zip(mask) {
        pixel.copy_from_slice(&reference_pixel(source_cell, f32::from(coverage) / 255.0)[..3]);
    }

    // These fixed palette endpoints intentionally differ from the source ends. A copy of the
    // source, rather than rendering the reconstructed glyph, cannot pass the decoded assertion.
    let foreground = [218, 177, 84, 255];
    let background = [25, 64, 146, 255];
    let decode_rgb = |rgba: [u8; 4]| {
        let [r, g, b, _] = rgba.map(|channel| f64::from(channel) / 255.0);
        decode_srgb(EncodedSrgb::new(r, g, b).unwrap())
    };
    let colors = [decode_rgb(foreground), decode_rgb(background)];
    let palette = Palette::new(
        PaletteDefinition::Fixed(&colors),
        PaletteDistanceSpace::LinearRgb,
        &budget,
        &token,
    )
    .unwrap();
    let settings = ConversionSettings::new(
        GridSizing::fixed_pixel_surface(8, 12),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
        &token,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .unwrap()
    .with_color_fit(&palette, ColorFitStrategy::TwoColorLeastSquares);
    let converted = convert_density_detailed(
        RasterFrameView::new(
            8,
            12,
            8 * 3,
            PixelFormat::rgb8(),
            ColorDescription::srgb(AlphaMode::Opaque),
            RasterOrientation::TopDown,
            &input,
        ),
        &table,
        &settings,
        &budget,
        &NormalizedRasterResources::new(budget.max_raster_bytes()),
    )
    .expect("fitted density conversion succeeds");
    let frame = converted.frame();
    assert_eq!(frame.size(), GridSize::new(1, 1));
    let cell = frame.cells()[0];
    assert_eq!(table.glyphs()[cell.glyph() as usize].mask(), mask);
    assert_eq!(cell.fg_srgba8(), foreground);
    assert_eq!(cell.bg_srgba8(), background);

    let (device, queue) = native_device();
    let mut exporter = Renderer::new(
        device,
        queue,
        table.clone(),
        budget,
        token,
        DeviceStatus::new(),
    );
    let mut encoded = Vec::new();
    exporter
        .write_png(frame, &mut encoded)
        .expect("PNG export succeeds");
    let mut reader = png::Decoder::new(std::io::Cursor::new(encoded))
        .read_info()
        .expect("exported PNG header decodes");
    assert_eq!(
        reader.info().srgb,
        Some(png::SrgbRenderingIntent::Perceptual)
    );
    let mut pixels = [0; 8 * 12 * 4];
    let info = reader
        .next_frame(&mut pixels)
        .expect("exported PNG pixels decode");
    reader.finish().expect("exported PNG has a complete stream");
    assert_eq!((info.width, info.height), (8, 12));
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);

    for (index, expected) in [
        (foreground_pixel, foreground),
        (background_pixel, background),
    ] {
        let actual = &pixels[index * 4..index * 4 + 4];
        assert_eq!(actual[3], 255);
        assert!(
            actual
                .iter()
                .zip(expected)
                .all(|(&a, b)| a.abs_diff(b) <= 2),
            "pixel {index}: {actual:?} differs from resolved color {expected:?}"
        );
    }
    compare_golden(frame, &table, &pixels, 8 * 4);
}

#[test]
#[ignore = "requires a real offscreen wgpu adapter"]
fn dithered_density_png_decodes_selected_glyphs_and_colors() {
    let (table, budget, token) = fixtures();
    let pixels = [128; 16 * 12 * 3];
    let settings = ConversionSettings::new(
        GridSizing::fixed_pixel_surface(16, 12),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
        &token,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .unwrap();
    let (device, queue) = native_device();
    let mut exporter = Renderer::new(
        device,
        queue,
        table.clone(),
        budget,
        token.clone(),
        DeviceStatus::new(),
    );
    for mode in [
        DitherMode::Ordered {
            pattern: OrderedPattern::Bayer8,
            seed: 23,
        },
        DitherMode::ErrorDiffusion {
            kernel: ErrorDiffusionKernel::FloydSteinberg,
        },
    ] {
        let converted = convert_density_detailed(
            RasterFrameView::new(
                16,
                12,
                16 * 3,
                PixelFormat::rgb8(),
                ColorDescription::srgb(AlphaMode::Opaque),
                RasterOrientation::TopDown,
                &pixels,
            ),
            &table,
            &settings.with_dither(mode),
            &budget,
            &NormalizedRasterResources::new(budget.max_raster_bytes()),
        )
        .expect("dithered density conversion succeeds");
        let frame = converted.frame();
        for cell in frame.cells() {
            assert_eq!(cell.fg_srgba8(), [255, 255, 255, 255]);
            assert_eq!(cell.bg_srgba8(), [0, 0, 0, 255]);
        }
        let mut encoded = Vec::new();
        exporter
            .write_png(frame, &mut encoded)
            .expect("PNG export succeeds");
        let mut reader = png::Decoder::new(std::io::Cursor::new(encoded))
            .read_info()
            .expect("PNG header decodes");
        let mut decoded = [0; 16 * 12 * 4];
        let info = reader.next_frame(&mut decoded).expect("PNG pixels decode");
        reader.finish().expect("PNG stream is complete");
        assert_eq!((info.width, info.height), (16, 12));
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        compare_golden(frame, &table, &decoded, 16 * 4);
    }
}

#[test]
#[ignore = "requires a real wgpu adapter; record backend/driver/OS and fixture identity"]
fn pinned_golden_and_static_invalidation() {
    let (device, queue) = native_device();
    let (table, budget, token) = fixtures();
    let mut renderer = Renderer::new(
        device.clone(),
        queue.clone(),
        table.clone(),
        budget,
        token.clone(),
        DeviceStatus::new(),
    );
    for (identity, size) in [(1, GridSize::new(4, 4)), (2, GridSize::new(240, 68))] {
        let frame = frame(&table, size, &budget, &token);
        let output = texture(&device, size);
        let target = RenderTarget::texture(&output, identity, 1);
        assert_eq!(
            renderer.present(&frame, &target).unwrap(),
            PresentOutcome::Presented { suboptimal: false }
        );
        let after_first = renderer.stats();
        assert_eq!(
            renderer.present(&frame, &target).unwrap(),
            PresentOutcome::Skipped(SkippedReason::Unchanged)
        );
        assert_eq!(
            renderer.stats(),
            after_first,
            "unchanged scene performs no uploads, allocations or draws"
        );
        let (pixels, stride) = read_pixels(&device, &queue, &output);
        compare_golden(&frame, &table, &pixels, stride);
        let invalidated = RenderTarget::texture(&output, identity, 2);
        assert_eq!(
            renderer.present(&frame, &invalidated).unwrap(),
            PresentOutcome::Presented { suboptimal: false }
        );
        let redrawn = renderer.stats();
        assert_eq!(
            redrawn.uploads, after_first.uploads,
            "damage only redraws cached input"
        );
        assert_eq!(redrawn.draw_calls, after_first.draw_calls + 2);
        let (size, metadata, mut cells) = frame.into_parts();
        cells[0] = AsciiCell::new(1, [17, 45, 99, 255], [0, 0, 0, 255]);
        let changed = AsciiFrame::try_new(
            size,
            metadata,
            cells,
            table.glyphs().len() as u32,
            &budget,
            &token,
        )
        .unwrap();
        assert_eq!(
            renderer.present(&changed, &invalidated).unwrap(),
            PresentOutcome::Presented { suboptimal: false }
        );
        assert_eq!(
            renderer.stats().uploads,
            redrawn.uploads + 1,
            "changed content uploads even with identical metadata"
        );
    }
    let stats = renderer.stats();
    assert_eq!(stats.atlas_textures, 1);
    println!("presenter_stats={stats:?}; presenter-owned full-resolution/effect targets=0");
}

fn pixel_texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("native aspect-fit evidence target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

#[test]
#[ignore = "requires a real wgpu adapter for proportional-fit pixel readback"]
fn glyph_aspect_fit_preserves_background_and_updates_for_each_output() {
    let (device, queue) = native_device();
    let (table, budget, token) = fixtures();
    let size = GridSize::new(1, 1);
    let cell = AsciiCell::new(1, [255, 255, 255, 255], [16, 32, 64, 255]);
    let frame = AsciiFrame::try_new(
        size,
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
        vec![cell],
        table.glyphs().len() as u32,
        &budget,
        &token,
    )
    .unwrap();
    let mut renderer = Renderer::new(
        device.clone(),
        queue.clone(),
        table,
        budget,
        token,
        DeviceStatus::new(),
    );
    let natural = texture(&device, size);
    renderer
        .present(&frame, &RenderTarget::texture(&natural, 1, 1))
        .unwrap();
    let (natural_pixels, natural_stride) = read_pixels(&device, &queue, &natural);
    let background = reference_pixel(cell, 0.0);
    assert!(natural_pixels.as_chunks::<4>().0.contains(&[255; 4]));

    for (identity, width, height, left, top) in [(2, 24, 12, 8, 0), (3, 8, 36, 0, 12)] {
        let output = pixel_texture(&device, width, height);
        let stretched = RenderTarget::texture(&output, identity, 1);
        assert_eq!(
            renderer.present(&frame, &stretched).unwrap(),
            PresentOutcome::Presented { suboptimal: false }
        );
        let fitted = stretched.with_preserved_glyph_aspect();
        assert_eq!(
            renderer.present(&frame, &fitted).unwrap(),
            PresentOutcome::Presented { suboptimal: false }
        );
        let (pixels, stride) = read_pixels(&device, &queue, &output);
        for y in 0..height as usize {
            for x in 0..width as usize {
                let expected = if (left..left + 8).contains(&x) && (top..top + 12).contains(&y) {
                    let offset = (y - top) * natural_stride + (x - left) * 4;
                    &natural_pixels[offset..offset + 4]
                } else {
                    &background
                };
                assert_eq!(
                    &pixels[y * stride + x * 4..y * stride + x * 4 + 4],
                    expected,
                    "target {identity}, pixel {x},{y}"
                );
            }
        }
    }
}

#[test]
#[ignore = "requires a real wgpu adapter for offscreen Matrix Rain color readback"]
fn matrix_rain_export_presents_configured_color() {
    let (device, queue) = native_device();
    let (table, budget, token) = fixtures();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let parameters = SceneParameters::new(0x0153, 1.0, 0, 60, true).unwrap();
    let config = MatrixRainConfig::from_hex_rgba(0.2, 0.5, 20, "#129a3580").unwrap();
    let exported = ExportContext::new(
        parameters,
        0,
        [0; 32],
        *table.fingerprint(),
        ExportSignalTrack::IdleFallback,
    )
    .unwrap()
    .execute_frame_with(
        dimensions,
        600,
        &SceneResourceBudget::default(),
        MatrixRainGenerator::new("matrix", config, &table),
    )
    .unwrap();
    let metadata = FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 600, 1, 0, 16_667);
    let frame = exported
        .render_ascii_frame(metadata, &budget, &token)
        .unwrap();
    let output = texture(&device, frame.size());
    let target = RenderTarget::texture(&output, 1, 1);
    let mut renderer = Renderer::new(
        device.clone(),
        queue.clone(),
        table.clone(),
        budget,
        token,
        DeviceStatus::new(),
    );
    assert_eq!(
        renderer.present(&frame, &target).unwrap(),
        PresentOutcome::Presented { suboptimal: false }
    );
    let (pixels, stride) = read_pixels(&device, &queue, &output);
    compare_golden(&frame, &table, &pixels, stride);
    assert!(pixels.as_chunks::<4>().0.iter().any(|pixel| {
        (1..=128).contains(&pixel[3]) && pixel[1] > pixel[0] && pixel[1] > pixel[2]
    }));
}

#[test]
#[ignore = "requires a real wgpu adapter for offscreen Noise Field color readback"]
fn noise_field_export_presents_configured_color() {
    let (device, queue) = native_device();
    let (table, budget, token) = fixtures();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let parameters = SceneParameters::new(0x0153, 1.0, 0, 60, true).unwrap();
    let config = NoiseFieldConfig::from_hex_rgba(2.0, 0.5, "#129a3580").unwrap();
    let exported = ExportContext::new(
        parameters,
        0,
        [0; 32],
        *table.fingerprint(),
        ExportSignalTrack::IdleFallback,
    )
    .unwrap()
    .execute_frame_with(
        dimensions,
        600,
        &SceneResourceBudget::default(),
        NoiseFieldGenerator::new(&table, config),
    )
    .unwrap();
    let metadata = FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 600, 1, 0, 16_667);
    let frame = exported
        .render_ascii_frame(metadata, &budget, &token)
        .unwrap();
    assert!(frame.cells().iter().all(|cell| {
        cell.fg_srgba8() == [0x12, 0x9a, 0x35, 0x80] && cell.bg_srgba8() == [0; 4]
    }));
    let output = texture(&device, frame.size());
    let target = RenderTarget::texture(&output, 1, 1);
    let mut renderer = Renderer::new(
        device.clone(),
        queue.clone(),
        table.clone(),
        budget,
        token,
        DeviceStatus::new(),
    );
    assert_eq!(
        renderer.present(&frame, &target).unwrap(),
        PresentOutcome::Presented { suboptimal: false }
    );
    let (pixels, stride) = read_pixels(&device, &queue, &output);
    compare_golden(&frame, &table, &pixels, stride);
    assert!(pixels.as_chunks::<4>().0.iter().any(|pixel| {
        (1..=128).contains(&pixel[3]) && pixel[1] > pixel[0] && pixel[1] > pixel[2]
    }));
}

#[test]
#[ignore = "requires a real wgpu adapter for offscreen Wave Field color readback"]
fn wave_field_export_presents_configured_color() {
    let (device, queue) = native_device();
    let (table, budget, token) = fixtures();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let parameters = SceneParameters::new(0x0153, 1.0, 0, 60, true).unwrap();
    let config = WaveFieldConfig::from_hex_rgba(0.5, 2.0, 0.5, "#129a3580").unwrap();
    let exported = ExportContext::new(
        parameters,
        0,
        [0; 32],
        *table.fingerprint(),
        ExportSignalTrack::IdleFallback,
    )
    .unwrap()
    .execute_frame_with(
        dimensions,
        600,
        &SceneResourceBudget::default(),
        WaveFieldGenerator::new(&table, config),
    )
    .unwrap();
    let metadata = FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 600, 1, 0, 16_667);
    let frame = exported
        .render_ascii_frame(metadata, &budget, &token)
        .unwrap();
    assert!(frame.cells().iter().all(|cell| {
        cell.fg_srgba8() == [0x12, 0x9a, 0x35, 0x80] && cell.bg_srgba8() == [0; 4]
    }));
    let output = texture(&device, frame.size());
    let target = RenderTarget::texture(&output, 1, 1);
    let mut renderer = Renderer::new(
        device.clone(),
        queue.clone(),
        table.clone(),
        budget,
        token,
        DeviceStatus::new(),
    );
    assert_eq!(
        renderer.present(&frame, &target).unwrap(),
        PresentOutcome::Presented { suboptimal: false }
    );
    let (pixels, stride) = read_pixels(&device, &queue, &output);
    compare_golden(&frame, &table, &pixels, stride);
    assert!(pixels.as_chunks::<4>().0.iter().any(|pixel| {
        (1..=128).contains(&pixel[3]) && pixel[1] > pixel[0] && pixel[1] > pixel[2]
    }));
}

#[test]
#[ignore = "requires a real wgpu adapter for source-generated font golden comparisons"]
fn source_font_masks_render_without_crossing_glyph_table_identity() {
    let (device, queue) = native_device();
    let (baseline_table, budget, token) = fixtures();
    let config = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let repertoire = GlyphRepertoire::new(" AB").unwrap();
    let size = GridSize::new(4, 4);
    let output = texture(&device, size);
    let target = RenderTarget::texture(&output, 1, 1);
    let mut baseline_renderer = Renderer::new(
        device.clone(),
        queue.clone(),
        baseline_table.clone(),
        budget,
        token.clone(),
        DeviceStatus::new(),
    );
    type FontFixture = (&'static str, fn() -> Vec<u8>);
    let fonts: [FontFixture; 4] = [
        ("diagonal", || synthetic_font::diagonal_font(false)),
        ("quadratic", synthetic_font::quadratic_font),
        ("composite", synthetic_font::composite_font),
        // Exercise the FNT legacy cmap input through the same presenter path.
        ("legacy format-2", || {
            synthetic_font::legacy_format2_font(false)
        }),
    ];
    for (name, build_font) in fonts {
        let font = build_font();
        let table = Arc::new(
            build_glyph_table(&font, &repertoire, &config, &budget, &token)
                .expect("complex outline fixture builds"),
        );
        assert_ne!(table.fingerprint(), baseline_table.fingerprint());
        let glyph = table
            .glyphs()
            .iter()
            .find(|glyph| glyph.character() == 'A')
            .expect("complex outline glyph is present");
        assert!(
            glyph.mask().iter().any(|&coverage| coverage != 0),
            "{name} outline must have visible coverage"
        );
        let frame = frame(&table, size, &budget, &token);
        assert_eq!(
            baseline_renderer.present(&frame, &target),
            Err(Error::Core(ascii_core::Error::Malformed(
                MalformedReason::GlyphTableMismatch
            )))
        );
        assert_eq!(
            baseline_renderer.stats(),
            ascii_render::PresenterStats::default()
        );
        let mut renderer = Renderer::new(
            device.clone(),
            queue.clone(),
            table.clone(),
            budget,
            token.clone(),
            DeviceStatus::new(),
        );
        println!(
            "fixture={name}; font_sha256={:x}; table_fingerprint={:02x?}",
            Sha256::digest(&font),
            table.fingerprint()
        );
        assert_eq!(
            renderer.present(&frame, &target),
            Ok(PresentOutcome::Presented { suboptimal: false })
        );
        let after_first = renderer.stats();
        assert_eq!(
            renderer.present(&frame, &target),
            Ok(PresentOutcome::Skipped(SkippedReason::Unchanged))
        );
        assert_eq!(renderer.stats(), after_first);
        let (pixels, stride) = read_pixels(&device, &queue, &output);
        compare_golden(&frame, &table, &pixels, stride);
    }
    let default_font = synthetic_font::default_repertoire_font();
    let default_repertoire = GlyphRepertoire::new(" .:-=+*#%@").unwrap();
    let default_table = Arc::new(
        build_glyph_table(&default_font, &default_repertoire, &config, &budget, &token)
            .expect("default CLI repertoire font builds"),
    );
    assert_eq!(default_table.glyphs().len(), 10);
    let default_frame = frame(&default_table, size, &budget, &token);
    let mut default_renderer = Renderer::new(
        device.clone(),
        queue.clone(),
        default_table.clone(),
        budget,
        token.clone(),
        DeviceStatus::new(),
    );
    assert_eq!(
        default_renderer.present(&default_frame, &target),
        Ok(PresentOutcome::Presented { suboptimal: false })
    );
    let (pixels, stride) = read_pixels(&device, &queue, &output);
    compare_golden(&default_frame, &default_table, &pixels, stride);
}

#[test]
#[ignore = "requires a real wgpu adapter to exercise presenter failure and recovery"]
fn invalid_frame_and_host_loss_do_not_submit() {
    let (device, queue) = native_device();
    let (table, budget, token) = fixtures();
    let status = DeviceStatus::new();
    let size = GridSize::new(4, 4);
    let output = texture(&device, size);
    let target = RenderTarget::texture(&output, 1, 1);
    let mut renderer = Renderer::new(
        device,
        queue,
        table.clone(),
        budget,
        token.clone(),
        status.clone(),
    );
    let id = GlyphTableId::new(*table.fingerprint());
    let bad_cells = vec![AsciiCell::new(table.glyphs().len() as u32, [255; 4], [0; 4]); 16];
    let invalid = AsciiFrame::try_new(
        size,
        FrameMetadata::new(id, 1, 1, 0, 0),
        bad_cells,
        table.glyphs().len() as u32 + 1,
        &budget,
        &token,
    )
    .unwrap();
    assert_eq!(
        renderer.present(&invalid, &target),
        Err(Error::Core(ascii_core::Error::Malformed(
            MalformedReason::GlyphIndexOutOfRange
        )))
    );
    assert_eq!(renderer.stats().submissions, 0);
    assert_eq!(renderer.stats().uploads, 0);
    let valid = frame(&table, size, &budget, &token);
    assert_eq!(
        renderer.present(&valid, &target),
        Ok(PresentOutcome::Presented { suboptimal: false })
    );
    let before = renderer.stats();
    status.mark_lost();
    assert_eq!(
        renderer.present(&valid, &target),
        Ok(PresentOutcome::Recoverable(RecoverableReason::DeviceLost))
    );
    assert_eq!(renderer.stats(), before);
    token.cancel();
    assert_eq!(
        renderer.present(&valid, &target),
        Err(Error::Core(ascii_core::Error::Cancelled))
    );
    assert_eq!(renderer.stats(), before);
}

#[test]
#[ignore = "requires a real wgpu adapter to exercise the padded atlas copy"]
fn narrow_atlas_budget_boundary_and_gpu_copy() {
    let (device, queue) = native_device();
    let (table, budget, token) = fixtures();
    let size = GridSize::new(4, 4);
    let frame = frame(&table, size, &budget, &token);
    let output = texture(&device, size);
    let target = RenderTarget::texture(&output, 1, 1);
    let padding = 2u64;
    let width = table.glyphs().len() as u64 * (u64::from(table.cell_width()) + padding);
    let height = u64::from(table.cell_height()) + padding;
    let alignment = u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let staging_bytes = width.div_ceil(alignment) * alignment * height;
    let raster_bytes = width * height + staging_bytes;
    let make_budget =
        |raster| Budget::new(budget.max_frame_bytes(), raster, budget.max_work_units());
    let mut rejected = Renderer::new(
        device.clone(),
        queue.clone(),
        table.clone(),
        make_budget(raster_bytes - 1),
        token.clone(),
        DeviceStatus::new(),
    );
    assert_eq!(
        rejected.present(&frame, &target),
        Err(Error::Core(ascii_core::Error::BudgetExceeded(
            ascii_core::BudgetKind::RasterBytes
        )))
    );
    let stats = rejected.stats();
    assert_eq!(stats.atlas_textures, 0);
    assert_eq!(stats.cell_buffers, 0);
    assert_eq!(stats.uploads, 0);
    assert_eq!(stats.submissions, 0);

    let required_work = u64::from(output.width()) * u64::from(output.height()) * 2
        + width * height * 2
        + staging_bytes
        + size.cell_count() * 3;
    let mut work_rejected = Renderer::new(
        device.clone(),
        queue.clone(),
        table.clone(),
        Budget::new(budget.max_frame_bytes(), raster_bytes, required_work - 1),
        token.clone(),
        DeviceStatus::new(),
    );
    assert_eq!(
        work_rejected.present(&frame, &target),
        Err(Error::Core(ascii_core::Error::BudgetExceeded(
            ascii_core::BudgetKind::WorkUnits
        )))
    );
    assert_eq!(
        work_rejected.stats(),
        ascii_render::PresenterStats::default()
    );

    let mut accepted = Renderer::new(
        device.clone(),
        queue.clone(),
        table.clone(),
        Budget::new(budget.max_frame_bytes(), raster_bytes, required_work),
        token,
        DeviceStatus::new(),
    );
    assert_eq!(
        accepted.present(&frame, &target),
        Ok(PresentOutcome::Presented { suboptimal: false })
    );
    let (pixels, stride) = read_pixels(&device, &queue, &output);
    compare_golden(&frame, &table, &pixels, stride);
}

#[test]
#[ignore = "requires a real wgpu adapter for shared-atlas resource lifetime"]
fn same_device_cache_reuses_fingerprints_and_rejects_generation_without_replacement() {
    let (device, queue) = native_device();
    let (table, budget, token) = fixtures();
    let cache_bytes = table.glyphs().len() as u64
        * u64::from(table.cell_width() + 2)
        * u64::from(table.cell_height() + 2);
    let cache = Arc::new(AtlasCache::new(device.clone(), queue.clone(), cache_bytes));
    let size = GridSize::new(4, 4);
    let original_frame = frame(&table, size, &budget, &token);
    let first_texture = texture(&device, size);
    let second_texture = texture(&device, size);
    let first_target = RenderTarget::texture(&first_texture, 1, 1);
    let second_target = RenderTarget::texture(&second_texture, 2, 1);

    let mut first = Renderer::new_with_cache(
        cache.clone(),
        table.clone(),
        budget,
        token.clone(),
        DeviceStatus::new(),
    );
    assert_eq!(
        first.present(&original_frame, &first_target),
        Ok(PresentOutcome::Presented { suboptimal: false })
    );
    assert_eq!(first.stats().atlas_textures, 1);
    assert_eq!(cache.resident_bytes(), cache_bytes);

    let mut second = Renderer::new_with_cache(
        cache.clone(),
        table.clone(),
        budget,
        token.clone(),
        DeviceStatus::new(),
    );
    assert_eq!(
        second.present(&original_frame, &second_target),
        Ok(PresentOutcome::Presented { suboptimal: false })
    );
    assert_eq!(second.stats().atlas_cache_hits, 1);
    assert_eq!(second.stats().atlas_textures, 0);
    assert_eq!(cache.resident_bytes(), cache_bytes);
    let pressure = Err(Error::Core(ascii_core::Error::BudgetExceeded(
        ascii_core::BudgetKind::RasterBytes,
    )));

    let mut filtered = Renderer::new_with_cache_and_sampling(
        cache.clone(),
        table.clone(),
        budget,
        token.clone(),
        DeviceStatus::new(),
        AtlasSamplingMode::Linear,
    );
    assert_eq!(filtered.present(&original_frame, &second_target), pressure);
    assert_eq!(cache.resident_bytes(), cache_bytes);

    let alternate = Arc::new(
        build_glyph_table(
            &synthetic_font::synthetic_font(false),
            &GlyphRepertoire::new(" AB").unwrap(),
            &GlyphConfig::new(9.0, 8, 12, 9).unwrap(),
            &budget,
            &token,
        )
        .unwrap(),
    );
    assert_ne!(table.fingerprint(), alternate.fingerprint());
    let alternate_frame = frame(&alternate, size, &budget, &token);
    let third_texture = texture(&device, size);
    let third_target = RenderTarget::texture(&third_texture, 3, 1);
    let mut third = Renderer::new_with_cache(
        cache.clone(),
        alternate,
        budget,
        token.clone(),
        DeviceStatus::new(),
    );
    let before_pressure = third.stats();
    assert_eq!(third.present(&alternate_frame, &third_target), pressure);
    assert_eq!(cache.resident_bytes(), cache_bytes);
    drop(second);
    assert_eq!(cache.resident_bytes(), cache_bytes);
    first.invalidate();
    assert_eq!(
        first.present(&original_frame, &first_target),
        Ok(PresentOutcome::Presented { suboptimal: false })
    );

    drop(first);
    let _ = device.poll(wgpu::Maintain::Wait);
    // Now the old atlas is idle, but only explicit reclamation may free it.
    assert_eq!(third.present(&alternate_frame, &third_target), pressure);
    assert_eq!(third.stats(), before_pressure);
    assert_eq!(cache.resident_bytes(), cache_bytes);
    assert_eq!(cache.reclaim_unused(), cache_bytes);
    assert_eq!(cache.resident_bytes(), 0);

    assert_eq!(
        third.present(&alternate_frame, &third_target),
        Ok(PresentOutcome::Presented { suboptimal: false })
    );
    assert_eq!(third.stats().atlas_textures, 1);
    assert_eq!(cache.resident_bytes(), cache_bytes);
}

#[test]
#[ignore = "requires a real wgpu adapter for offscreen font rotation"]
fn same_device_font_rotation_reuses_idle_atlases() {
    let (device, queue) = native_device();
    let (table_a, budget, token) = fixtures();
    let table_b = synthetic_table(true, &budget, &token);
    assert_ne!(table_a.fingerprint(), table_b.fingerprint());
    let atlas_bytes = |table: &GlyphTable| {
        table.glyphs().len() as u64
            * u64::from(table.cell_width() + 2)
            * u64::from(table.cell_height() + 2)
    };
    let bytes_a = atlas_bytes(&table_a);
    let cache_bytes = bytes_a + atlas_bytes(&table_b);
    let cache = Arc::new(AtlasCache::new(device.clone(), queue.clone(), cache_bytes));
    let size = GridSize::new(2, 2);
    let output = texture(&device, size);
    let frame_a = frame(&table_a, size, &budget, &token);
    let frame_b = frame(&table_b, size, &budget, &token);
    assert_eq!(frame_a.cells(), frame_b.cells());

    for (table, frame, revision, is_hit) in [
        (&table_a, &frame_a, 1, false),
        (&table_b, &frame_b, 2, false),
        (&table_a, &frame_a, 3, true),
    ] {
        let mut renderer = Renderer::new_with_cache(
            cache.clone(),
            table.clone(),
            budget,
            token.clone(),
            DeviceStatus::new(),
        );
        let target = RenderTarget::texture(&output, 1, revision);
        assert_eq!(
            renderer.present(frame, &target),
            Ok(PresentOutcome::Presented { suboptimal: false })
        );
        assert_eq!(renderer.stats().atlas_textures, u64::from(!is_hit));
        assert_eq!(renderer.stats().atlas_cache_hits, u64::from(is_hit));
        let (pixels, stride) = read_pixels(&device, &queue, &output);
        compare_golden(frame, table, &pixels, stride);
        assert_eq!(
            cache.resident_bytes(),
            if revision == 1 { bytes_a } else { cache_bytes }
        );
    }

    let _ = device.poll(wgpu::Maintain::Wait);
    assert_eq!(cache.reclaim_unused(), cache_bytes);
    assert_eq!(cache.resident_bytes(), 0);
}

#[test]
#[ignore = "requires a real wgpu adapter for queued atlas retirement"]
fn queued_atlas_work_pins_cache_entry_after_renderer_drop_until_poll() {
    let (device, queue) = native_device();
    let (table, budget, token) = fixtures();
    let cache_bytes = table.glyphs().len() as u64
        * u64::from(table.cell_width() + 2)
        * u64::from(table.cell_height() + 2);
    let cache = Arc::new(AtlasCache::new(device.clone(), queue, cache_bytes));
    let size = GridSize::new(1, 1);
    let frame = frame(&table, size, &budget, &token);
    let target_texture = texture(&device, size);
    let target = RenderTarget::texture(&target_texture, 1, 1);
    let mut renderer =
        Renderer::new_with_cache(cache.clone(), table, budget, token, DeviceStatus::new());

    assert_eq!(
        renderer.present(&frame, &target),
        Ok(PresentOutcome::Presented { suboptimal: false })
    );
    drop(renderer);

    // No submission or poll occurred after the completion callback was registered.
    assert_eq!(cache.reclaim_unused(), 0);
    assert_eq!(cache.resident_bytes(), cache_bytes);
    let _ = device.poll(wgpu::Maintain::Wait);
    assert_eq!(cache.reclaim_unused(), cache_bytes);
    assert_eq!(cache.resident_bytes(), 0);
}

#[test]
#[ignore = "requires two real wgpu devices for offscreen atlas isolation and retirement"]
fn two_device_font_switch_rejects_stale_frames_and_reclaims_retired_atlases() {
    let (device_a, queue_a) = native_device();
    let (device_b, queue_b) = native_device();
    let (table_a, budget, token) = fixtures();
    let table_b = synthetic_table(true, &budget, &token);
    assert_ne!(table_a.fingerprint(), table_b.fingerprint());

    let size = GridSize::new(1, 1);
    // Tables sort by mean coverage. Narrowing B moves it ahead of A, so the same slot
    // addresses wide A in the original table and narrow B in the replacement table.
    let glyph_index = table_b
        .glyphs()
        .iter()
        .position(|glyph| glyph.character() == 'B')
        .unwrap();
    assert_eq!(table_a.glyphs()[glyph_index].character(), 'A');
    let make_frame = |table: &GlyphTable| {
        AsciiFrame::try_new(
            size,
            FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
            vec![AsciiCell::new(glyph_index as u32, [255; 4], [0; 4])],
            table.glyphs().len() as u32,
            &budget,
            &token,
        )
        .unwrap()
    };
    // The frames contain identical cells and differ only in which table defines their glyph.
    let frame_a = make_frame(&table_a);
    let frame_b = make_frame(&table_b);
    let mask_a = table_a.glyphs()[glyph_index].mask();
    let mask_b = table_b.glyphs()[glyph_index].mask();
    let distinct_pixel = mask_a
        .iter()
        .zip(mask_b)
        .position(|(&a, &b)| a.abs_diff(b) > 8)
        .expect("the alpha goldens must differ by more than both tolerances");

    let atlas_bytes = |table: &GlyphTable| {
        table.glyphs().len() as u64
            * u64::from(table.cell_width() + 2)
            * u64::from(table.cell_height() + 2)
    };
    let bytes_a = atlas_bytes(&table_a);
    let bytes_b = atlas_bytes(&table_b);
    let cache_a = Arc::new(AtlasCache::new(device_a.clone(), queue_a.clone(), bytes_a));
    let cache_b = Arc::new(AtlasCache::new(
        device_b.clone(),
        queue_b.clone(),
        bytes_a + bytes_b,
    ));
    let renderer = |cache: &Arc<AtlasCache>, table: &Arc<GlyphTable>| {
        Renderer::new_with_cache(
            cache.clone(),
            table.clone(),
            budget,
            token.clone(),
            DeviceStatus::new(),
        )
    };
    let draw = |renderer: &mut Renderer, frame: &AsciiFrame, target: &RenderTarget<'_>| {
        assert_eq!(
            renderer.present(frame, target),
            Ok(PresentOutcome::Presented { suboptimal: false })
        );
    };
    let reject_stale = |renderer: &mut Renderer,
                        stale: &AsciiFrame,
                        current: &AsciiFrame,
                        target: &RenderTarget<'_>| {
        let before = renderer.stats();
        assert_eq!(
            renderer.present(stale, target),
            Err(Error::Core(ascii_core::Error::Malformed(
                MalformedReason::GlyphTableMismatch
            )))
        );
        assert_eq!(
            renderer.present(current, target),
            Ok(PresentOutcome::Skipped(SkippedReason::Unchanged))
        );
        assert_eq!(renderer.stats(), before);
    };

    let output_a = texture(&device_a, size);
    let output_b = texture(&device_b, size);
    let target_a = RenderTarget::texture(&output_a, 1, 1);
    let mut renderer_a = renderer(&cache_a, &table_a);
    draw(&mut renderer_a, &frame_a, &target_a);
    assert_eq!(renderer_a.stats().atlas_textures, 1);
    let (pixels_a, stride_a) = read_pixels(&device_a, &queue_a, &output_a);
    compare_golden(&frame_a, &table_a, &pixels_a, stride_a);

    // The same table on B must allocate a B-local atlas, not hit A's live cache.
    let mut control_b = renderer(&cache_b, &table_a);
    let target_b = RenderTarget::texture(&output_b, 2, 1);
    draw(&mut control_b, &frame_a, &target_b);
    assert_eq!(control_b.stats().atlas_textures, 1);
    assert_eq!(control_b.stats().atlas_cache_hits, 0);
    let (pixels, stride) = read_pixels(&device_b, &queue_b, &output_b);
    compare_golden(&frame_a, &table_a, &pixels, stride);

    let mut renderer_b = renderer(&cache_b, &table_b);
    let target_b = RenderTarget::texture(&output_b, 2, 2);
    draw(&mut renderer_b, &frame_b, &target_b);
    reject_stale(&mut renderer_b, &frame_a, &frame_b, &target_b);
    assert_eq!(cache_b.resident_bytes(), bytes_a + bytes_b);
    assert_eq!(cache_b.reclaim_unused(), 0);
    drop(control_b);
    // Queue completion is explicit; B's live renderer still pins only its own generation.
    let _ = device_b.poll(wgpu::Maintain::Wait);
    assert_eq!(cache_b.reclaim_unused(), bytes_a);
    assert_eq!(cache_b.resident_bytes(), bytes_b);

    let (pixels_b, stride_b) = read_pixels(&device_b, &queue_b, &output_b);
    compare_golden(&frame_b, &table_b, &pixels_b, stride_b);
    let alpha_offset = |stride| (distinct_pixel / 8) * stride + (distinct_pixel % 8) * 4 + 3;
    assert_ne!(
        pixels_a[alpha_offset(stride_a)],
        pixels_b[alpha_offset(stride_b)]
    );
    drop(renderer_b);
    assert_eq!(cache_b.reclaim_unused(), bytes_b);
    assert_eq!(cache_b.resident_bytes(), 0);

    // Returning to A leaves the earlier live image and renderer-owned atlas intact.
    assert_eq!(cache_a.reclaim_unused(), 0);
    assert_eq!(cache_a.resident_bytes(), bytes_a);
    reject_stale(&mut renderer_a, &frame_b, &frame_a, &target_a);
    let (pixels, stride) = read_pixels(&device_a, &queue_a, &output_a);
    assert_eq!((pixels, stride), (pixels_a, stride_a));
    renderer_a.invalidate();
    draw(&mut renderer_a, &frame_a, &target_a);
    assert_eq!(renderer_a.stats().atlas_textures, 1);
    let (pixels, stride) = read_pixels(&device_a, &queue_a, &output_a);
    compare_golden(&frame_a, &table_a, &pixels, stride);
    drop(renderer_a);
    assert_eq!(cache_a.reclaim_unused(), bytes_a);
    assert_eq!(cache_a.resident_bytes(), 0);
}

#[test]
#[ignore = "requires a real wgpu adapter for integer/fractional-scale atlas goldens"]
fn adjacent_glyph_masks_have_no_bleed_at_integer_and_fractional_target_scales() {
    let (device, queue) = native_device();
    let (table, budget, token) = fixtures();
    let glyph_a = table
        .glyphs()
        .iter()
        .position(|glyph| glyph.character() == 'A')
        .unwrap() as u32;
    let glyph_b = table
        .glyphs()
        .iter()
        .position(|glyph| glyph.character() == 'B')
        .unwrap() as u32;
    let cells = vec![
        AsciiCell::new(glyph_a, [255, 24, 16, 255], [0, 0, 0, 255]),
        AsciiCell::new(glyph_b, [16, 48, 255, 255], [0, 0, 0, 255]),
    ];
    let size = GridSize::new(2, 1);
    let glyph_frame = AsciiFrame::try_new(
        size,
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
        cells.clone(),
        table.glyphs().len() as u32,
        &budget,
        &token,
    )
    .unwrap();
    let mut renderer = Renderer::new(
        device.clone(),
        queue.clone(),
        table.clone(),
        budget,
        token,
        DeviceStatus::new(),
    );

    for (width, height) in [(16, 12), (20, 15), (24, 18), (32, 24)] {
        let output = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scaled adjacent-glyph atlas golden"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let target = RenderTarget::texture(&output, u64::from(width), 1);
        assert_eq!(
            renderer.present(&glyph_frame, &target),
            Ok(PresentOutcome::Presented { suboptimal: false })
        );
        let (pixels, stride) = read_pixels(&device, &queue, &output);
        for y in 0..height as usize {
            let source_y = (y as f32 + 0.5) / height as f32 * 12.0;
            let (mask_ys, mask_y_count) = pixel_candidates(source_y, 12);
            for x in 0..width as usize {
                let source_x = (x as f32 + 0.5) / width as f32 * 2.0;
                let column = source_x.floor().min(1.0) as usize;
                let local_x = source_x - column as f32;
                let (mask_xs, mask_x_count) = pixel_candidates(local_x * 8.0, 8);
                let actual = &pixels[y * stride + x * 4..y * stride + x * 4 + 4];
                let close_to_reference = (0..mask_y_count).any(|mask_y| {
                    (0..mask_x_count).any(|mask_x| {
                        let coverage = table.glyphs()[cells[column].glyph() as usize].mask()
                            [mask_ys[mask_y] * 8 + mask_xs[mask_x]];
                        let expected = reference_pixel(cells[column], f32::from(coverage) / 255.0);
                        (0..4).all(|channel| actual[channel].abs_diff(expected[channel]) <= 4)
                    })
                });
                assert!(
                    close_to_reference,
                    "adjacent-mask bleed at {width}x{height}, ({x}, {y})"
                );
            }
        }
    }
    assert_eq!(renderer.stats().atlas_textures, 1);
}

// Evaluate the four neighboring samples against the original mask, never a packed atlas.
// The glyph cell starts at (0, 0), with texel centers at (column + 0.5, row + 0.5).
fn bilinear_mask(mask: &[u8], width: usize, height: usize, x: f32, y: f32) -> f32 {
    let left = (x - 0.5).floor() as isize;
    let top = (y - 0.5).floor() as isize;
    let mut coverage = 0.0;
    for row in top..=top + 1 {
        for column in left..=left + 1 {
            if row >= 0 && column >= 0 && (row as usize) < height && (column as usize) < width {
                let wx = 1.0 - (x - (column as f32 + 0.5)).abs();
                let wy = 1.0 - (y - (row as f32 + 0.5)).abs();
                coverage += wx * wy * f32::from(mask[row as usize * width + column as usize]);
            }
        }
    }
    coverage / 255.0
}

#[test]
#[ignore = "requires a real wgpu adapter for the filtered sampling golden"]
fn linear_sampling_matches_bilinear_reference_without_adjacent_glyph_bleed() {
    let (device, queue) = native_device();
    let budget = Budget::new(32 * 1024 * 1024, 32 * 1024 * 1024, 20_000_000);
    let token = Arc::new(CancellationToken::new());
    let (mask_width, mask_height) = (8, 12);
    // Rasterize a diagonal and a rectangle large enough to clip at the cell edges.
    let font = synthetic_font::diagonal_font(false);
    let table = Arc::new(
        build_glyph_table(
            &font,
            &GlyphRepertoire::new("AB").unwrap(),
            &GlyphConfig::new(13.3, mask_width, mask_height, 9).unwrap(),
            &budget,
            &token,
        )
        .unwrap(),
    );
    println!(
        "sampling=linear; font_sha256={:x}; table_fingerprint={:02x?}; raster=13.3 cell=8x12 baseline=9 repertoire=A,B",
        Sha256::digest(&font),
        table.fingerprint()
    );
    let (mw, mh) = (mask_width as usize, mask_height as usize);
    let a = table.glyphs()[0].mask();
    let b = table.glyphs()[1].mask();
    assert_ne!(a, b);
    for mask in [a, b] {
        let rows = mask.chunks_exact(mw);
        assert!(rows.clone().any(|row| !row.iter().eq(row.iter().rev())));
        assert!(!rows.clone().eq(rows.rev()));
    }
    assert!(b[..mw].contains(&255));
    // Glyphs may not exceed their cell advance, so ink touches the cell boundary rather than
    // being clipped; left-edge ink is what adjacent-glyph bleed would sample.
    for mask in [a, b] {
        assert!(mask.chunks_exact(mw).any(|row| row[0] != 0));
    }

    let red = AsciiCell::new(0, [255, 24, 16, 255], [16, 32, 16, 80]);
    let blue = AsciiCell::new(1, [16, 48, 255, 255], [32, 16, 16, 80]);
    let frame = AsciiFrame::try_new(
        GridSize::new(2, 2),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
        vec![red, blue, blue, red],
        2,
        &budget,
        &token,
    )
    .unwrap();
    let cache = Arc::new(AtlasCache::new(
        device.clone(),
        queue.clone(),
        budget.max_raster_bytes(),
    ));
    let mut renderer = Renderer::new_with_cache_and_sampling(
        cache,
        table.clone(),
        budget,
        token,
        DeviceStatus::new(),
        AtlasSamplingMode::Linear,
    );
    for (cell_width, cell_height) in [(8, 12), (10, 15), (12, 18), (16, 24)] {
        let (width, height) = (2 * cell_width, 2 * cell_height);
        let output = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("filtered adjacent-glyph atlas golden"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let target = RenderTarget::texture(&output, u64::from(width), 1);
        assert_eq!(
            renderer.present(&frame, &target),
            Ok(PresentOutcome::Presented { suboptimal: false })
        );
        let (pixels, stride) = read_pixels(&device, &queue, &output);
        let mut max_delta = 0;
        let mut distinguishes_integer_load = false;
        for y in 0..height {
            for x in 0..width {
                let row = y / cell_height;
                let column = x / cell_width;
                let cell = frame.cells()[(row * 2 + column) as usize];
                let mask = table.glyphs()[cell.glyph() as usize].mask();
                let sx = (x % cell_width) as f32 + 0.5;
                let sy = (y % cell_height) as f32 + 0.5;
                let sx = sx * mask_width as f32 / cell_width as f32;
                let sy = sy * mask_height as f32 / cell_height as f32;
                let coverage = bilinear_mask(mask, mw, mh, sx, sy);
                let expected = reference_pixel(cell, coverage);
                // Ignore exact integer-load texel boundaries when establishing that the
                // filtered oracle is detectably different from the unfiltered one.
                if sx.fract() != 0.0 && sy.fract() != 0.0 {
                    let integer = f32::from(mask[sy as usize * mw + sx as usize]) / 255.0;
                    let unfiltered = reference_pixel(cell, integer);
                    distinguishes_integer_load |= expected
                        .iter()
                        .zip(unfiltered)
                        .any(|(&linear, integer)| linear.abs_diff(integer) > 8);
                }
                let start = y as usize * stride + x as usize * 4;
                let actual = &pixels[start..start + 4];
                for (&actual, expected) in actual.iter().zip(expected) {
                    let delta = actual.abs_diff(expected);
                    max_delta = max_delta.max(delta);
                    assert!(
                        delta <= 4,
                        "filtered golden at {width}x{height}, ({x}, {y}): {actual} vs {expected}"
                    );
                }
            }
        }
        assert_eq!(distinguishes_integer_load, cell_width != mask_width);
        println!("filtered_golden={width}x{height} max_channel_delta={max_delta}");
    }
    assert_eq!(renderer.stats().atlas_textures, 1);
}

#[test]
#[ignore = "requires a real wgpu adapter; reports a measurement rather than a support claim"]
fn balanced_p95_measurement() {
    let (device, queue) = native_device();
    let (table, budget, token) = fixtures();
    let size = GridSize::new(240, 68);
    let frame = frame(&table, size, &budget, &token);
    let output = texture(&device, size);
    let mut renderer = Renderer::new(
        device.clone(),
        queue,
        table,
        budget,
        token,
        DeviceStatus::new(),
    );
    let target = RenderTarget::texture(&output, 1, 1);
    renderer.present(&frame, &target).unwrap();
    let _ = device.poll(wgpu::Maintain::Wait);
    let mut micros = Vec::with_capacity(100);
    for _ in 0..100 {
        renderer.invalidate();
        let start = Instant::now();
        renderer.present(&frame, &target).unwrap();
        let _ = device.poll(wgpu::Maintain::Wait);
        micros.push(start.elapsed().as_micros());
    }
    micros.sort_unstable();
    let p95_us = micros[94];
    println!(
        "balanced 240x68; 1920x816; 100 warm redraws; host wall time including GPU completion; p95_us={p95_us}; provisional_4ms_target_met={}",
        p95_us <= 4_000
    );
}

#[test]
#[ignore = "requires a real wgpu adapter to read shader storage layout"]
fn shader_cell_layout_roundtrip_and_mismatched_stride() {
    let (device, queue) = native_device();
    // Reuse the shipped WGSL Cell declaration and binding, not a separately invented layout.
    let source = format!(
        "{}\n@group(1) @binding(0) var<storage, read_write> observed: array<vec4<u32>>;\n@compute @workgroup_size(1) fn inspect(@builtin(global_invocation_id) id: vec3<u32>) {{ let c = cells[id.x]; observed[id.x] = vec4<u32>(c.glyph, c.foreground, c.background, c.flags); }}\n",
        include_str!("../src/presenter.wgsl")
    );
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("storage roundtrip"),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("layout inspection"),
        layout: None,
        module: &shader,
        entry_point: "inspect",
    });
    let input = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("layout input"),
        size: 32,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let output = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("layout output"),
        size: 32,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("layout readback"),
        size: 32,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let input_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[wgpu::BindGroupEntry {
            binding: 1,
            resource: input.as_entire_binding(),
        }],
    });
    let output_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(1),
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: output.as_entire_binding(),
        }],
    });
    let run = |data: &[u8]| {
        queue.write_buffer(&input, 0, data);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("inspect layout"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: None,
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &input_group, &[]);
            pass.set_bind_group(1, &output_group, &[]);
            pass.dispatch_workgroups(2, 1, 1);
        }
        encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, 32);
        queue.submit(Some(encoder.finish()));
        map_buffer(&device, &readback)
    };
    let words = [
        3u32, 0x12345678, 0xaabbccdd, 0x55667788, 7, 0x10203040, 0x90807060, 0x13579bdf,
    ];
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    assert_eq!(
        run(&bytes),
        bytes,
        "all glyph/foreground/background/flags words survive the GPU"
    );
    let mut bad = vec![0u8; 32];
    bad[..12].copy_from_slice(&bytes[..12]);
    bad[12..24].copy_from_slice(&bytes[16..28]);
    assert_ne!(
        run(&bad),
        bytes,
        "a mistaken 12-byte stride must not satisfy the layout"
    );
}
