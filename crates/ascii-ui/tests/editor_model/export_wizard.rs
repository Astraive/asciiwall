//! UIX-007 contract: export review wizard, exact job-plan preview and cancellable batch receipts.
//!
//! The wizard is driven through `dispatch`; the "service" here validates by returning the plan it
//! received, and saves go through the real VID-014 transaction (`ascii_render::commit::export`
//! with `LocalCommitter`) into a temporary directory. Every file outcome is checked on disk:
//! committed bytes match the receipt digest, failed/canceled items leave no success-named file
//! and no `.asciiwall-export-` staging file, and existing files without consent are unchanged.

use super::synthetic_font;

use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, CancellationToken, FrameMetadata, GlyphTableId, GridSize,
};
use ascii_render::commit::{
    ExportAdmission, ExportProducer, ExportRequest, ExportSink, LocalCommitter, ProduceError,
    ProducedMetadata, TargetKind, ValidationReport, export,
};
use ascii_render::{AnsiColorMode, ExportTarget, TextExportProducer};
use ascii_ui::export::{
    AssetRole, BatchItem, BatchOptions, EXPORT_PHASES, ExportCapabilities, ExportCommand,
    ExportJobPlan, ExportMode, ExportPhase, ExportSource, ExportWarning, ExportWizard,
    FontSubstitution, ItemOutcome, LiveAssignment, MetadataCategory, MetadataField, NameError,
    OutputSettings, PlanIssue, RepresentationLoss, Rights, SavedOutput, SourceAsset, SourceOrigin,
    WizardAction, WizardError, WizardStep, batch_destinations, batch_task, export_task, run_batch,
    sanitize_stem,
};
use sha2::{Digest, Sha256};

const BUDGET: Budget = Budget::new(64_000_000, 64_000_000, 64_000_000);

