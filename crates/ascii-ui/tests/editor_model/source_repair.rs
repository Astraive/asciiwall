//! UIX-005 evidence: Locate cancel/invalid/success, immutable-package variants, stale
//! completions, and missing or non-redistributable package fonts.
//!
//! Run with `cargo test -p ascii-ui --test editor_model -- --nocapture`.

use ascii_ui::editor::UiCommand;
use ascii_ui::library::{
    ExportFont, FontExportError, FontIssue, FontRepair, FontResolution, FontResolveError,
    FontRights, InvalidReason, MAX_BASENAME_CHARS, MediaKind, MissingSource, PACKAGE_FONT,
    PackageFont, PickedFile, RepairCommand, RepairError, RepairFlowError, RepairStage,
    SourceOrigin, SourceRepair, SubstituteReason, UNNAMED_FILE, ValidatedReplacement,
    display_basename,
};

const OLD_PATH: &str = r"C:\Users\alice\Pictures\Holiday 2026\beach.png";
const LAST_VALID: &str = "import:beach-v1";
const BUILTINS: &[&str] = &["builtin-mono", "builtin-block"];

fn missing_local() -> MissingSource {
    MissingSource::new(
        "src-7",
        OLD_PATH,
        MediaKind::Image,
        SourceOrigin::LocalReference,
        3,
    )
}

fn repair() -> SourceRepair {
    SourceRepair::new(missing_local(), Some(LAST_VALID.to_owned()))
}

fn picker_ticket(commands: &[RepairCommand]) -> u64 {
    match commands.last() {
        Some(RepairCommand::PickReplacement { ticket, kind }) => {
            assert_eq!(*kind, MediaKind::Image);
            *ticket
        }
        other => panic!("expected a picker request, got {other:?}"),
    }
}

fn assert_no_path_leak(text: &str) {
    for fragment in ["alice", "Pictures", "Holiday", "C:", "\\", "/"] {
        assert!(
            !text.contains(fragment),
            "`{fragment}` leaked into {text:?}"
        );
    }
}

fn trace(step: &str, commands: &[RepairCommand]) {
    println!("[UIX-005] {step}: {commands:?}");
}

fn replacement(kind: MediaKind) -> ValidatedReplacement {
    ValidatedReplacement {
        import_id: "import:beach-v2".into(),
        kind,
        basename: "beach-moved.png".into(),
    }
}

/// Drives Locate up to an in-flight inspection and returns its ticket.
fn inspecting(flow: &mut SourceRepair) -> u64 {
    let ticket = picker_ticket(&flow.locate().unwrap());
    let commands = flow.picker_closed(ticket, Some(PickedFile::new(41, "D:/moved/beach.png")));
    assert_eq!(
        commands,
        vec![RepairCommand::InspectReplacement {
            ticket,
            source_id: "src-7".into(),
            file_token: 41,
            expected: MediaKind::Image,
        }]
    );
    ticket
}

#[test]
fn missing_source_shows_only_its_basename() {
    let flow = repair();
    assert_eq!(flow.missing().basename(), "beach.png");
    let text = flow.announcement();
    println!("[UIX-005] announcement: {text}");
    assert!(text.contains("`beach.png`"));
    assert!(text.contains("Locate"));
    assert!(text.contains("current wallpaper stays"));
    assert_no_path_leak(&text);
    assert_no_path_leak(&format!("{:?}", flow.missing()));

    assert_eq!(display_basename("/home/bob/clips/run.mp4"), "run.mp4");
    assert_eq!(display_basename("C:\\a\\b\\"), "b");
    assert_eq!(display_basename("evil\u{202e}gnp.exe"), "evilgnp.exe");
    assert_eq!(display_basename("line\nbreak.png"), "linebreak.png");
    assert_eq!(display_basename("\\\\"), UNNAMED_FILE);
    let long = format!("{}.png", "x".repeat(500));
    assert_eq!(display_basename(&long).chars().count(), MAX_BASENAME_CHARS);
}

#[test]
fn locate_cancel_leaves_reference_and_wallpaper_unchanged() {
    let mut flow = repair();
    let commands = flow.locate().unwrap();
    trace("locate", &commands);
    assert_eq!(
        commands.len(),
        1,
        "Locate only opens the single-file picker"
    );
    let ticket = picker_ticket(&commands);

    let commands = flow.picker_closed(ticket, None);
    trace("picker cancelled", &commands);
    assert!(commands.is_empty(), "cancel inspects and saves nothing");
    assert_eq!(flow.stage(), &RepairStage::Missing);
    assert_eq!(flow.visible(), Some(LAST_VALID));
    assert_eq!(flow.missing().revision(), 3);
    assert_eq!(flow.missing().source_id(), "src-7");

    // Cancel while the picker is open from the app side also changes nothing.
    let ticket = picker_ticket(&flow.locate().unwrap());
    assert!(flow.cancel().is_empty());
    assert!(
        flow.picker_closed(ticket, Some(PickedFile::new(9, "late.png")))
            .is_empty(),
        "a picker result after cancel is not inspected"
    );
    assert_eq!(flow.stale_ignored(), 1);
}

