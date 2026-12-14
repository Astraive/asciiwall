//! Built-in [`ExportProducer`]s for text, ANSI and PNG exports (VID-014).
//!
//! Clip, video and `.asciiwall` package outputs plug into the same transaction through their own
//! producers; SVG stays disabled ([`crate::commit::TargetKind::Svg`]).

use std::cell::{Cell, RefCell};
use std::fs::File;

use ascii_convert::GlyphTable;
use ascii_core::{AsciiFrame, Budget, CancellationToken, Error as CoreError};
use sha2::{Digest, Sha256};

use crate::commit::{
    ExportProducer, ExportSink, ProduceError, ProducedMetadata, TargetKind, ValidationReport,
    read_bounded,
};
use crate::export::{AnsiColorMode, ExportTarget, export};
use crate::png_export::PngExportError;
use crate::renderer::{Error as RenderError, Renderer};

fn frame_digest(
    domain: &str,
    spec: &str,
    frame: &AsciiFrame,
    font_fingerprint: &[u8; 32],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update([0]);
    hasher.update(spec.as_bytes());
    hasher.update([0]);
    hasher.update(font_fingerprint);
    hasher.update(frame.size().columns().to_le_bytes());
    hasher.update(frame.size().rows().to_le_bytes());
    for cell in frame.cells() {
        hasher.update(cell.glyph().to_le_bytes());
        hasher.update(cell.fg_srgba8());
        hasher.update(cell.bg_srgba8());
    }
    hasher.finalize().into()
}

fn mode_name(target: ExportTarget) -> &'static str {
    match target {
        ExportTarget::Text => "text",
        ExportTarget::Ansi(AnsiColorMode::Ansi16) => "ansi16",
        ExportTarget::Ansi(AnsiColorMode::Ansi256) => "ansi256",
        ExportTarget::Ansi(AnsiColorMode::TrueColor) => "truecolor",
    }
}

/// Text or ANSI serialization of one frame.
pub struct TextExportProducer<'a> {
    frame: &'a AsciiFrame,
    glyph_table: &'a GlyphTable,
    target: ExportTarget,
    budget: &'a Budget,
}

impl<'a> TextExportProducer<'a> {
    /// Creates a producer; the frame is revalidated against `glyph_table` when it runs.
    #[must_use]
    pub const fn new(
        frame: &'a AsciiFrame,
        glyph_table: &'a GlyphTable,
        target: ExportTarget,
        budget: &'a Budget,
    ) -> Self {
        Self {
            frame,
            glyph_table,
            target,
            budget,
        }
    }
}

impl ExportProducer for TextExportProducer<'_> {
    fn target(&self) -> TargetKind {
        match self.target {
            ExportTarget::Text => TargetKind::Text,
            ExportTarget::Ansi(_) => TargetKind::Ansi,
        }
    }

    fn produce(
        &self,
        out: &mut dyn ExportSink,
        cancel: &CancellationToken,
    ) -> Result<ProducedMetadata, ProduceError> {
        let exported = export(
            self.frame,
            self.glyph_table,
            self.target,
            self.budget,
            cancel,
        )
        .map_err(|error| match error {
            crate::export::ExportError::Core(CoreError::Cancelled) => ProduceError::Cancelled,
            other => ProduceError::Failed(Box::new(other)),
        })?;
        out.write_all(exported.bytes()).map_err(ProduceError::Io)?;
        let mut limitations = vec![exported.loss_notice().to_owned()];
        limitations.extend(exported.terminal_appearance_notice().map(str::to_owned));
        let fingerprint = *self.glyph_table.fingerprint();
        Ok(ProducedMetadata {
            source_digest: frame_digest(
                "asciiwall-export-text-v1",
                mode_name(self.target),
                self.frame,
                &fingerprint,
            ),
            font_fingerprint: Some(fingerprint),
            grid: Some((self.frame.size().columns(), self.frame.size().rows())),
            algorithm: format!("ascii-render text export, mode {}", mode_name(self.target)),
            backend: "cpu serializer".to_owned(),
            limitations,
        })
    }

    fn validate(
        &self,
        file: &mut File,
        metadata: &ProducedMetadata,
        cancel: &CancellationToken,
    ) -> Result<ValidationReport, String> {
        let bytes = read_bounded(file, self.budget.max_frame_bytes(), cancel)?;
        let (columns, rows) = metadata.grid.ok_or("missing grid")?;
        let text = std::str::from_utf8(&bytes).map_err(|_| "output is not valid UTF-8")?;
        let ansi = matches!(self.target, ExportTarget::Ansi(_));
        let mut row_count = 0_u32;
        for line in text.split_inclusive('\n') {
            let line = line
                .strip_suffix('\n')
                .ok_or("final row is not LF-terminated")?;
            let visible = strip_sgr(line, ansi)?;
            if visible.chars().count() != columns as usize {
                return Err(format!("row {row_count} does not have {columns} columns"));
            }
            row_count += 1;
        }
        if row_count != rows {
            return Err(format!("expected {rows} rows, found {row_count}"));
        }
        Ok(ValidationReport {
            reader: "utf-8 grid reader",
            detail: format!("{rows} rows of {columns} columns, no stray control characters"),
        })
    }
}