fn sha(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn live() -> LiveAssignment {
    LiveAssignment {
        revision: 7,
        settings: OutputSettings {
            grid: (3, 2),
            resolution: (24, 24),
            fps: Some(30),
            duration: Some(Duration::from_secs(2)),
            color_mode: "full color".to_owned(),
        },
    }
}

fn asset(id: &str, role: AssetRole, bytes: u64, rights: Rights, original: bool) -> SourceAsset {
    SourceAsset {
        id: id.to_owned(),
        role,
        bytes,
        rights,
        original,
        resolved: true,
    }
}

fn cc_by() -> Rights {
    Rights::Redistributable {
        license: "CC-BY-4.0".to_owned(),
        attribution: "Fixture Author".to_owned(),
    }
}

fn source() -> ExportSource {
    ExportSource {
        origin: SourceOrigin::Package {
            id: "fixture.wall".to_owned(),
        },
        assets: vec![
            asset("font/mono", AssetRole::Font, 1_000, cc_by(), false),
            asset("media/hero.png", AssetRole::Image, 5_000, cc_by(), true),
            asset(
                "media/import.mp4",
                AssetRole::Video,
                90_000,
                Rights::LocalImportUncleared,
                true,
            ),
            asset(
                "media/stock.jpg",
                AssetRole::Image,
                7_000,
                Rights::NotRedistributable {
                    license: "stock license".to_owned(),
                },
                true,
            ),
        ],
        metadata: vec![
            field("grid.columns", MetadataCategory::Visual),
            field("provenance.base", MetadataCategory::Attribution),
            field("diagnostics.last-log", MetadataCategory::Diagnostics),
            field("library.recent-paths", MetadataCategory::PathHistory),
            field("host.machine-id", MetadataCategory::MachineIdentifier),
            field("rules.apps", MetadataCategory::AppRules),
            field("permissions.input", MetadataCategory::Permissions),
        ],
        font_substitutions: vec![FontSubstitution {
            requested: "Private Mono".to_owned(),
            used: "Fixture Mono".to_owned(),
            reason: "requested font is not redistributable".to_owned(),
        }],
        base_output_bytes: 400,
    }
}

fn field(key: &str, category: MetadataCategory) -> MetadataField {
    MetadataField {
        key: key.to_owned(),
        category,
    }
}

fn encoder() -> ExportCapabilities {
    ExportCapabilities {
        video_encoder: Some(("h264".to_owned(), "mp4".to_owned())),
        max_output_bytes: 0,
    }
}

fn wizard(capabilities: ExportCapabilities) -> ExportWizard {
    ExportWizard::open(source(), &live(), capabilities).expect("bounded fixture source")
}

/// The fake export service: validates by echoing the exact plan it received.
fn validate(wizard: &mut ExportWizard) -> ExportJobPlan {
    let commands = wizard.dispatch(WizardAction::Validate).unwrap();
    let [ExportCommand::ValidatePlan(plan)] = commands.as_slice() else {
        panic!("validate emits exactly one ValidatePlan: {commands:?}");
    };
    assert_eq!(*plan, wizard.plan(), "the command carries the wizard plan");
    wizard
        .dispatch(WizardAction::PlanValidated(plan.clone()))
        .unwrap();
    plan.clone()
}

fn next(wizard: &mut ExportWizard, expected: WizardStep) {
    wizard.dispatch(WizardAction::Next).unwrap();
    assert_eq!(wizard.step(), expected);
}

fn assert_local_only(commands: &[ExportCommand]) {
    for command in commands {
        assert!(ExportCommand::KINDS.contains(&command.kind()));
    }
}

#[test]
fn command_set_has_no_upload_share_or_assignment_command() {
    for kind in ExportCommand::KINDS {
        for forbidden in ["upload", "share", "publish", "network", "assign", "apply"] {
            assert!(!kind.contains(forbidden), "{kind} must not be {forbidden}");
        }
    }
    println!("UIX-007 export command kinds: {:?}", ExportCommand::KINDS);
}

#[test]
fn wizard_walks_review_order_and_preview_matches_service_snapshot() {
    let mut wizard = wizard(encoder());
    assert_eq!(wizard.step(), WizardStep::Mode);
    assert_eq!(wizard.mode(), ExportMode::PortableSource);
    assert!(wizard.originals().is_empty(), "originals start excluded");
    next(&mut wizard, WizardStep::Assets);
    next(&mut wizard, WizardStep::Rights);

    // A local import is never presented as cleared; only cleared assets carry attribution.
    let rights = wizard.plan().license_summary;
    assert_eq!(
        rights,
        vec!["font/mono: CC-BY-4.0; attribution: Fixture Author".to_owned()],
        "only contributing assets are summarized before originals are chosen"
    );
    next(&mut wizard, WizardStep::Originals);

    // A non-redistributable original cannot be selected.
    assert_eq!(
        wizard.dispatch(WizardAction::IncludeOriginal("media/stock.jpg".to_owned())),
        Err(WizardError::NotRedistributable(
            "media/stock.jpg".to_owned()
        ))
    );
    assert_eq!(
        wizard.dispatch(WizardAction::IncludeOriginal("font/mono".to_owned())),
        Err(WizardError::UnknownOriginal("font/mono".to_owned())),
        "required assets are not originals"
    );
    let before = wizard.plan().estimated_bytes;
    wizard
        .dispatch(WizardAction::IncludeOriginal("media/hero.png".to_owned()))
        .unwrap();
    wizard
        .dispatch(WizardAction::IncludeOriginal("media/import.mp4".to_owned()))
        .unwrap();
    let plan = wizard.plan();
    assert_eq!(
        plan.estimated_bytes,
        before + 5_000 + 90_000,
        "size consequence"
    );
    assert!(
        plan.license_summary
            .contains(&"media/import.mp4: local import; redistribution not cleared".to_owned())
    );
    let warnings = wizard.warnings();
    assert!(warnings.contains(&ExportWarning::OriginalIncluded {
        asset: "media/hero.png".to_owned(),
        bytes: 5_000,
        rights: "CC-BY-4.0; attribution: Fixture Author".to_owned(),
    }));
    assert!(warnings.contains(&ExportWarning::RightsNotCleared {
        asset: "media/import.mp4".to_owned(),
        rights: "local import; redistribution not cleared".to_owned(),
    }));
    // Decline the uncleared local original again.
    wizard
        .dispatch(WizardAction::ExcludeOriginal("media/import.mp4".to_owned()))
        .unwrap();
    assert!(
        !wizard
            .warnings()
            .iter()
            .any(|w| matches!(w, ExportWarning::RightsNotCleared { .. }))
    );
    next(&mut wizard, WizardStep::Privacy);

    // Private categories are excluded and listed; visual/attribution fields are not.
    let excluded = wizard.plan().excluded_metadata;
    assert_eq!(
        excluded,
        [
            "diagnostics.last-log",
            "library.recent-paths",
            "host.machine-id",
            "rules.apps",
            "permissions.input"
        ]
    );
    assert!(
        wizard
            .warnings()
            .contains(&ExportWarning::PrivateFieldsExcluded(excluded))
    );
    next(&mut wizard, WizardStep::Validate);

    // No preview until the service validated this exact plan.
    assert_eq!(wizard.preview(), None);
    assert_eq!(
        wizard.dispatch(WizardAction::Next),
        Err(WizardError::StepIncomplete(WizardStep::Validate))
    );
    let snapshot = validate(&mut wizard);
    let preview = wizard.preview().expect("validated plan has a preview");
    assert_eq!(preview, snapshot.preview_fields());
    let value = |label: &str| {
        preview
            .iter()
            .find(|(name, _)| *name == label)
            .map(|(_, value)| value.clone())
            .unwrap()
    };
    assert_eq!(value("Mode"), "portable source (.asciiwall)");
    assert_eq!(value("Source"), "package");
    assert_eq!(value("Grid"), "3 x 2 cells");
    assert_eq!(value("Resolution"), "n/a");
    assert_eq!(value("Frame rate"), "30 fps");
    assert_eq!(value("Duration"), "2000 ms");
    assert_eq!(value("Color"), "full color");
    assert_eq!(
        value("Included assets"),
        "font/mono 1000 B, media/hero.png (original) 5000 B"
    );
    assert_eq!(
        value("Estimated size"),
        format!("{} B", 400 + 1_000 + 5_000)
    );
    println!("UIX-007 exact preview: {preview:#?}");

    // An edit after validation makes the snapshot stale: the preview disappears and a late
    // service answer for the old plan is refused.
    wizard.dispatch(WizardAction::SetGrid(4, 2)).unwrap();
    assert_eq!(wizard.preview(), None);
    assert_eq!(
        wizard.dispatch(WizardAction::PlanValidated(snapshot)),
        Err(WizardError::StaleValidation)
    );
    // The export grid is a copy: the live assignment is unchanged.
    assert_eq!(*wizard.live(), live());
    assert_eq!(wizard.plan().grid, (4, 2));
}

#[test]
fn lossy_mode_change_is_explained_and_confirmed_before_it_applies() {
    let mut wizard = wizard(ExportCapabilities::default());
    wizard
        .dispatch(WizardAction::ChooseMode(ExportMode::BakedText))
        .unwrap();
    assert_eq!(wizard.mode(), ExportMode::PortableSource, "not applied yet");
    let (pending, losses) = wizard.pending_mode_change().unwrap();
    assert_eq!(pending, ExportMode::BakedText);
    assert!(losses.contains(&RepresentationLoss::ForegroundBackgroundRichness));
    assert!(
        RepresentationLoss::ForegroundBackgroundRichness
            .explanation()
            .contains("foreground and background")
    );
    assert_eq!(
        wizard.dispatch(WizardAction::Next),
        Err(WizardError::ModeChangePending)
    );
    wizard.dispatch(WizardAction::DeclineModeChange).unwrap();
    assert_eq!(wizard.mode(), ExportMode::PortableSource);

    wizard
        .dispatch(WizardAction::ChooseMode(ExportMode::BakedVideo))
        .unwrap();
    let (_, losses) = wizard.pending_mode_change().unwrap();
    assert_eq!(losses, vec![RepresentationLoss::EditableCharacterStructure]);
    wizard.dispatch(WizardAction::ConfirmModeChange).unwrap();
    assert_eq!(wizard.mode(), ExportMode::BakedVideo);
    let plan = wizard.plan();
    assert!(
        plan.included_assets.is_empty(),
        "baked output embeds no assets"
    );
    assert_eq!(plan.resolution, Some((24, 24)));
    // The unsupported encoder is explained before any destructive work.
    assert!(wizard.issues().contains(&PlanIssue::UnsupportedEncoder(
        "no usable video encoder is available on this system".to_owned()
    )));
    assert!(matches!(
        wizard.dispatch(WizardAction::Save),
        Err(WizardError::Blocked(_))
    ));

    // ANSI 16 discloses palette quantization; true color does not.
    assert!(
        ExportMode::BakedAnsi(AnsiColorMode::Ansi16)
            .losses()
            .contains(&RepresentationLoss::PaletteQuantization)
    );
    assert!(
        !ExportMode::BakedAnsi(AnsiColorMode::TrueColor)
            .losses()
            .contains(&RepresentationLoss::PaletteQuantization)
    );
    assert!(
        ExportMode::BakedPng
            .losses()
            .contains(&RepresentationLoss::EditableCharacterStructure)
    );
}

#[test]
fn unknown_duration_uses_phase_progress() {
    let mut live = live();
    live.settings.duration = None;
    let mut wizard = ExportWizard::open(source(), &live, encoder()).unwrap();
    wizard
        .dispatch(WizardAction::ChooseMode(ExportMode::BakedVideo))
        .unwrap();
    wizard.dispatch(WizardAction::ConfirmModeChange).unwrap();
    let plan = wizard.plan();
    let duration = plan
        .preview_fields()
        .into_iter()
        .find(|(label, _)| *label == "Duration")
        .unwrap()
        .1;
    assert_eq!(duration, "unknown");

    // One export reports named phases, never a duration-derived percentage.
    let mut task = export_task(1, &plan).unwrap();
    task.enter_phase(ExportPhase::Producing.index()).unwrap();
    assert_eq!(task.percent(), None);
    assert!(task.label().contains(EXPORT_PHASES[1]), "{}", task.label());
    assert!(task.can_cancel());

    // A batch measures only items it enumerated itself.
    let task = batch_task(2, 5).unwrap();
    assert_eq!(task.percent(), Some(0));
}

fn glyph_table() -> GlyphTable {
    build_glyph_table(
        &synthetic_font::synthetic_font(false),
        &GlyphRepertoire::new("BA ").expect("fixture repertoire"),
        &GlyphConfig::new(8.0, 8, 12, 9).expect("fixture geometry"),
        &Budget::new(1_000_000, 2_000_000, 2_000_000),
        &CancellationToken::new(),
    )
    .expect("synthetic font builds a table")
}

fn frame(table: &GlyphTable, columns: u32, rows: u32) -> AsciiFrame {
    let count = u32::try_from(table.glyphs().len()).unwrap();
    let cells = (0..columns * rows)
        .map(|index| AsciiCell::new(index % count, [255, 255, 255, 255], [0, 0, 0, 255]))
        .collect();
    AsciiFrame::try_new(
        GridSize::new(columns, rows),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 0, 0, 0, 0),
        cells,
        count,
        &BUDGET,
        &CancellationToken::new(),
    )
    .expect("fixture frame is valid")
}

