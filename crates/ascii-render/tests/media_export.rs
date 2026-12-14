//! Clip and animated-video producers inside the VID-014 transaction (VID-012/VID-013/VID-014).
//!
//! Fixture: the in-repo synthetic TrueType font at 8x12 px cells (`support::synthetic_font`),
//! repertoire `" █⠁"`, and a 4x3 grid whose glyph and colors are a fixed function of the frame
//! index (`frame_cells`). No external assets or I/O beyond a temporary directory.

mod support;

use std::cell::Cell;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, CancellationToken, Error, FrameMetadata, GlyphTableId, GridSize,
};
use ascii_media::{
    DecodeLimits, DecodeResources, VideoContainer, VideoEncodeCapabilityError, decode_animation,
    parse_ascii_clip,
};
use ascii_render::commit::{
    ExportAdmission, ExportFailure, ExportReceipt, ExportRequest, FailureOutcome, FailureReason,
    LocalCommitter, TargetKind, export,
};
use ascii_render::{
    AnimatedContainer, AsciiFrameSequence, ClipExportProducer, SequenceExportSpec,
    VideoExportError, VideoExportProducer, rasterize_static,
};
use support::synthetic_font::synthetic_font;

const BUDGET: Budget = Budget::new(1 << 22, 1 << 24, 1 << 24);
const GRID: (u32, u32) = (4, 3);
const EXISTING: &[u8] = b"existing destination bytes";

fn table() -> GlyphTable {
    build_glyph_table(
        &synthetic_font(),
        &GlyphRepertoire::new(" █⠁").unwrap(),
        &GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
        &BUDGET,
        &CancellationToken::new(),
    )
    .unwrap()
}

fn frame_cells(table: &GlyphTable, index: u64) -> AsciiFrame {
    let glyphs = table.glyphs().len() as u64;
    let cells = (0..u64::from(GRID.0 * GRID.1))
        .map(|cell| {
            let glyph = ((cell + index) % glyphs) as u32;
            let shade = ((index * 40 + cell * 9) % 256) as u8;
            AsciiCell::new(glyph, [255, shade, 64, 255], [0, 0, 32 + shade / 4, 255])
        })
        .collect();
    AsciiFrame::try_new(
        GridSize::new(GRID.0, GRID.1),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), index, 0, 0, 0),
        cells,
        table.glyphs().len() as u32,
        &BUDGET,
        &CancellationToken::new(),
    )
    .unwrap()
}

/// Deterministic sequence with optional fault injection.
struct Sequence<'a> {
    table: &'a GlyphTable,
    frames: u64,
    next: u64,
    cancel_at: Option<(u64, &'a CancellationToken)>,
    wrong_grid_at: Option<u64>,
    rendered: &'a Cell<u64>,
}

impl<'a> Sequence<'a> {
    fn new(table: &'a GlyphTable, frames: u64, rendered: &'a Cell<u64>) -> Self {
        Self {
            table,
            frames,
            next: 0,
            cancel_at: None,
            wrong_grid_at: None,
            rendered,
        }
    }
}

impl AsciiFrameSequence for Sequence<'_> {
    fn frame_count(&self) -> u64 {
        self.frames
    }

    fn grid(&self) -> (u32, u32) {
        GRID
    }

    fn frame(&mut self, index: u64, cancel: &CancellationToken) -> Result<AsciiFrame, Error> {
        assert_eq!(index, self.next, "frames are pulled strictly in order");
        self.next += 1;
        if let Some((at, token)) = self.cancel_at
            && at == index
        {
            token.cancel();
        }
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        self.rendered.set(self.rendered.get() + 1);
        if self.wrong_grid_at == Some(index) {
            let cells = vec![AsciiCell::new(0, [255; 4], [0, 0, 0, 255]); 2];
            return AsciiFrame::try_new(
                GridSize::new(2, 1),
                FrameMetadata::new(GlyphTableId::new(*self.table.fingerprint()), index, 0, 0, 0),
                cells,
                self.table.glyphs().len() as u32,
                &BUDGET,
                cancel,
            );
        }
        Ok(frame_cells(self.table, index))
    }
}

fn spec(rate: (u32, u32)) -> SequenceExportSpec {
    SequenceExportSpec {
        frame_rate: rate,
        source_digest: [7; 32],
        algorithm: "test sequence v1".to_owned(),
        limitations: vec!["Live interaction is not retained.".to_owned()],
    }
}

fn run(
    producer: &dyn ascii_render::commit::ExportProducer,
    destination: &Path,
    overwrite: bool,
    cancel: &CancellationToken,
) -> Result<ExportReceipt, ExportFailure> {
    export(
        &ExportRequest {
            destination: destination.to_owned(),
            overwrite,
            producer,
            committer: &LocalCommitter,
            admission: &ExportAdmission::new(1),
            max_output_bytes: 64 << 20,
        },
        cancel,
    )
}