fn strip_sgr(line: &str, allow_sgr: bool) -> Result<String, String> {
    let mut visible = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(character) = chars.next() {
        if character == '\u{1b}' {
            if !allow_sgr || chars.next() != Some('[') {
                return Err("unexpected escape sequence".to_owned());
            }
            loop {
                match chars.next() {
                    Some('m') => break,
                    Some(c) if c.is_ascii_digit() || c == ';' => {}
                    _ => return Err("malformed SGR sequence".to_owned()),
                }
            }
        } else if character.is_control() {
            return Err("unexpected control character".to_owned());
        } else {
            visible.push(character);
        }
    }
    Ok(visible)
}

/// PNG rendering of one frame through a dedicated [`Renderer`].
pub struct PngExportProducer<'a> {
    renderer: RefCell<&'a mut Renderer>,
    frame: &'a AsciiFrame,
    adapter: wgpu::AdapterInfo,
    expected_extent: Cell<Option<(u32, u32)>>,
    max_decoded_bytes: u64,
}

impl<'a> PngExportProducer<'a> {
    /// Creates a producer. `max_decoded_bytes` bounds validation memory.
    #[must_use]
    pub fn new(
        renderer: &'a mut Renderer,
        frame: &'a AsciiFrame,
        adapter: &wgpu::AdapterInfo,
        max_decoded_bytes: u64,
    ) -> Self {
        Self {
            renderer: RefCell::new(renderer),
            frame,
            adapter: adapter.clone(),
            expected_extent: Cell::new(None),
            max_decoded_bytes,
        }
    }
}

impl ExportProducer for PngExportProducer<'_> {
    fn target(&self) -> TargetKind {
        TargetKind::Png
    }

    fn produce(
        &self,
        out: &mut dyn ExportSink,
        _cancel: &CancellationToken,
    ) -> Result<ProducedMetadata, ProduceError> {
        let receipt = self
            .renderer
            .borrow_mut()
            .write_png_with_receipt(self.frame, &self.adapter, out)
            .map_err(|error| match error {
                PngExportError::Render(RenderError::Core(CoreError::Cancelled)) => {
                    ProduceError::Cancelled
                }
                PngExportError::Encode(png::EncodingError::IoError(error)) => {
                    ProduceError::Io(error)
                }
                other => ProduceError::Failed(Box::new(other)),
            })?;
        self.expected_extent
            .set(Some((receipt.width, receipt.height)));
        Ok(ProducedMetadata {
            source_digest: frame_digest(
                "asciiwall-export-png-v1",
                "srgb8-rgba",
                self.frame,
                &receipt.font_fingerprint,
            ),
            font_fingerprint: Some(receipt.font_fingerprint),
            grid: Some((receipt.columns, receipt.rows)),
            algorithm: format!(
                "{}; cell {}x{} px",
                receipt.renderer, receipt.cell_width, receipt.cell_height
            ),
            backend: receipt.backend,
            limitations: vec![receipt.fidelity_note.to_owned()],
        })
    }

    fn validate(
        &self,
        file: &mut File,
        _metadata: &ProducedMetadata,
        cancel: &CancellationToken,
    ) -> Result<ValidationReport, String> {
        let bytes = read_bounded(file, self.max_decoded_bytes, cancel)?;
        let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .map_err(|e| format!("not a decodable PNG: {e}"))?;
        let mut pixels = vec![0_u8; reader.output_buffer_size().ok_or("PNG size overflows")?];
        let info = reader
            .next_frame(&mut pixels)
            .map_err(|e| format!("PNG pixel data does not decode: {e}"))?;
        if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
            return Err("PNG is not 8-bit RGBA".to_owned());
        }
        if Some((info.width, info.height)) != self.expected_extent.get() {
            return Err("PNG dimensions differ from the rendered extent".to_owned());
        }
        Ok(ValidationReport {
            reader: "png decoder",
            detail: format!("{}x{} 8-bit RGBA decoded", info.width, info.height),
        })
    }
}