fn staging_files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".asciiwall-export-"))
        })
        .collect()
}

/// The controller side of `RevalidateOutput`: rehash the saved file against the receipt.
fn revalidate_output(path: &Path, digest: &[u8; 32], bytes: u64) -> bool {
    let saved = fs::read(path).unwrap();
    saved.len() as u64 == bytes && sha(&saved) == *digest
}

fn file_digest(path: &Path) -> [u8; 32] {
    sha(&fs::read(path).unwrap())
}

#[test]
fn save_is_local_validated_and_protects_existing_destination() {
    let dir = tempfile::tempdir().unwrap();
    // Immutable package and original bytes that the export must not touch.
    let package = dir.path().join("fixture.asciiwall");
    let original = dir.path().join("hero.png");
    fs::write(&package, b"immutable package bytes").unwrap();
    fs::write(&original, b"original media bytes").unwrap();
    let package_before = file_digest(&package);
    let original_before = file_digest(&original);
    let destination = dir.path().join("wall.txt");
    fs::write(&destination, b"previous export").unwrap();

    let mut wizard = wizard(ExportCapabilities::default());
    let mut commands = Vec::new();
    commands.extend(
        wizard
            .dispatch(WizardAction::ChooseMode(ExportMode::BakedText))
            .unwrap(),
    );
    commands.extend(wizard.dispatch(WizardAction::ConfirmModeChange).unwrap());
    for step in [
        WizardStep::Assets,
        WizardStep::Rights,
        WizardStep::Originals,
        WizardStep::Privacy,
        WizardStep::Validate,
    ] {
        next(&mut wizard, step);
    }
    let plan = validate(&mut wizard);
    next(&mut wizard, WizardStep::Destination);
    wizard
        .dispatch(WizardAction::ChooseDestination {
            path: destination.clone(),
            exists: true,
        })
        .unwrap();
    assert!(wizard.overwrite_needed());
    assert_eq!(
        wizard.dispatch(WizardAction::Next),
        Err(WizardError::StepIncomplete(WizardStep::Destination)),
        "an existing destination blocks the page until consent"
    );

    // Warnings are shown and must be acknowledged before Save. Mode losses were acknowledged
    // by confirming the mode change.
    let pending = wizard.unacknowledged();
    assert!(
        pending
            .iter()
            .all(|w| !matches!(w, ExportWarning::ModeLoss(_)))
    );
    assert!(
        pending
            .iter()
            .any(|w| matches!(w, ExportWarning::FontSubstitution(_)))
    );
    assert!(
        pending
            .iter()
            .any(|w| matches!(w, ExportWarning::PrivateFieldsExcluded(_)))
    );
    assert_eq!(
        wizard.dispatch(WizardAction::Save),
        Err(WizardError::UnacknowledgedWarnings(pending.clone()))
    );
    for warning in pending {
        wizard.dispatch(WizardAction::Acknowledge(warning)).unwrap();
    }
    // Overwrite declined: Save is refused and the old bytes stay.
    assert_eq!(
        wizard.dispatch(WizardAction::Save),
        Err(WizardError::OverwriteNotApproved)
    );
    assert_eq!(fs::read(&destination).unwrap(), b"previous export");
    wizard.dispatch(WizardAction::ApproveOverwrite).unwrap();
    next(&mut wizard, WizardStep::Review);
    let save = wizard.dispatch(WizardAction::Save).unwrap();
    let [
        ExportCommand::SaveLocal {
            plan: saved_plan,
            destination: save_to,
            overwrite: true,
        },
    ] = save.as_slice()
    else {
        panic!("one local save with explicit overwrite: {save:?}");
    };
    assert_eq!(*saved_plan, plan, "Save carries the validated snapshot");
    commands.extend(save.clone());

    // Controller: run the real VID-014 transaction for the plan.
    let table = glyph_table();
    let frame = frame(&table, plan.grid.0, plan.grid.1);
    let producer = TextExportProducer::new(&frame, &table, ExportTarget::Text, &BUDGET);
    assert_eq!(producer.target(), saved_plan.mode.target());
    let admission = ExportAdmission::new(1);
    let receipt = export(
        &ExportRequest {
            destination: save_to.clone(),
            overwrite: true,
            producer: &producer,
            committer: &LocalCommitter,
            admission: &admission,
            max_output_bytes: 1 << 20,
        },
        &CancellationToken::new(),
    )
    .expect("text export commits");
    assert_eq!(receipt.grid, Some(plan.grid), "output grid equals the plan");
    assert!(receipt.replaced_existing);
    let revalidate = wizard
        .dispatch(WizardAction::Saved(SavedOutput::from(&receipt)))
        .unwrap();
    assert_eq!(wizard.step(), WizardStep::Done);
    let [
        ExportCommand::RevalidateOutput {
            path,
            output_digest,
            output_bytes,
        },
    ] = revalidate.as_slice()
    else {
        panic!("revalidation follows save: {revalidate:?}");
    };
    commands.extend(revalidate.clone());
    let matches = revalidate_output(path, output_digest, *output_bytes);
    assert!(matches);
    wizard.dispatch(WizardAction::Revalidated(matches)).unwrap();
    assert_eq!(wizard.revalidated(), Some(true));
    assert!(!revalidate_output(path, &[0; 32], receipt.output_bytes));

    assert_local_only(&commands);
    assert_eq!(
        file_digest(&package),
        package_before,
        "package bytes unchanged"
    );
    assert_eq!(
        file_digest(&original),
        original_before,
        "original bytes unchanged"
    );
    assert_eq!(*wizard.live(), live(), "live assignment unchanged");
    assert!(staging_files(dir.path()).is_empty());
    println!(
        "UIX-007 save receipt: {} bytes sha256={} via {:?}; commands={:?}",
        receipt.output_bytes,
        hex(&receipt.output_digest),
        receipt.validation.reader,
        commands.iter().map(ExportCommand::kind).collect::<Vec<_>>()
    );
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Fixture producer with scripted behavior.
#[derive(Clone, Copy)]
enum Script {
    /// Writes `bytes` and succeeds.
    Ok,
    /// Writes half its bytes, then the encoder fails.
    FailMidway,
    /// Writes half its bytes, then the user cancels the batch.
    CancelMidway,
    /// Reports a grid that differs from the plan.
    WrongGrid,
    /// Sleeps, then succeeds.
    Slow,
}

struct Scripted<'a> {
    target: TargetKind,
    bytes: Vec<u8>,
    script: Script,
    grid: (u32, u32),
    cancel: &'a CancellationToken,
}