fn only_entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn clip_producer<'a>(
    sequence: Sequence<'a>,
    table: &'a GlyphTable,
) -> ClipExportProducer<'a, Sequence<'a>> {
    ClipExportProducer::new(
        sequence,
        table,
        spec((30_000, 1001)),
        Arc::new(CancellationToken::new()),
        16 << 20,
    )
}

#[test]
fn clip_export_commits_a_reopenable_deterministic_clip() {
    let table = table();
    let dir = tempfile::tempdir().unwrap();
    let rendered = Cell::new(0);
    let first = run(
        &clip_producer(Sequence::new(&table, 6, &rendered), &table),
        &dir.path().join("a.ascii-clip"),
        false,
        &CancellationToken::new(),
    )
    .unwrap();
    let second = run(
        &clip_producer(Sequence::new(&table, 6, &rendered), &table),
        &dir.path().join("b.ascii-clip"),
        false,
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(rendered.get(), 12, "each frame rendered once per export");
    assert_eq!(first.target, TargetKind::Clip);
    assert_eq!(
        first.output_digest, second.output_digest,
        "byte-identical clips"
    );
    assert_eq!(first.grid, Some(GRID));
    assert_eq!(first.font_fingerprint, Some(*table.fingerprint()));
    assert_eq!(first.source_digest, [7; 32]);
    assert_eq!(first.validation.reader, "ascii-clip reader");
    assert!(
        first
            .limitations
            .iter()
            .any(|note| note.contains("interaction"))
    );

    let bytes = fs::read(dir.path().join("a.ascii-clip")).unwrap();
    assert_eq!(bytes.len() as u64, first.output_bytes);
    let clip = parse_ascii_clip(&bytes).unwrap();
    assert_eq!(clip.frames().len(), 6);
    assert_eq!(clip.glyphs(), [' ', '⠁', '█']);
    for (index, frame) in clip.frames().iter().enumerate() {
        let expected = frame_cells(&table, index as u64);
        for (cell, source) in frame.cells().iter().zip(expected.cells()) {
            assert_eq!(cell.glyph_index(), source.glyph());
        }
    }
    assert_eq!(only_entries(dir.path()), ["a.ascii-clip", "b.ascii-clip"]);
}

#[test]
fn clip_export_failures_preserve_existing_output_and_clean_staging() {
    let table = table();
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("out.ascii-clip");
    fs::write(&destination, EXISTING).unwrap();
    let rendered = Cell::new(0);

    let cancel = CancellationToken::new();
    let mut sequence = Sequence::new(&table, 8, &rendered);
    sequence.cancel_at = Some((3, &cancel));
    let failure = run(
        &clip_producer(sequence, &table),
        &destination,
        true,
        &cancel,
    )
    .unwrap_err();
    assert_eq!(failure.outcome, FailureOutcome::Canceled);
    assert!(!failure.committed && failure.existing_output_preserved);

    let mut sequence = Sequence::new(&table, 8, &rendered);
    sequence.wrong_grid_at = Some(5);
    let failure = run(
        &clip_producer(sequence, &table),
        &destination,
        true,
        &CancellationToken::new(),
    )
    .unwrap_err();
    assert_eq!(failure.outcome, FailureOutcome::Failed);
    assert!(matches!(failure.reason, FailureReason::Producer(_)));

    let failure = run(
        &clip_producer(Sequence::new(&table, 2, &rendered), &table),
        &destination,
        false,
        &CancellationToken::new(),
    )
    .unwrap_err();
    assert!(matches!(failure.reason, FailureReason::DestinationExists));

    assert_eq!(fs::read(&destination).unwrap(), EXISTING);
    assert_eq!(only_entries(dir.path()), ["out.ascii-clip"]);
}

fn video_producer<'a>(
    sequence: Sequence<'a>,
    table: &'a GlyphTable,
    container: AnimatedContainer,
    rate: (u32, u32),
    canvas: Option<(u32, u32)>,
) -> VideoExportProducer<'a, Sequence<'a>> {
    VideoExportProducer::new(
        sequence,
        table,
        container,
        spec(rate),
        canvas,
        BUDGET,
        64 << 20,
    )
}

fn import(bytes: &[u8]) -> ascii_media::Animation {
    let limits = DecodeLimits::new(
        Budget::new(1 << 24, 1 << 24, 1 << 24),
        DecodeResources::new(4, 1 << 26),
        1024,
        1024,
        1 << 24,
        1 << 24,
    );
    decode_animation(
        &mut std::io::Cursor::new(bytes),
        &limits,
        &CancellationToken::new(),
    )
    .unwrap()
}

