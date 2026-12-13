//! RND-004 evidence: declared coverage/alpha/color policy, stable cell geometry at display
//! scales, and glyph-index-only input. CPU tests always run; GPU tests need a real adapter.
// Shared fixture module; this suite uses only the plain synthetic font.
#[allow(dead_code)]
#[path = "../../ascii-convert/tests/support/synthetic_font.rs"]
mod synthetic_font;

use std::sync::Arc;

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, CancellationToken, Error as CoreError, FrameMetadata,
    GlyphFailureReason, GlyphTableId, GridSize, MalformedReason, validate_frame,
};
use ascii_render::{
    COLOR_POLICY, CellGeometry, Coverage, DeviceStatus, GPU_MAX_CHANNEL_DELTA,
    GPU_MEAN_CHANNEL_DELTA, Opacity, PlacementPolicy, PremultipliedLinear, PresentOutcome,
    REFERENCE_MAX_CHANNEL_DELTA, RenderTarget, Renderer, SHADER_REVISION, ScaleFactor,
    composite_cell, rasterize_static, reference_cell_pixel,
};

/// The four display scales the geometry evidence covers.
const SCALES: [u16; 4] = [100, 125, 150, 175];
const FRAMES: usize = 300;

fn exact_linear(value: u8) -> f64 {
    let value = f64::from(value) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn exact_srgb8(value: f64) -> u8 {
    let value = value.clamp(0.0, 1.0);
    let encoded = if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round() as u8
}

/// Double-precision straight-alpha `over`, written independently of the crate's reference.
fn exact_composite(fg: [u8; 4], bg: [u8; 4], coverage: u8) -> [u8; 4] {
    let fa = f64::from(fg[3]) / 255.0 * f64::from(coverage) / 255.0;
    let ba = f64::from(bg[3]) / 255.0;
    let mut out = [0; 4];
    for channel in 0..3 {
        out[channel] = exact_srgb8(
            exact_linear(fg[channel]) * fa + exact_linear(bg[channel]) * ba * (1.0 - fa),
        );
    }
    out[3] = ((fa + ba * (1.0 - fa)) * 255.0).round() as u8;
    out
}

fn max_delta(a: [u8; 4], b: [u8; 4]) -> u8 {
    (0..4)
        .map(|channel| a[channel].abs_diff(b[channel]))
        .max()
        .unwrap()
}

const WHITE: [u8; 4] = [255, 255, 255, 255];
const BLACK: [u8; 4] = [0, 0, 0, 255];
const TRANSPARENT: [u8; 4] = [0, 0, 0, 0];

/// (name, foreground, background, coverage, pinned expected target value).
type Fixture = (&'static str, [u8; 4], [u8; 4], u8, [u8; 4]);

const FIXTURES: [Fixture; 8] = [
    ("white-on-black", WHITE, BLACK, 255, [255, 255, 255, 255]),
    ("black-on-white", BLACK, WHITE, 255, [0, 0, 0, 255]),
    ("white-on-black-uncovered", WHITE, BLACK, 0, [0, 0, 0, 255]),
    (
        "white-on-black-50%",
        WHITE,
        BLACK,
        128,
        [188, 188, 188, 255],
    ),
    (
        "black-on-white-50%",
        BLACK,
        WHITE,
        128,
        [187, 187, 187, 255],
    ),
    (
        "red-on-blue-50%",
        [255, 0, 0, 255],
        [0, 0, 255, 255],
        128,
        [188, 0, 187, 255],
    ),
    (
        "semitransparent-over-semitransparent",
        [255, 255, 255, 128],
        [0, 0, 255, 128],
        255,
        [188, 188, 225, 192],
    ),
    (
        "semitransparent-over-transparent",
        [255, 0, 0, 128],
        TRANSPARENT,
        255,
        [188, 0, 0, 128],
    ),
];

#[test]
fn reference_fixtures_match_exact_compositing_within_pinned_tolerance() {
    println!("policy={COLOR_POLICY}");
    for (name, fg, bg, coverage, pinned) in FIXTURES {
        let reference = reference_cell_pixel(fg, bg, Coverage::from_mask(coverage));
        let exact = exact_composite(fg, bg, coverage);
        let delta = max_delta(reference, exact);
        println!("fixture={name} reference={reference:?} exact={exact:?} delta={delta}");
        assert!(
            delta <= REFERENCE_MAX_CHANNEL_DELTA,
            "{name} exceeds tolerance"
        );
        assert_eq!(reference, pinned, "{name} pinned value changed");
        assert_eq!(
            composite_cell(fg, bg, Coverage::from_mask(coverage)).to_target_srgba8(),
            exact,
            "{name} single-pass composition is exact"
        );
    }
}

#[test]
fn coverage_and_gamma_are_each_applied_once() {
    // Full-coverage opaque foreground and uncovered opaque background are identities, so no
    // transfer function is applied twice anywhere along either path.
    for value in 0..=255u8 {
        let color = [value, value.wrapping_mul(7), 255 - value, 255];
        assert_eq!(reference_cell_pixel(color, BLACK, Coverage::FULL), color);
        assert_eq!(reference_cell_pixel(WHITE, color, Coverage::NONE), color);
    }
    // Coverage is linear: every mask level against black yields linear light equal to coverage,
    // within half an 8-bit sRGB step near full intensity.
    for mask in 0..=255u8 {
        let pixel = PremultipliedLinear::from_target_srgba8(reference_cell_pixel(
            WHITE,
            BLACK,
            Coverage::from_mask(mask),
        ));
        assert!(
            (pixel.red - f32::from(mask) / 255.0).abs() <= 0.005,
            "mask {mask}"
        );
        assert_eq!(pixel.alpha, 1.0);
    }
    // Coverage scales foreground alpha only; background alpha is never multiplied by it.
    let half = composite_cell([255, 0, 0, 0], [0, 0, 255, 200], Coverage::from_mask(128));
    assert_eq!(half.to_straight_srgba8(), [0, 0, 255, 200]);
}

#[test]
fn transparent_black_and_opacity_create_no_dark_fringe() {
    for coverage in [0, 1, 64, 128, 254, 255] {
        for bg in [WHITE, [200, 120, 40, 255], [30, 200, 90, 77]] {
            let stored = reference_cell_pixel(TRANSPARENT, bg, Coverage::NONE);
            assert_eq!(
                reference_cell_pixel(TRANSPARENT, bg, Coverage::from_mask(coverage)),
                stored,
                "transparent black darkens {bg:?} at coverage {coverage}"
            );
        }
    }
    let layer = PremultipliedLinear::from_straight_srgba8([255, 128, 0, 200], Coverage::FULL);
    let destination = PremultipliedLinear::from_straight_srgba8(WHITE, Coverage::FULL);
    assert_eq!(
        layer
            .with_opacity(Opacity::new(0.0).unwrap())
            .over(destination),
        destination
    );
    assert_eq!(layer.with_opacity(Opacity::OPAQUE), layer);
    let half = layer.with_opacity(Opacity::new(0.5).unwrap());
    assert_eq!(half.alpha, layer.alpha * 0.5);
    assert_eq!(half.red, layer.red * 0.5);
    // A half-opaque white layer over white stays white: no fringe from straight/premul mixing.
    let white_layer = PremultipliedLinear::from_straight_srgba8(WHITE, Coverage::FULL)
        .with_opacity(Opacity::new(0.5).unwrap());
    assert_eq!(
        white_layer.over(destination).to_target_srgba8(),
        [255, 255, 255, 255]
    );
    for invalid in [f32::NAN, f32::INFINITY, -0.01, 1.01] {
        assert_eq!(Opacity::new(invalid), None);
    }
}

#[test]
fn premultiplied_boundary_conversion_roundtrips() {
    for alpha in [1u8, 17, 128, 255] {
        for value in [0u8, 1, 64, 128, 200, 255] {
            let straight = [value, 255 - value, value / 2, alpha];
            let back = PremultipliedLinear::from_straight_srgba8(straight, Coverage::FULL)
                .to_straight_srgba8();
            assert_eq!(back[3], alpha);
            assert!(max_delta(back, straight) <= 1, "{straight:?} -> {back:?}");
        }
    }
    assert_eq!(
        PremultipliedLinear::from_straight_srgba8([255, 255, 255, 0], Coverage::FULL)
            .to_straight_srgba8(),
        [0; 4]
    );
}

fn ownership_trace(geometry: &CellGeometry) -> Vec<(u32, u32)> {
    let (width, height) = geometry.extent();
    (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .map(|(x, y)| geometry.cell_at_pixel(x, y).unwrap())
        .collect()
}

#[test]
fn fixed_grid_geometry_is_identical_for_300_frames_at_four_scales() {
    let grid = GridSize::new(5, 3);
    for policy in [PlacementPolicy::PixelSnapped, PlacementPolicy::Fractional] {
        for (cell_width, cell_height) in [(8, 12), (9, 13)] {
            for percent in SCALES {
                let scale = ScaleFactor::from_percent(percent).unwrap();
                let first =
                    CellGeometry::new(grid, cell_width, cell_height, scale, policy).unwrap();
                let trace = ownership_trace(&first);
                let spans: Vec<_> = (0..5).map(|column| first.column_pixels(column)).collect();
                for _ in 1..FRAMES {
                    let again =
                        CellGeometry::new(grid, cell_width, cell_height, scale, policy).unwrap();
                    assert_eq!(again, first);
                    assert_eq!(ownership_trace(&again), trace);
                    let again_spans: Vec<_> =
                        (0..5).map(|column| again.column_pixels(column)).collect();
                    assert_eq!(again_spans, spans);
                }
                // Neighbouring cells share an edge exactly: no gap, no overlap, no bleed.
                for column in 0..4 {
                    assert_eq!(
                        first.column_pixels(column).unwrap().end,
                        first.column_pixels(column + 1).unwrap().start
                    );
                }
                println!(
                    "policy={policy:?} cell={cell_width}x{cell_height} scale={percent}% extent={:?} spans={spans:?}",
                    first.extent()
                );
            }
        }
    }
}

#[test]
fn scale_change_produces_one_new_geometry() {
    let grid = GridSize::new(80, 25);
    let at = |percent| {
        CellGeometry::new(
            grid,
            9,
            13,
            ScaleFactor::from_percent(percent).unwrap(),
            PlacementPolicy::Fractional,
        )
        .unwrap()
    };
    assert_ne!(at(125), at(150));
    assert_eq!(at(150), at(150));
    assert_eq!(at(150).grid(), grid);
    assert_eq!(at(125).extent(), (900, 406));
}

#[test]
fn out_of_range_glyph_ids_are_rejected() {
    let budget = Budget::new(1024 * 1024, 1024 * 1024, 1_000_000);
    let token = CancellationToken::new();
    let id = GlyphTableId::new([7; 32]);
    let metadata = FrameMetadata::new(id, 1, 1, 0, 0);
    for glyph in [3, 4, u32::MAX] {
        assert_eq!(
            AsciiFrame::try_new(
                GridSize::new(1, 1),
                metadata,
                vec![AsciiCell::new(glyph, WHITE, BLACK)],
                3,
                &budget,
                &token,
            )
            .unwrap_err(),
            CoreError::Malformed(MalformedReason::GlyphIndexOutOfRange)
        );
    }
    // A frame valid for a larger table is rejected against the presenter's smaller table.
    let frame = AsciiFrame::try_new(
        GridSize::new(1, 1),
        metadata,
        vec![AsciiCell::new(5, WHITE, BLACK)],
        6,
        &budget,
        &token,
    )
    .unwrap();
    assert_eq!(
        validate_frame(&frame, id, 3, &budget, &token),
        Err(CoreError::Malformed(MalformedReason::GlyphIndexOutOfRange))
    );
}

#[test]
fn escape_and_control_input_is_not_a_glyph() {
    for input in ["\u{1b}[2J", "A\u{7}", "\u{9b}31m", "\r", "\u{7f}", "\u{0}"] {
        let error = GlyphRepertoire::new(input).unwrap_err();
        assert!(
            matches!(
                error,
                CoreError::Glyph {
                    reason: GlyphFailureReason::UnsupportedScalar,
                    ..
                }
            ),
            "{input:?} must be rejected, got {error:?}"
        );
    }
    // Printable escape-sequence text is only a set of ordinary glyph entries.
    let repertoire = GlyphRepertoire::new("[2J").unwrap();
    assert_eq!(repertoire.characters(), &['2', 'J', '[']);
}

#[test]
fn static_cpu_raster_follows_the_same_policy_exactly() {
    let table = table(8, 12);
    let glyph = glyph_index(&table, 'A');
    let cells: Vec<_> = FIXTURES
        .iter()
        .map(|(_, fg, bg, _, _)| AsciiCell::new(glyph, *fg, *bg))
        .collect();
    let fixture = frame(&table, GridSize::new(cells.len() as u32, 1), cells.clone());
    let raster = rasterize_static(&fixture, &table, &budget(), &CancellationToken::new()).unwrap();
    let mask = table.glyphs()[glyph as usize].mask();
    let width = raster.width() as usize;
    let mut partial = 0;
    for y in 0..raster.height() as usize {
        for x in 0..width {
            let cell = cells[x / 8];
            let coverage = mask[y * 8 + x % 8];
            partial += usize::from((1..255).contains(&coverage));
            let offset = (y * width + x) * 4;
            assert_eq!(
                raster.pixels()[offset..offset + 4],
                reference_cell_pixel(
                    cell.fg_srgba8(),
                    cell.bg_srgba8(),
                    Coverage::from_mask(coverage)
                ),
                "pixel ({x}, {y})"
            );
        }
    }
    assert!(partial > 0, "fixture glyph exercises partial coverage");
}

// ---- GPU evidence -----------------------------------------------------------------------------

fn native_device() -> (Arc<wgpu::Device>, Arc<wgpu::Queue>) {
    // Same backend selection as the `glyph_render` evidence procedure.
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
    println!(
        "adapter={:?}; shader={SHADER_REVISION}; os={} arch={}",
        adapter.get_info(),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let (device, queue) = pollster::block_on(adapter.request_device(
        &wgpu::DeviceDescriptor {
            label: Some("rnd-004 evidence"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults(),
        },
        None,
    ))
    .expect("native evidence requires a compatible device");
    (Arc::new(device), Arc::new(queue))
}

fn budget() -> Budget {
    Budget::new(32 * 1024 * 1024, 32 * 1024 * 1024, 20_000_000)
}

fn table(cell_width: u32, cell_height: u32) -> Arc<GlyphTable> {
    let font = synthetic_font::synthetic_font(false);
    let config = GlyphConfig::new(8.0, cell_width, cell_height, cell_height * 3 / 4).unwrap();
    let repertoire = GlyphRepertoire::new(" AB").unwrap();
    Arc::new(
        build_glyph_table(
            &font,
            &repertoire,
            &config,
            &budget(),
            &CancellationToken::new(),
        )
        .unwrap(),
    )
}

fn glyph_index(table: &GlyphTable, character: char) -> u32 {
    table
        .glyphs()
        .iter()
        .position(|glyph| glyph.character() == character)
        .unwrap() as u32
}

fn frame(table: &GlyphTable, size: GridSize, cells: Vec<AsciiCell>) -> AsciiFrame {
    AsciiFrame::try_new(
        size,
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
        cells,
        table.glyphs().len() as u32,
        &budget(),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn target_texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("rnd-004 target"),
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

fn padded_row(texture: &wgpu::Texture) -> u32 {
    (texture.width() * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT
}

/// One readback buffer per target, reused for every frame so the trace does not churn
/// driver allocations.
fn readback_buffer(device: &wgpu::Device, texture: &wgpu::Texture) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("rnd-004 readback"),
        size: u64::from(padded_row(texture)) * u64::from(texture.height()),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    })
}

/// Reads the target back as tightly packed RGBA8 rows.
fn read_pixels(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    buffer: &wgpu::Buffer,
) -> Vec<u8> {
    let row = texture.width() as usize * 4;
    let stride = padded_row(texture);
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("rnd-004 copy"),
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::ImageCopyBuffer {
            buffer,
            layout: wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: Some(texture.height()),
            },
        },
        texture.size(),
    );
    queue.submit(Some(encoder.finish()));
    let slice = buffer.slice(..);
    let (send, receive) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        send.send(result).unwrap();
    });
    let _ = device.poll(wgpu::Maintain::Wait);
    receive.recv().unwrap().expect("readback mapping succeeds");
    let mapped = slice.get_mapped_range();
    let mut pixels = Vec::with_capacity(row * texture.height() as usize);
    for y in 0..texture.height() as usize {
        pixels.extend_from_slice(&mapped[y * stride as usize..y * stride as usize + row]);
    }
    drop(mapped);
    buffer.unmap();
    pixels
}

#[test]
#[ignore = "requires a real offscreen wgpu adapter"]
fn presenter_matches_reference_compositing_fixtures() {
    let (device, queue) = native_device();
    let table = table(8, 12);
    let glyph = glyph_index(&table, 'A');
    let cells: Vec<_> = FIXTURES
        .iter()
        .map(|(_, fg, bg, _, _)| AsciiCell::new(glyph, *fg, *bg))
        .collect();
    let size = GridSize::new(cells.len() as u32, 1);
    let fixture = frame(&table, size, cells.clone());
    let mut renderer = Renderer::new(
        device.clone(),
        queue.clone(),
        table.clone(),
        budget(),
        Arc::new(CancellationToken::new()),
        DeviceStatus::new(),
    );
    let (width, height) = (size.columns() * 8, 12);
    let output = target_texture(&device, width, height);
    let readback = readback_buffer(&device, &output);
    assert_eq!(
        renderer.present(&fixture, &RenderTarget::texture(&output, 1, 1)),
        Ok(PresentOutcome::Presented { suboptimal: false })
    );
    let pixels = read_pixels(&device, &queue, &output, &readback);
    let mask = table.glyphs()[glyph as usize].mask();
    let (mut worst, mut sum, mut partial) = (0u8, 0u64, 0usize);
    for y in 0..height as usize {
        for x in 0..width as usize {
            let cell = cells[x / 8];
            let coverage = mask[y * 8 + x % 8];
            partial += usize::from((1..255).contains(&coverage));
            let expected = reference_cell_pixel(
                cell.fg_srgba8(),
                cell.bg_srgba8(),
                Coverage::from_mask(coverage),
            );
            let offset = (y * width as usize + x) * 4;
            let actual: [u8; 4] = pixels[offset..offset + 4].try_into().unwrap();
            let delta = max_delta(actual, expected);
            worst = worst.max(delta);
            sum += (0..4)
                .map(|channel| u64::from(actual[channel].abs_diff(expected[channel])))
                .sum::<u64>();
        }
    }
    let mean = sum as f64 / f64::from(width * height * 4);
    println!(
        "fixtures={} max_channel_delta={worst} mean_channel_delta={mean:.4} partial_coverage_pixels={partial}",
        FIXTURES.len()
    );
    assert!(worst <= GPU_MAX_CHANNEL_DELTA && mean <= GPU_MEAN_CHANNEL_DELTA);
}

#[test]
#[ignore = "requires a real offscreen wgpu adapter"]
fn presented_grid_is_identical_for_300_frames_at_four_scales() {
    let (device, queue) = native_device();
    let grid = GridSize::new(5, 3);
    let mut revision = 0u64;
    for (cell_width, cell_height) in [(8, 12), (9, 13)] {
        let table = table(cell_width, cell_height);
        let fingerprint = *table.fingerprint();
        let space = glyph_index(&table, ' ');
        let glyph_a = glyph_index(&table, 'A');
        let glyph_b = glyph_index(&table, 'B');
        // Opaque, widely separated backgrounds identify which cell owns each pixel.
        let identity_colors: Vec<[u8; 4]> = (0..15u8)
            .map(|index| [index * 17, 255 - index * 17, (index % 3) * 120, 255])
            .collect();
        let identity = frame(
            &table,
            grid,
            identity_colors
                .iter()
                .map(|bg| AsciiCell::new(space, WHITE, *bg))
                .collect(),
        );
        let glyphs = frame(
            &table,
            grid,
            (0..15u32)
                .map(|index| {
                    AsciiCell::new(
                        [glyph_a, glyph_b, space][index as usize % 3],
                        [255, 200, 40, 255 - index as u8 * 8],
                        [20, 40, 160, 128 + index as u8 * 8],
                    )
                })
                .collect(),
        );
        let mut renderer = Renderer::new(
            device.clone(),
            queue.clone(),
            table.clone(),
            budget(),
            Arc::new(CancellationToken::new()),
            DeviceStatus::new(),
        );
        for policy in [PlacementPolicy::PixelSnapped, PlacementPolicy::Fractional] {
            for percent in SCALES {
                let scale = ScaleFactor::from_percent(percent).unwrap();
                let geometry =
                    CellGeometry::new(grid, cell_width, cell_height, scale, policy).unwrap();
                let (width, height) = geometry.extent();
                let output = target_texture(&device, width, height);
                let readback = readback_buffer(&device, &output);
                let mut first_identity = None;
                let mut first_glyphs = None;
                for _ in 0..FRAMES {
                    for (source, first) in [
                        (&identity, &mut first_identity),
                        (&glyphs, &mut first_glyphs),
                    ] {
                        revision += 1;
                        assert_eq!(
                            renderer.present(source, &RenderTarget::texture(&output, 1, revision)),
                            Ok(PresentOutcome::Presented { suboptimal: false })
                        );
                        let pixels = read_pixels(&device, &queue, &output, &readback);
                        match first {
                            None => *first = Some(pixels),
                            Some(expected) => assert!(
                                *expected == pixels,
                                "{policy:?} {percent}% frame differs from the first frame"
                            ),
                        }
                    }
                }
                // Every pixel shows exactly its owning cell's background: no edge bleed.
                let pixels = first_identity.unwrap();
                for y in 0..height {
                    for x in 0..width {
                        let (column, row) = geometry.cell_at_pixel(x, y).unwrap();
                        let expected = identity_colors[(row * 5 + column) as usize];
                        let offset = ((y * width + x) * 4) as usize;
                        let actual: [u8; 4] = pixels[offset..offset + 4].try_into().unwrap();
                        assert!(
                            max_delta(actual, expected) <= 1,
                            "{policy:?} {percent}% pixel ({x}, {y}) expected cell ({column}, {row}) {expected:?}, got {actual:?}"
                        );
                    }
                }
                println!(
                    "cell={cell_width}x{cell_height} policy={policy:?} scale={percent}% extent={width}x{height} frames={FRAMES} identical=true"
                );
            }
        }
        // Scale changes only re-derive geometry: the font identity and its atlas are unchanged.
        assert_eq!(*table.fingerprint(), fingerprint);
        assert_eq!(renderer.stats().atlas_textures, 1);
    }
}