#[derive(Debug)]
struct EncoderFailed;

impl std::fmt::Display for EncoderFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("fixture encoder failed")
    }
}

impl std::error::Error for EncoderFailed {}

impl ExportProducer for Scripted<'_> {
    fn target(&self) -> TargetKind {
        self.target
    }

    fn produce(
        &self,
        out: &mut dyn ExportSink,
        _cancel: &CancellationToken,
    ) -> Result<ProducedMetadata, ProduceError> {
        let half = self.bytes.len() / 2;
        match self.script {
            Script::FailMidway => {
                out.write_all(&self.bytes[..half])
                    .map_err(ProduceError::Io)?;
                return Err(ProduceError::Failed(Box::new(EncoderFailed)));
            }
            Script::CancelMidway => {
                out.write_all(&self.bytes[..half])
                    .map_err(ProduceError::Io)?;
                self.cancel.cancel();
                return Err(ProduceError::Cancelled);
            }
            Script::Slow => std::thread::sleep(Duration::from_millis(40)),
            Script::Ok | Script::WrongGrid => {}
        }
        out.write_all(&self.bytes).map_err(ProduceError::Io)?;
        let grid = if matches!(self.script, Script::WrongGrid) {
            (self.grid.0 + 1, self.grid.1)
        } else {
            self.grid
        };
        Ok(ProducedMetadata {
            source_digest: sha(&self.bytes),
            grid: Some(grid),
            algorithm: "fixture".to_owned(),
            backend: "fixture".to_owned(),
            ..ProducedMetadata::default()
        })
    }

    fn validate(
        &self,
        file: &mut fs::File,
        _metadata: &ProducedMetadata,
        _cancel: &CancellationToken,
    ) -> Result<ValidationReport, String> {
        let mut read = Vec::new();
        file.read_to_end(&mut read).map_err(|e| e.to_string())?;
        if read == self.bytes {
            Ok(ValidationReport {
                reader: "fixture reader",
                detail: format!("{} bytes", read.len()),
            })
        } else {
            Err("content differs".to_owned())
        }
    }
}