#[test]
fn invalid_replacements_are_categorized_and_never_retried() {
    let cases = [
        (RepairError::MissingFile, "no longer exists"),
        (
            RepairError::InvalidReplacement(InvalidReason::Unsupported),
            "not supported",
        ),
        (
            RepairError::InvalidReplacement(InvalidReason::Rejected(
                "truncated header in C:\\Users\\alice\\Pictures\\Holiday 2026\\beach.png".into(),
            )),
            "truncated header",
        ),
        (RepairError::PermissionDenied, "not allowed to read"),
        (
            RepairError::FontIncompatible(FontIssue::PackageFontIncompatible),
            "font cannot be used",
        ),
    ];
    let mut actions = Vec::new();
    for (error, expected) in cases {
        let mut flow = repair();
        let ticket = inspecting(&mut flow);
        let commands = flow.inspection_finished(ticket, Err(error.clone()));
        trace(&format!("inspection failed ({expected})"), &commands);
        assert!(
            commands.is_empty(),
            "a failure saves and re-imports nothing"
        );
        let RepairStage::Failed(shown) = flow.stage().clone() else {
            panic!("expected failure stage");
        };
        assert!(shown.message().contains(expected), "{}", shown.message());
        assert_no_path_leak(&shown.message());
        assert_no_path_leak(&flow.announcement());
        assert_eq!(flow.visible(), Some(LAST_VALID));
        assert_eq!(flow.missing().revision(), 3);
        actions.push(shown.action());

        // The same completion again is ignored, and nothing happens until the user Locates.
        assert!(flow.inspection_finished(ticket, Err(error)).is_empty());
        assert_eq!(flow.stale_ignored(), 1);
        let again = flow.locate().unwrap();
        assert!(matches!(
            again.as_slice(),
            [RepairCommand::PickReplacement { .. }]
        ));
    }
    assert!(actions.contains(&"Locate another file"));
    assert!(actions.contains(&"Use a built-in font"));
    assert!(actions.iter().any(|action| action.contains("permissions")));
}

#[test]
fn replacement_of_another_media_kind_is_invalid() {
    let mut flow = repair();
    let ticket = inspecting(&mut flow);
    let commands = flow.inspection_finished(ticket, Ok(replacement(MediaKind::Video)));
    assert!(commands.is_empty());
    assert_eq!(
        flow.stage(),
        &RepairStage::Failed(RepairError::InvalidReplacement(
            InvalidReason::KindChanged {
                expected: MediaKind::Image,
                found: MediaKind::Video,
            }
        ))
    );
    assert_eq!(flow.visible(), Some(LAST_VALID));
}

#[test]
fn only_a_validated_replacement_updates_the_local_reference() {
    let mut flow = repair();
    let ticket = inspecting(&mut flow);
    assert_eq!(flow.visible(), Some(LAST_VALID), "kept while validating");
    assert!(flow.announcement().contains("Checking `beach.png`"));
    assert_no_path_leak(&flow.announcement());

    let commands = flow.inspection_finished(ticket, Ok(replacement(MediaKind::Image)));
    trace("inspection ok", &commands);
    assert_eq!(
        commands,
        vec![RepairCommand::UpdateLocalReference {
            ticket,
            source_id: "src-7".into(),
            expected_revision: 3,
            import_id: "import:beach-v2".into(),
        }]
    );
    assert_eq!(flow.visible(), Some(LAST_VALID), "kept until saved");

    // A save failure (for example a stale revision) leaves everything as it was.
    flow.repair_failed(ticket, RepairError::PermissionDenied);
    assert_eq!(flow.visible(), Some(LAST_VALID));
    assert!(matches!(flow.stage(), RepairStage::Failed(_)));

    let ticket = inspecting(&mut flow);
    flow.inspection_finished(ticket, Ok(replacement(MediaKind::Image)));
    flow.repair_saved(ticket, "import:beach-v2");
    assert_eq!(flow.visible(), Some("import:beach-v2"));
    assert!(matches!(flow.stage(), RepairStage::Repaired { .. }));
    assert_eq!(flow.locate(), Err(RepairFlowError::AlreadyRepaired));

    let ui: Vec<UiCommand> = commands.into_iter().map(UiCommand::from).collect();
    assert!(matches!(
        ui.as_slice(),
        [UiCommand::Repair(
            RepairCommand::UpdateLocalReference { .. }
        )]
    ));
}