#[test]
fn video_export_commits_gif_and_apng_that_decode_to_the_rendered_frames() {
    let table = table();
    let dir = tempfile::tempdir().unwrap();
    let rendered = Cell::new(0);
    for (container, name, reader) in [
        (
            AnimatedContainer::Apng,
            "out.apng",
            "png 0.18.0 APNG decoder",
        ),
        (AnimatedContainer::Gif, "out.gif", "gif 0.14.0 decoder"),
    ] {
        let destination = dir.path().join(name);
        let producer = video_producer(
            Sequence::new(&table, 5, &rendered),
            &table,
            container,
            (12, 1),
            None,
        );
        let receipt = run(&producer, &destination, false, &CancellationToken::new()).unwrap();
        assert_eq!(receipt.target, TargetKind::Video);
        assert_eq!(receipt.validation.reader, reader);
        assert!(
            receipt
                .validation
                .detail
                .starts_with("5 frames of 32x36 px")
        );
        assert!(receipt.backend.contains("no FFmpeg"));
        assert!(
            receipt
                .limitations
                .iter()
                .any(|note| note.contains("visual-only"))
        );
        assert!(
            receipt
                .limitations
                .iter()
                .any(|note| note.contains("baked"))
        );

        let bytes = fs::read(&destination).unwrap();
        let animation = import(&bytes);
        assert_eq!(animation.frames().len(), 5);
        for (index, frame) in animation.frames().iter().enumerate() {
            let raster = rasterize_static(
                &frame_cells(&table, index as u64),
                &table,
                &BUDGET,
                &CancellationToken::new(),
            )
            .unwrap();
            let image = frame.image();
            assert_eq!((image.width(), image.height()), (32, 36));
            let decoded: Vec<u8> = image
                .pixels()
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect();
            let source: Vec<u8> = raster
                .pixels()
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2]])
                .collect();
            if container == AnimatedContainer::Apng {
                assert_eq!(decoded, source, "APNG frame {index} is lossless");
            } else {
                let worst = decoded
                    .iter()
                    .zip(&source)
                    .map(|(a, b)| a.abs_diff(*b))
                    .max()
                    .unwrap();
                assert!(worst <= 24, "GIF frame {index} error {worst}");
            }
        }
        // Same recipe, same bytes.
        let again = run(
            &video_producer(
                Sequence::new(&table, 5, &rendered),
                &table,
                container,
                (12, 1),
                None,
            ),
            &dir.path().join(format!("again-{name}")),
            false,
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(again.output_digest, receipt.output_digest);
    }
}

#[test]
fn video_canvas_padding_and_cropping_are_disclosed() {
    let table = table();
    let dir = tempfile::tempdir().unwrap();
    let rendered = Cell::new(0);
    let receipt = run(
        &video_producer(
            Sequence::new(&table, 2, &rendered),
            &table,
            AnimatedContainer::Apng,
            (30_000, 1001),
            Some((40, 30)),
        ),
        &dir.path().join("padded.apng"),
        false,
        &CancellationToken::new(),
    )
    .unwrap();
    assert!(
        receipt
            .limitations
            .iter()
            .any(|note| note.contains("centered on a 40x30 px canvas"))
    );
    let animation = import(&fs::read(dir.path().join("padded.apng")).unwrap());
    let image = animation.frames()[0].image();
    assert_eq!((image.width(), image.height()), (40, 30));
    assert_eq!(
        &image.pixels()[..4],
        &[0, 0, 0, 255],
        "padding is opaque black"
    );
}

#[test]
fn unsupported_video_modes_fail_before_rendering_and_commit_nothing() {
    let table = table();
    let dir = tempfile::tempdir().unwrap();
    let rendered = Cell::new(0);
    let destination = dir.path().join("fast.gif");
    let failure = run(
        &video_producer(
            Sequence::new(&table, 4, &rendered),
            &table,
            AnimatedContainer::Gif,
            (60, 1),
            None,
        ),
        &destination,
        false,
        &CancellationToken::new(),
    )
    .unwrap_err();
    let FailureReason::Producer(error) = failure.reason else {
        panic!("capability failure expected");
    };
    let error = error.downcast::<VideoExportError>().unwrap();
    assert!(matches!(
        *error,
        VideoExportError::Capability(VideoEncodeCapabilityError::FrameRateUnsupported {
            container: VideoContainer::Gif,
            numerator: 60,
            denominator: 1,
        })
    ));
    assert_eq!(
        rendered.get(),
        0,
        "nothing rendered for an unsupported mode"
    );
    assert!(only_entries(dir.path()).is_empty());
}

#[test]
fn video_cancellation_preserves_existing_output() {
    let table = table();
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("out.gif");
    fs::write(&destination, EXISTING).unwrap();
    let rendered = Cell::new(0);
    let cancel = CancellationToken::new();
    let mut sequence = Sequence::new(&table, 6, &rendered);
    sequence.cancel_at = Some((2, &cancel));
    let failure = run(
        &video_producer(sequence, &table, AnimatedContainer::Gif, (10, 1), None),
        &destination,
        true,
        &cancel,
    )
    .unwrap_err();
    assert_eq!(failure.outcome, FailureOutcome::Canceled);
    assert_eq!(fs::read(&destination).unwrap(), EXISTING);
    assert_eq!(only_entries(dir.path()), ["out.gif"]);
}