fn plan_for(mode: ExportMode) -> ExportJobPlan {
    let mut wizard = wizard(encoder());
    wizard.dispatch(WizardAction::ChooseMode(mode)).unwrap();
    if wizard.pending_mode_change().is_some() {
        wizard.dispatch(WizardAction::ConfirmModeChange).unwrap();
    }
    wizard.plan()
}

fn options(concurrency: usize, consent: &[PathBuf]) -> BatchOptions {
    BatchOptions {
        concurrency,
        max_output_bytes: 1 << 20,
        overwrite_consent: consent.iter().cloned().collect::<BTreeSet<_>>(),
    }
}

#[test]
fn mixed_batch_failure_and_cancel_keep_only_completed_valid_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let portable = plan_for(ExportMode::PortableSource);
    let text = plan_for(ExportMode::BakedText);
    let names = ["good", "broken", "kept", "canceled", "queued"];
    let plans = [&portable, &portable, &text, &portable, &text];
    let pairs: Vec<(&str, &ExportJobPlan)> = names.iter().copied().zip(plans).collect();
    let destinations = batch_destinations(dir.path(), &pairs).unwrap();
    fs::write(&destinations[2], b"existing user file").unwrap();

    let producer = |target, script| Scripted {
        target,
        bytes: b"0123456789abcdef".repeat(64),
        script,
        grid: (3, 2),
        cancel: &cancel,
    };
    let producers = [
        producer(TargetKind::Package, Script::Ok),
        producer(TargetKind::Package, Script::FailMidway),
        producer(TargetKind::Text, Script::Ok),
        producer(TargetKind::Package, Script::CancelMidway),
        producer(TargetKind::Text, Script::Ok),
    ];
    let items: Vec<BatchItem<'_>> = (0..5)
        .map(|index| BatchItem {
            name: names[index].to_owned(),
            plan: plans[index].clone(),
            destination: destinations[index].clone(),
            producer: &producers[index],
        })
        .collect();
    let receipt = run_batch(
        &items,
        &options(1, &[]),
        &encoder(),
        &LocalCommitter,
        &cancel,
    );
    println!("UIX-007 mixed batch receipt: {receipt:#?}");

    let outcomes: Vec<&ItemOutcome> = receipt.items.iter().map(|item| &item.outcome).collect();
    let ItemOutcome::Saved {
        path,
        output_digest,
        output_bytes,
        ..
    } = outcomes[0]
    else {
        panic!("first item saved: {:?}", outcomes[0]);
    };
    assert_eq!(file_digest(path), *output_digest);
    assert!(revalidate_output(path, output_digest, *output_bytes));
    assert!(
        matches!(outcomes[1], ItemOutcome::Failed { existing_preserved: false, reason } if reason.contains("fixture encoder failed"))
    );
    assert!(matches!(outcomes[2], ItemOutcome::Refused(why) if why.contains("overwrite consent")));
    assert_eq!(*outcomes[3], ItemOutcome::Canceled);
    assert_eq!(*outcomes[4], ItemOutcome::NotStarted);
    assert!(receipt.canceled);

    assert!(!destinations[1].exists(), "no success-named partial");
    assert_eq!(fs::read(&destinations[2]).unwrap(), b"existing user file");
    assert!(!destinations[3].exists(), "canceled item left no output");
    assert!(!destinations[4].exists());
    assert!(staging_files(dir.path()).is_empty(), "temporaries removed");
    let summary = receipt.summary();
    assert_eq!(summary["saved"], 1);
    assert_eq!(summary["failed"], 1);
    assert_eq!(summary["refused"], 1);
    assert_eq!(summary["canceled"], 1);
    assert_eq!(summary["not-started"], 1);
}