#[test]
fn immutable_package_source_is_repaired_as_a_local_variant() {
    let missing = MissingSource::new(
        "pkg-src-1",
        "assets/loop.webm",
        MediaKind::Video,
        SourceOrigin::ImmutablePackage {
            package_id: "org.example.waves".into(),
            version: "1.2.0".into(),
        },
        8,
    );
    let mut flow = SourceRepair::new(missing, None);
    let ticket = match flow.locate().unwrap().as_slice() {
        [RepairCommand::PickReplacement { ticket, kind }] => {
            assert_eq!(*kind, MediaKind::Video);
            *ticket
        }
        other => panic!("{other:?}"),
    };
    flow.picker_closed(ticket, Some(PickedFile::new(5, "loop.webm")));
    let commands = flow.inspection_finished(
        ticket,
        Ok(ValidatedReplacement {
            import_id: "import:loop".into(),
            kind: MediaKind::Video,
            basename: "loop.webm".into(),
        }),
    );
    trace("immutable package repair", &commands);
    assert_eq!(
        commands,
        vec![RepairCommand::CreateRepairVariant {
            ticket,
            package_id: "org.example.waves".into(),
            version: "1.2.0".into(),
            source_id: "pkg-src-1".into(),
            import_id: "import:loop".into(),
        }]
    );
}

#[test]
fn cancelled_or_superseded_inspections_are_ignored() {
    let mut flow = repair();
    let first = inspecting(&mut flow);
    assert_eq!(
        flow.cancel(),
        vec![RepairCommand::CancelInspection { ticket: first }]
    );
    assert!(
        flow.inspection_finished(first, Ok(replacement(MediaKind::Image)))
            .is_empty()
    );
    assert_eq!(flow.stage(), &RepairStage::Missing);

    let second = inspecting(&mut flow);
    let relocate = flow.locate().unwrap();
    trace("locate during inspection", &relocate);
    assert_eq!(
        relocate[0],
        RepairCommand::CancelInspection { ticket: second }
    );
    assert!(
        flow.inspection_finished(second, Ok(replacement(MediaKind::Image)))
            .is_empty()
    );
    assert_eq!(flow.stale_ignored(), 2);
    assert_eq!(flow.visible(), Some(LAST_VALID));
}

fn package_font(present: bool, compatible: bool, redistributable: bool) -> PackageFont {
    PackageFont {
        name: "Waves Mono".into(),
        rights: FontRights {
            license: "OFL-1.1".into(),
            notice: "Waves Mono (c) 2026 Example Foundry".into(),
            redistributable,
        },
        present,
        compatible,
    }
}

#[test]
fn missing_declared_package_font_falls_back_visibly_and_export_needs_approval() {
    let mut fonts = FontRepair::new(PACKAGE_FONT, BUILTINS, None, "builtin-mono").unwrap();
    assert_eq!(
        fonts.resolution(),
        &FontResolution::Substituted {
            requested: PACKAGE_FONT.into(),
            effective: "builtin-mono".into(),
            issue: FontIssue::PackageFontNotDeclared,
        }
    );
    let notice = fonts.notice().expect("substitution is visible");
    println!("[UIX-005] font notice: {notice}");
    assert!(notice.contains("does not declare a font"));
    assert!(notice.contains("builtin-mono"));
    assert_eq!(
        fonts.error(),
        Some(RepairError::FontIncompatible(
            FontIssue::PackageFontNotDeclared
        ))
    );
    assert_eq!(
        fonts.use_builtin_fallback(),
        Some(RepairCommand::SetFontOverride {
            face: "builtin-mono".into()
        })
    );

    let prompt = fonts
        .export()
        .expect_err("substitute export needs approval");
    println!("[UIX-005] export prompt: {}", prompt.message());
    assert_eq!(
        prompt.reason,
        SubstituteReason::Unavailable(FontIssue::PackageFontNotDeclared)
    );
    let command = fonts.approve_substitute(&prompt).unwrap();
    trace("approved substitute", std::slice::from_ref(&command));
    assert_eq!(
        command,
        RepairCommand::ExportFont(ExportFont::ApprovedSubstitute {
            requested: PACKAGE_FONT.into(),
            builtin: "builtin-mono".into(),
            reason: SubstituteReason::Unavailable(FontIssue::PackageFontNotDeclared),
            notice: String::new(),
        })
    );
    assert_eq!(
        fonts.approve_substitute(&prompt),
        Err(FontExportError::StaleApproval),
        "approval is single use"
    );

    // Declining leaves nothing to approve.
    let prompt = fonts.export().unwrap_err();
    fonts.decline_substitute();
    assert_eq!(
        fonts.approve_substitute(&prompt),
        Err(FontExportError::StaleApproval)
    );
}