#[test]
fn batch_concurrency_is_bounded_and_overwrite_needs_per_item_consent() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let plan = plan_for(ExportMode::PortableSource);
    let names = ["a", "b", "c", "d", "e", "f"];
    let pairs: Vec<(&str, &ExportJobPlan)> = names.iter().map(|name| (*name, &plan)).collect();
    let destinations = batch_destinations(dir.path(), &pairs).unwrap();
    fs::write(&destinations[0], b"old a").unwrap();
    let producer = Scripted {
        target: TargetKind::Package,
        bytes: b"portable".to_vec(),
        script: Script::Slow,
        grid: (3, 2),
        cancel: &cancel,
    };
    let items: Vec<BatchItem<'_>> = destinations
        .iter()
        .zip(names)
        .map(|(destination, name)| BatchItem {
            name: name.to_owned(),
            plan: plan.clone(),
            destination: destination.clone(),
            producer: &producer,
        })
        .collect();
    let receipt = run_batch(
        &items,
        &options(2, &[destinations[0].clone()]),
        &encoder(),
        &LocalCommitter,
        &cancel,
    );
    assert_eq!(receipt.concurrency, 2);
    assert!(
        (1..=2).contains(&receipt.peak_running),
        "peak {}",
        receipt.peak_running
    );
    assert_eq!(receipt.summary()["saved"], 6);
    assert!(matches!(
        receipt.items[0].outcome,
        ItemOutcome::Saved {
            replaced_existing: true,
            ..
        }
    ));
    assert!(matches!(
        receipt.items[1].outcome,
        ItemOutcome::Saved {
            replaced_existing: false,
            ..
        }
    ));
    assert_eq!(fs::read(&destinations[0]).unwrap(), b"portable");

    // An oversized concurrency request is clamped.
    let receipt = run_batch(&[], &options(99, &[]), &encoder(), &LocalCommitter, &cancel);
    assert_eq!(receipt.concurrency, ascii_ui::export::MAX_BATCH_CONCURRENCY);
}

#[test]
fn output_that_differs_from_plan_is_never_committed() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let plan = plan_for(ExportMode::PortableSource);
    let wrong = Scripted {
        target: TargetKind::Package,
        bytes: b"portable".to_vec(),
        script: Script::WrongGrid,
        grid: plan.grid,
        cancel: &cancel,
    };
    let mismatched_kind = Scripted {
        target: TargetKind::Text,
        bytes: b"text".to_vec(),
        script: Script::Ok,
        grid: plan.grid,
        cancel: &cancel,
    };
    let video = plan_for(ExportMode::BakedVideo);
    let items = [
        BatchItem {
            name: "wrong grid".to_owned(),
            plan: plan.clone(),
            destination: dir.path().join("wrong.asciiwall"),
            producer: &wrong,
        },
        BatchItem {
            name: "wrong kind".to_owned(),
            plan: plan.clone(),
            destination: dir.path().join("kind.asciiwall"),
            producer: &mismatched_kind,
        },
        BatchItem {
            name: "no encoder".to_owned(),
            plan: video,
            destination: dir.path().join("clip.mp4"),
            producer: &wrong,
        },
    ];
    let receipt = run_batch(
        &items,
        &options(1, &[]),
        &ExportCapabilities::default(),
        &LocalCommitter,
        &cancel,
    );
    assert!(
        matches!(&receipt.items[0].outcome, ItemOutcome::Failed { reason, .. } if reason.contains("validated plan"))
    );
    assert!(
        matches!(&receipt.items[1].outcome, ItemOutcome::Refused(why) if why.contains("producer writes txt"))
    );
    assert!(
        matches!(&receipt.items[2].outcome, ItemOutcome::Refused(why) if why.contains("video encoder") || why.contains("producer"))
    );
    assert!(
        fs::read_dir(dir.path()).unwrap().next().is_none(),
        "nothing written"
    );
}