#[test]
fn declared_package_font_problems_are_distinguished() {
    for (font, issue) in [
        (
            package_font(false, true, true),
            FontIssue::PackageFontMissing,
        ),
        (
            package_font(true, false, true),
            FontIssue::PackageFontIncompatible,
        ),
    ] {
        let fonts = FontRepair::new(PACKAGE_FONT, BUILTINS, Some(font), "builtin-block").unwrap();
        assert_eq!(fonts.resolution().effective(), "builtin-block");
        assert_eq!(fonts.error(), Some(RepairError::FontIncompatible(issue)));
        assert!(fonts.notice().unwrap().contains(issue.reason()));
    }
    for (face, issue) in [
        ("builtin-fancy", FontIssue::UnapprovedFont),
        (
            "C:\\Windows\\Fonts\\consola.ttf",
            FontIssue::InvalidIdentifier,
        ),
    ] {
        let fonts = FontRepair::new(face, BUILTINS, None, "builtin-mono").unwrap();
        assert_eq!(fonts.error(), Some(RepairError::FontIncompatible(issue)));
    }
    assert_eq!(
        FontRepair::new(PACKAGE_FONT, BUILTINS, None, "system-arial").unwrap_err(),
        FontResolveError::FallbackNotApproved
    );
    assert_eq!(
        FontRepair::new("builtin-mono", BUILTINS, None, PACKAGE_FONT).unwrap_err(),
        FontResolveError::FallbackNotApproved
    );
}

#[test]
fn exported_package_font_keeps_rights_or_needs_approved_substitute() {
    let mut fonts = FontRepair::new(
        PACKAGE_FONT,
        BUILTINS,
        Some(package_font(true, true, true)),
        "builtin-mono",
    )
    .unwrap();
    assert!(fonts.notice().is_none());
    assert!(fonts.use_builtin_fallback().is_none());
    assert_eq!(
        fonts.export(),
        Ok(RepairCommand::ExportFont(ExportFont::PackageAsset {
            name: "Waves Mono".into(),
            license: "OFL-1.1".into(),
            notice: "Waves Mono (c) 2026 Example Foundry".into(),
        }))
    );

    let mut restricted = FontRepair::new(
        PACKAGE_FONT,
        BUILTINS,
        Some(package_font(true, true, false)),
        "builtin-mono",
    )
    .unwrap();
    let prompt = restricted.export().unwrap_err();
    assert_eq!(prompt.reason, SubstituteReason::NotRedistributable);
    assert!(prompt.message().contains("license"));
    assert_eq!(
        restricted.approve_substitute(&prompt).unwrap(),
        RepairCommand::ExportFont(ExportFont::ApprovedSubstitute {
            requested: PACKAGE_FONT.into(),
            builtin: "builtin-mono".into(),
            reason: SubstituteReason::NotRedistributable,
            notice: "Waves Mono (c) 2026 Example Foundry".into(),
        })
    );

    let mut builtin = FontRepair::new("builtin-block", BUILTINS, None, "builtin-mono").unwrap();
    assert_eq!(
        builtin.export(),
        Ok(RepairCommand::ExportFont(ExportFont::BuiltIn {
            face: "builtin-block".into()
        }))
    );
}

/// Structural guard: the repair model cannot scan, hash or reach the network. It has no
/// filesystem, process or network calls, and the crate has no media, library or HTTP dependency.
#[test]
fn repair_model_has_no_scan_hash_or_network_reach() {
    let root = env!("CARGO_MANIFEST_DIR");
    let source = std::fs::read_to_string(format!("{root}/src/library.rs")).unwrap();
    let code: String = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    for forbidden in [
        "std::fs",
        "read_dir",
        "std::net",
        "std::process",
        "std::env",
        "walkdir",
        "glob",
        "sha2",
        "Sha256",
        "Hasher",
        "PathBuf",
        "http",
    ] {
        assert!(
            !code.contains(forbidden),
            "library.rs uses forbidden `{forbidden}`"
        );
    }
    let manifest = std::fs::read_to_string(format!("{root}/Cargo.toml")).unwrap();
    let dependencies: String = manifest
        .split("[dev-dependencies]")
        .next()
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    for forbidden in [
        "ascii-media",
        "ascii-library",
        "ascii-platform",
        "reqwest",
        "ureq",
        "walkdir",
        "sha2",
    ] {
        assert!(
            !dependencies.contains(forbidden),
            "ascii-ui must not depend on {forbidden}"
        );
    }
}