#[test]
fn destination_names_are_sanitized_and_unique() {
    assert_eq!(sanitize_stem("my/wall:paper").unwrap(), "my-wall-paper");
    assert_eq!(sanitize_stem("..\\..\\evil").unwrap(), "evil");
    assert_eq!(sanitize_stem("CON").unwrap(), "CON_");
    assert_eq!(sanitize_stem("nul.txt").unwrap(), "nul_.txt");
    assert_eq!(sanitize_stem(" / "), Err(NameError::Empty));
    assert!(sanitize_stem(&"x".repeat(500)).unwrap().len() <= 96);

    let portable = plan_for(ExportMode::PortableSource);
    let text = plan_for(ExportMode::BakedText);
    let ansi = plan_for(ExportMode::BakedAnsi(AnsiColorMode::Ansi256));
    let video = plan_for(ExportMode::BakedVideo);
    let dir = Path::new("out");
    let destinations = batch_destinations(
        dir,
        &[
            ("Wall", &portable),
            ("wall", &portable),
            ("Wall", &text),
            ("wall", &ansi),
            ("wall", &video),
        ],
    )
    .unwrap();
    assert_eq!(
        destinations,
        [
            dir.join("Wall.asciiwall"),
            dir.join("wall-2.asciiwall"),
            dir.join("Wall.txt"),
            dir.join("wall.ans"),
            dir.join("wall.mp4"),
        ]
    );
    let many: Vec<(&str, &ExportJobPlan)> = (0..65).map(|_| ("x", &text)).collect();
    assert_eq!(batch_destinations(dir, &many), Err(NameError::TooManyItems));
}
