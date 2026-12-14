//! UIX-008 evidence: allowlisted scene-defined controls, local variants that preserve base
//! identity, explicit preset sections and resolved portable variant export.
//!
//! Hostile descriptors are inert data: validation only parses and compares them, so a rejected
//! descriptor yields a structured error and no control or command.

use std::collections::BTreeSet;
use std::sync::Arc;

use ascii_config::{
    Constraints, EffectiveSettings, Preset, PresetLibrary, Provenance, Registry, SettingKey,
    SettingLayers, SettingScope, SettingSource, SettingValue, resolve_settings,
};
use ascii_core::MonitorId;
use ascii_ui::controls::{
    Availability, ControlInput, EffectiveExplanation, EntryError, SliderKey, SourceKind, Unit,
};
use ascii_ui::custom_controls::{
    CustomControl, CustomControlError, CustomTarget, MAX_SCENE_CONTROLS, SceneControlDescriptor,
    build_custom_controls, validate_descriptor, validate_scene_controls,
};
use ascii_ui::editor::{EditorAction, EditorModel, SavedAssignment, UiCommand};
use ascii_ui::variant::{
    AssetCandidate, AssetExclusion, AssetOrigin, AssetReview, BaseIdentity, InheritanceProblem,
    LOCAL_SECTION_TITLE, LocalVariant, OverrideDocument, PORTABLE_SECTION_TITLE, VariantError,
    export_variant, preset_sections, save_preset,
};
use sha2::{Digest, Sha256};

use super::{key, registry};

/// Test-side stand-in for the library's recorded archive hash.
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn identity(id: &str, version: &str, attribution: &str, bytes: &[u8]) -> BaseIdentity {
    BaseIdentity::new(id, version, &sha256_hex(bytes), attribution).unwrap()
}

fn fields(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

fn descriptor(pairs: &[(&str, &str)]) -> SceneControlDescriptor {
    SceneControlDescriptor::from_fields(&fields(pairs)).expect("descriptor parses")
}

/// A valid density control narrowed to 40..=200 columns in steps of 5.
fn density_fields() -> Vec<(&'static str, &'static str)> {
    vec![
        ("label", "Density"),
        ("target", "setting:grid.columns"),
        ("kind", "integer"),
        ("min", "40"),
        ("max", "200"),
        ("step", "5"),
        ("default", "80"),
        ("group", "Look"),
        ("help", "How many character columns the scene uses."),
    ]
}

fn effective(registry: &Registry, layers: &SettingLayers) -> EffectiveSettings {
    resolve_settings(registry, layers, &Constraints::default()).unwrap()
}

fn custom(registry: &Registry, pairs: &[(&str, &str)], layers: &SettingLayers) -> CustomControl {
    let valid = validate_descriptor(registry, &descriptor(pairs)).expect("valid descriptor");
    let mut controls = build_custom_controls(
        registry,
        &effective(registry, layers),
        SourceKind::Procedural,
        &BTreeSet::new(),
        &[valid],
    );
    assert_eq!(controls.len(), 1);
    controls.remove(0)
}

/// Case name, descriptor fields and the expected error shape.
type RejectionCase = (
    &'static str,
    Vec<(String, String)>,
    fn(&CustomControlError) -> bool,
);

fn first_key(registry: &Registry, scope: SettingScope) -> SettingKey {
    registry
        .descriptors()
        .find(|descriptor| descriptor.scope() == scope)
        .map(|descriptor| descriptor.key().clone())
        .unwrap_or_else(|| panic!("registry has a {scope:?} key"))
}

#[test]
fn valid_descriptor_becomes_bounded_typed_control_with_default_help_and_keyboard() {
    let registry = registry();
    let control = custom(&registry, &density_fields(), &SettingLayers::default());

    assert_eq!(
        control.target,
        CustomTarget::Setting(key("grid.columns")),
        "edits go to the built-in key"
    );
    assert_eq!(control.label, "Density");
    assert_eq!(control.group, "Look");
    assert_eq!(control.help, "How many character columns the scene uses.");
    assert_eq!(control.unit, Unit::Cells);
    assert_eq!(
        control.input,
        ControlInput::IntegerSlider { min: 40, max: 200 },
        "descriptor bounds intersect the registry range 32..=1024"
    );
    assert_eq!(control.step, Some(5.0));
    assert_eq!(control.default, SettingValue::Integer(80));
    assert_eq!(control.availability, Availability::Enabled);
    assert_eq!(control.explanation, EffectiveExplanation::Default);

    // The registry default (240) lies outside the scene range: it is shown, explained and never
    // rewritten; keyboard steps start from the nearest bound.
    assert_eq!(control.requested, SettingValue::Integer(240));
    assert!(control.requested_outside_range());
    assert!(!control.is_default());
    assert!(
        control
            .explain()
            .contains("outside this scene control's range")
    );
    assert_eq!(
        control.keyboard_value(SliderKey::Decrease),
        Some(SettingValue::Integer(195))
    );

    // Typed numeric alternative enforces the intersected bounds.
    assert_eq!(control.parse_entry("120"), Ok(SettingValue::Integer(120)));
    assert_eq!(
        control.parse_entry("300"),
        Err(EntryError::OutOfRange {
            min: 40.0,
            max: 200.0
        })
    );
    assert_eq!(control.parse_entry("lots"), Err(EntryError::NotANumber));

    // Same keyboard semantics as ordinary sliders, with the descriptor step.
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Session,
        key("grid.columns"),
        SettingValue::Integer(100),
    );
    let control = custom(&registry, &density_fields(), &layers);
    let keys = ["ArrowUp", "ArrowLeft", "PageUp", "PageDown", "Home", "End"];
    let values: Vec<_> = keys
        .iter()
        .map(|name| control.keyboard_value(SliderKey::from_key(name).unwrap()))
        .collect();
    assert_eq!(
        values,
        [105, 95, 150, 50, 40, 200].map(|value| Some(SettingValue::Integer(value)))
    );
    assert_eq!(
        control.explanation,
        EffectiveExplanation::Requested {
            source: SettingSource::Session
        }
    );

    // Reset writes the descriptor default; out-of-range edits are refused before the draft.
    assert!(matches!(
        control.reset(),
        Some(EditorAction::Edit { ref key, value: SettingValue::Integer(80) }) if key == "grid.columns"
    ));
    assert!(control.edit(SettingValue::Integer(500)).is_none());
    assert!(control.edit(SettingValue::Boolean(true)).is_none());
    println!(
        "UIX-008 control: {} [{}] {:?} step {:?} default {:?} help {:?}",
        control.label, control.group, control.input, control.step, control.default, control.help
    );
}

#[test]
fn node_parameter_bounds_intersect_registry_and_node_semantics() {
    let registry = registry();
    let speed = custom(
        &registry,
        &[
            ("label", "Swirl speed"),
            ("target", "node:time_scale"),
            ("kind", "number"),
            ("min", "-3"),
            ("max", "2"),
            ("default", "1.5"),
            ("help", "Scene node simulation speed."),
        ],
        &SettingLayers::default(),
    );
    assert_eq!(
        speed.target,
        CustomTarget::NodeParameter {
            parameter: "time_scale",
            key: key("scene.time-scale")
        }
    );
    // Node and registry minimum is 0, so -3 is clipped; the default step is 1/100 of the range.
    assert_eq!(
        speed.input,
        ControlInput::NumberSlider { min: 0.0, max: 2.0 }
    );
    assert_eq!(speed.step, Some(0.02));
    assert_eq!(speed.default, SettingValue::Number(1.5));
    assert_eq!(
        speed.group, "Scene",
        "missing group falls back to the scene group"
    );

    let particles = custom(
        &registry,
        &[
            ("label", "Particles"),
            ("target", "node:max_particles"),
            ("kind", "integer"),
            ("max", "50000"),
            ("help", "Particle budget."),
        ],
        &SettingLayers::default(),
    );
    assert_eq!(
        particles.input,
        ControlInput::IntegerSlider {
            min: 0,
            max: 20_000
        },
        "node limit MAX_PARTICLES caps the descriptor"
    );
    assert_eq!(particles.default, SettingValue::Integer(2_000));

    let motion = custom(
        &registry,
        &[
            ("label", "Motion"),
            ("target", "node:background_motion"),
            ("kind", "toggle"),
            ("default", "false"),
            ("help", "Animate the scene."),
        ],
        &SettingLayers::default(),
    );
    assert_eq!(motion.input, ControlInput::Toggle);
    assert_eq!(motion.step, None);
    assert_eq!(motion.keyboard_value(SliderKey::Increase), None);
}

#[test]
fn malformed_foreign_policy_and_executable_descriptors_are_rejected() {
    let registry = registry();
    let application_key = first_key(&registry, SettingScope::A);
    let assignment_key = first_key(&registry, SettingScope::O);
    let application_target = format!("setting:{application_key}");
    let assignment_target = format!("setting:{assignment_key}");

    let with = |changes: &[(&'static str, &'static str)]| {
        let mut pairs = density_fields();
        for (name, value) in changes {
            if let Some(slot) = pairs.iter_mut().find(|(field, _)| field == name) {
                slot.1 = value;
            } else {
                pairs.push((name, value));
            }
        }
        fields(&pairs)
    };
    let parse_or_validate = |pairs: Vec<(String, String)>| {
        SceneControlDescriptor::from_fields(&pairs)
            .and_then(|descriptor| validate_descriptor(&registry, &descriptor))
    };

    let cases: Vec<RejectionCase> = vec![
        (
            "application policy target",
            with(&[("target", Box::leak(application_target.into_boxed_str()))]),
            |error| {
                matches!(
                    error,
                    CustomControlError::PolicyTarget {
                        scope: SettingScope::A,
                        ..
                    }
                )
            },
        ),
        (
            "assignment target",
            with(&[("target", Box::leak(assignment_target.into_boxed_str()))]),
            |error| {
                matches!(
                    error,
                    CustomControlError::PolicyTarget {
                        scope: SettingScope::O,
                        ..
                    }
                )
            },
        ),
        (
            "unknown key",
            with(&[("target", "setting:grid.nonexistent")]),
            |error| matches!(error, CustomControlError::UnknownTarget { .. }),
        ),
        (
            "unknown node parameter",
            with(&[("target", "node:shader_source")]),
            |error| matches!(error, CustomControlError::UnknownTarget { .. }),
        ),
        (
            "raw path target",
            with(&[("target", "C:/Windows/System32/cmd.exe")]),
            |error| matches!(error, CustomControlError::UnknownTarget { .. }),
        ),
        (
            "portable key outside the core visual allowlist",
            with(&[("target", "setting:playback.loop-start-ms")]),
            |error| matches!(error, CustomControlError::NotAllowlisted { .. }),
        ),
        ("incompatible type", with(&[("kind", "number")]), |error| {
            matches!(error, CustomControlError::IncompatibleType { .. })
        }),
        (
            "inverted bounds",
            with(&[("min", "200"), ("max", "40")]),
            |error| matches!(error, CustomControlError::InvertedBounds { .. }),
        ),
        (
            "empty intersection",
            with(&[("min", "5000"), ("max", "6000"), ("default", "5500")]),
            |error| matches!(error, CustomControlError::EmptyIntersection { .. }),
        ),
        ("zero step", with(&[("step", "0")]), |error| {
            matches!(error, CustomControlError::InvalidStep { .. })
        }),
        ("negative step", with(&[("step", "-5")]), |error| {
            matches!(error, CustomControlError::InvalidStep { .. })
        }),
        (
            "fractional integer step",
            with(&[("step", "2.5")]),
            |error| matches!(error, CustomControlError::InvalidStep { .. }),
        ),
        ("non-finite bound", with(&[("max", "inf")]), |error| {
            matches!(error, CustomControlError::Malformed { .. })
        }),
        (
            "default outside range",
            with(&[("default", "20")]),
            |error| matches!(error, CustomControlError::InvalidDefault),
        ),
        (
            "native widget",
            with(&[("widget", "native-button")]),
            |error| matches!(error, CustomControlError::ExecutableDefinition { .. }),
        ),
        (
            "change handler",
            with(&[("on-change", "powershell -c Remove-Item ~ -Recurse")]),
            |error| matches!(error, CustomControlError::ExecutableDefinition { .. }),
        ),
        (
            "script",
            with(&[("script", "fetch('https://example.invalid')")]),
            |error| matches!(error, CustomControlError::ExecutableDefinition { .. }),
        ),
        (
            "permission prompt",
            with(&[("permission", "pointer-observation")]),
            |error| matches!(error, CustomControlError::ExecutableDefinition { .. }),
        ),
        ("webview kind", with(&[("kind", "webview")]), |error| {
            matches!(error, CustomControlError::ExecutableDefinition { .. })
        }),
        ("unsupported kind", with(&[("kind", "text")]), |error| {
            matches!(error, CustomControlError::UnsupportedKind { .. })
        }),
        ("unknown field", with(&[("color", "#ff0000ff")]), |error| {
            matches!(error, CustomControlError::UnknownField { .. })
        }),
        (
            "duplicate field",
            {
                let mut pairs = with(&[]);
                pairs.push(("max".to_owned(), "150".to_owned()));
                pairs
            },
            |error| matches!(error, CustomControlError::Malformed { .. }),
        ),
        (
            "missing help",
            with(&[])
                .into_iter()
                .filter(|(name, _)| name != "help")
                .collect(),
            |error| matches!(error, CustomControlError::Malformed { .. }),
        ),
        (
            "bidi override in help",
            with(&[("help", "Safe\u{202E}exe.txt")]),
            |error| matches!(error, CustomControlError::UnsafeText { field: "help" }),
        ),
        (
            "control character in label",
            with(&[("label", "Den\u{7}sity")]),
            |error| matches!(error, CustomControlError::UnsafeText { field: "label" }),
        ),
        (
            "oversized help",
            with(&[("help", Box::leak("x".repeat(400).into_boxed_str()))]),
            |error| matches!(error, CustomControlError::UnsafeText { field: "help" }),
        ),
        (
            "toggle with bounds",
            vec![
                ("label".to_owned(), "Motion".to_owned()),
                ("target".to_owned(), "node:background_motion".to_owned()),
                ("kind".to_owned(), "toggle".to_owned()),
                ("min".to_owned(), "0".to_owned()),
                ("help".to_owned(), "Animate.".to_owned()),
            ],
            |error| matches!(error, CustomControlError::BoundsNotAllowed),
        ),
    ];

    for (name, pairs, expected) in cases {
        let error = parse_or_validate(pairs).expect_err(name);
        assert!(expected(&error), "{name}: unexpected {error:?}");
        let message = error.to_string();
        assert!(
            !message.chars().any(char::is_control) && !message.contains('\u{202E}'),
            "{name}: message is plain text"
        );
        println!("UIX-008 rejected {name}: {message}");
    }
}

#[test]
fn scene_set_keeps_valid_controls_and_reports_each_rejection() {
    let registry = registry();
    let good = descriptor(&density_fields());
    let mut duplicate = good.clone();
    duplicate.label = "Density again".to_owned();
    let mut policy = good.clone();
    policy.target = format!("setting:{}", first_key(&registry, SettingScope::A));
    let mut inverted = good.clone();
    inverted.min = Some(300.0);
    inverted.max = Some(100.0);

    let scene = validate_scene_controls(&registry, &[good, duplicate, policy, inverted]);
    assert_eq!(scene.accepted.len(), 1);
    let rejected: Vec<usize> = scene.rejected.iter().map(|(index, _)| *index).collect();
    assert_eq!(rejected, [1, 2, 3]);
    assert!(matches!(
        scene.rejected[0].1,
        CustomControlError::DuplicateTarget { .. }
    ));

    let too_many = vec![descriptor(&density_fields()); MAX_SCENE_CONTROLS + 1];
    let scene = validate_scene_controls(&registry, &too_many);
    assert!(scene.accepted.is_empty());
    assert_eq!(scene.rejected[0].1, CustomControlError::TooManyControls);
}

fn output() -> MonitorId {
    MonitorId::new([0xC8; 16]).unwrap()
}

fn editor_with_package(registry: &Arc<Registry>) -> EditorModel {
    let mut editor = EditorModel::new(registry.clone(), Constraints::default());
    editor
        .dispatch(EditorAction::OutputsChanged(vec![(
            output(),
            SavedAssignment {
                content: "package:aurora@1.2.0".to_owned(),
                layers: SettingLayers::default(),
                revision: 1,
            },
        )]))
        .unwrap();
    editor
        .dispatch(EditorAction::SelectOutput(output()))
        .unwrap();
    editor
}

fn draft_value(editor: &EditorModel, name: &str) -> Option<SettingValue> {
    let layers = editor.draft().unwrap().settings().draft_layers();
    [SettingSource::Session, SettingSource::Assignment]
        .into_iter()
        .find_map(|source| layers.values(source).get(&key(name)).cloned())
}

#[test]
fn custom_control_edits_use_the_ordinary_generation_aware_draft_pipeline() {
    let registry = registry();
    let mut editor = editor_with_package(&registry);
    let control = custom(&registry, &density_fields(), &SettingLayers::default());

    // Keyboard step -> ordinary Edit action -> draft; nothing is applied or emitted.
    let next = control.keyboard_value(SliderKey::Home).unwrap();
    let commands = editor.dispatch(control.edit(next).unwrap()).unwrap();
    assert!(commands.is_empty(), "an edit only changes the draft");
    assert_eq!(
        draft_value(&editor, "grid.columns"),
        Some(SettingValue::Integer(40))
    );

    let first = editor.dispatch(EditorAction::Preview).unwrap();
    let Some(UiCommand::PreviewDraft {
        ticket: first_ticket,
        edits,
        ..
    }) = first.last()
    else {
        panic!("preview requested: {first:?}");
    };
    assert!(edits.iter().any(
        |edit| edit.key == key("grid.columns") && edit.value == Some(SettingValue::Integer(40))
    ));

    // Reset to the descriptor default, preview again: a newer generation retires the old one.
    editor.dispatch(control.reset().unwrap()).unwrap();
    let second = editor.dispatch(EditorAction::Preview).unwrap();
    assert!(second.contains(&UiCommand::CancelPreview {
        ticket: *first_ticket
    }));
    let Some(UiCommand::PreviewDraft {
        ticket: second_ticket,
        ..
    }) = second.last()
    else {
        panic!("second preview: {second:?}");
    };
    assert!(second_ticket > first_ticket);

    // Undo walks the same bounded history as ordinary controls.
    editor
        .dispatch(EditorAction::for_shortcut("Ctrl+Z").unwrap())
        .unwrap();
    assert_eq!(
        draft_value(&editor, "grid.columns"),
        Some(SettingValue::Integer(40))
    );
    println!("UIX-008 draft trace: {first:?} then {second:?}");
}

#[test]
fn saved_variant_preserves_base_identity_hash_and_keeps_package_bytes_unchanged() {
    let registry = registry();
    let package_bytes: Vec<u8> = b"AWPK signed package fixture v1.2.0 (inert test bytes)".to_vec();
    let before = package_bytes.clone();
    let base = identity(
        "org.example.aurora",
        "1.2.0",
        "Aurora by Example Studio, CC-BY-4.0",
        &package_bytes,
    );

    let mut editor = editor_with_package(&registry);
    let control = custom(&registry, &density_fields(), &SettingLayers::default());
    editor
        .dispatch(control.edit(SettingValue::Integer(120)).unwrap())
        .unwrap();
    let commands = editor
        .dispatch(EditorAction::SaveVariant("Aurora, denser".to_owned()))
        .unwrap();
    let [UiCommand::SaveVariant { name, values, .. }] = commands.as_slice() else {
        panic!("save variant command: {commands:?}");
    };

    let variant = LocalVariant::save(
        &registry,
        &PresetLibrary::default(),
        "local-variant-7f3a",
        name,
        base.clone(),
        None,
        values.clone(),
    )
    .unwrap();

    assert_eq!(package_bytes, before, "package bytes are only read");
    assert_eq!(variant.base().sha256(), sha256_hex(&before));
    assert_eq!(variant.base().package_id(), "org.example.aurora");
    assert_eq!(variant.base().version(), "1.2.0");
    assert_eq!(
        variant.base().attribution(),
        "Aurora by Example Studio, CC-BY-4.0"
    );
    assert_ne!(variant.base().sha256(), sha256_hex(b"tampered"));
    assert_eq!(
        variant.overrides().values().get(&key("grid.columns")),
        Some(&SettingValue::Integer(120)),
        "the override document is separate from the base"
    );
    assert_eq!(
        variant.overlay().get("grid.columns").map(String::as_str),
        Some("120")
    );

    // A local assignment value cannot be stored in the portable override document.
    let local = first_key(&registry, SettingScope::O);
    let local_default = registry.get(&local).unwrap().default().clone();
    assert_eq!(
        OverrideDocument::new(&registry, [(local.clone(), local_default)]),
        Err(VariantError::NotPortable(local))
    );
    assert_eq!(
        BaseIdentity::new("org.example.aurora", "1.2.0", "not-a-hash", "x"),
        Err(VariantError::InvalidHash)
    );
    assert!(matches!(
        BaseIdentity::new("C:\\Users\\me\\aurora", "1", &sha256_hex(b""), "x"),
        Err(VariantError::InvalidText(_))
    ));
    println!(
        "UIX-008 variant {} base {}@{} sha256 {}",
        variant.name(),
        variant.base().package_id(),
        variant.base().version(),
        variant.base().sha256()
    );
}

fn preset(id: &str, parent: Option<&str>) -> Preset {
    let preset = Preset::new(id, &format!("Preset {id}"), 1).unwrap();
    match parent {
        Some(parent) => preset.with_parent(parent),
        None => preset,
    }
}

#[test]
fn preset_sections_are_explicit_and_export_is_a_resolved_portable_snapshot() {
    let registry = registry();
    let local_key = first_key(&registry, SettingScope::O);
    let local_value = registry.get(&local_key).unwrap().default().clone();
    let mut presets = PresetLibrary::default();

    let mut root = preset("root-local-1", None).with_provenance(
        Provenance::new("org.example.aurora", "Aurora by Example Studio").unwrap(),
    );
    root.set_portable(key("playback.speed"), SettingValue::Number(2.0));
    root.set_portable(key("grid.columns"), SettingValue::Integer(64));
    save_preset(&mut presets, &registry, root).unwrap();
    let mut child = preset("child-local-2", Some("root-local-1"));
    child.set_portable(key("grid.columns"), SettingValue::Integer(96));
    child.set_local(local_key.clone(), local_value);
    save_preset(&mut presets, &registry, child).unwrap();

    let sections = preset_sections(&presets, "child-local-2").unwrap();
    assert_eq!(sections.portable_title, PORTABLE_SECTION_TITLE);
    assert_eq!(sections.local_title, LOCAL_SECTION_TITLE);
    assert!(sections.local.iter().any(|(key, _)| *key == local_key));
    assert!(!sections.portable.iter().any(|(key, _)| *key == local_key));
    assert_eq!(
        sections.inherits,
        ["Preset root-local-1", "Preset child-local-2"]
    );

    let base = identity(
        "org.example.aurora",
        "1.2.0",
        "Aurora by Example Studio",
        b"package",
    );
    let variant = LocalVariant::save(
        &registry,
        &presets,
        "local-variant-9",
        "Aurora calm",
        base,
        Some("child-local-2"),
        [(key("scene.time-scale"), SettingValue::Number(0.5))],
    )
    .unwrap();
    let assets = [
        AssetCandidate {
            path: "assets/fonts/mono.ttf".to_owned(),
            origin: AssetOrigin::BasePackage,
            redistributable: true,
        },
        AssetCandidate {
            path: "C:/Users/someone/Pictures/private.png".to_owned(),
            origin: AssetOrigin::UserShared,
            redistributable: true,
        },
        AssetCandidate {
            path: "../outside.png".to_owned(),
            origin: AssetOrigin::BasePackage,
            redistributable: true,
        },
        AssetCandidate {
            path: "assets/local-photo.jpg".to_owned(),
            origin: AssetOrigin::LocalOnly,
            redistributable: true,
        },
        AssetCandidate {
            path: "assets/licensed.otf".to_owned(),
            origin: AssetOrigin::BasePackage,
            redistributable: false,
        },
    ];
    let export = export_variant(&registry, &presets, &variant, &assets).unwrap();

    assert_eq!(
        export.values.get(&key("grid.columns")),
        Some(&SettingValue::Integer(96))
    );
    assert_eq!(
        export.values.get(&key("playback.speed")),
        Some(&SettingValue::Number(2.0)),
        "inherited value resolved into the snapshot"
    );
    assert_eq!(
        export.values.get(&key("scene.time-scale")),
        Some(&SettingValue::Number(0.5))
    );
    assert!(!export.values.contains_key(&local_key));
    assert_eq!(export.assets, ["assets/fonts/mono.ttf"]);
    let reasons: Vec<AssetExclusion> = export
        .excluded
        .iter()
        .map(|review| match review {
            AssetReview::Excluded { reason, .. } => *reason,
            AssetReview::Included(_) => unreachable!(),
        })
        .collect();
    assert_eq!(
        reasons,
        [
            AssetExclusion::LocalPath,
            AssetExclusion::LocalPath,
            AssetExclusion::NotShared,
            AssetExclusion::NotRedistributable
        ]
    );

    let manifest = export.manifest();
    for forbidden in [
        "local-variant-9",
        "root-local-1",
        "child-local-2",
        local_key.as_str(),
        "C:/",
        "Users",
        "..",
    ] {
        assert!(
            !manifest.contains(forbidden),
            "export leaks {forbidden}: {manifest}"
        );
    }
    assert!(manifest.contains("base = org.example.aurora@1.2.0"));
    assert!(manifest.contains(&format!("base-sha256 = {}", sha256_hex(b"package"))));
    assert!(manifest.contains("attribution = Aurora by Example Studio"));
    println!("UIX-008 export manifest:\n{manifest}");
}

#[test]
fn inheritance_cycle_depth_and_missing_parent_are_actionable_and_non_destructive() {
    let registry = registry();
    let mut presets = PresetLibrary::default();
    save_preset(&mut presets, &registry, preset("p1", None)).unwrap();
    for (id, parent) in [("p2", "p1"), ("p3", "p2"), ("p4", "p3")] {
        save_preset(&mut presets, &registry, preset(id, Some(parent))).unwrap();
    }

    // A fifth level exceeds the depth of four.
    let issue = save_preset(&mut presets, &registry, preset("p5", Some("p4"))).unwrap_err();
    assert_eq!(issue.problem, InheritanceProblem::TooDeep);
    assert!(issue.message.contains('4') && issue.message.contains("Nothing was changed"));
    assert_eq!(presets.len(), 4);
    assert!(presets.get("p5").is_none());

    // Re-parenting the root onto its own descendant would loop.
    let issue = save_preset(&mut presets, &registry, preset("p1", Some("p3"))).unwrap_err();
    assert_eq!(issue.problem, InheritanceProblem::Cycle);
    assert!(issue.message.contains("\"p3\"") && issue.message.contains("remove the parent"));
    assert_eq!(presets.get("p1").unwrap().parent(), None, "root unchanged");

    let issue = save_preset(&mut presets, &registry, preset("orphan", Some("gone"))).unwrap_err();
    assert_eq!(issue.problem, InheritanceProblem::MissingParent);
    assert!(issue.message.contains("\"gone\""));

    // A variant whose preset disappeared exports nothing rather than a dangling reference.
    let base = identity("org.example.aurora", "1.2.0", "Example", b"p");
    let variant = LocalVariant::save(
        &registry,
        &presets,
        "local-variant-3",
        "Deep",
        base.clone(),
        Some("p4"),
        [],
    )
    .unwrap();
    presets.remove("p4").unwrap();
    let error = export_variant(&registry, &presets, &variant, &[]).unwrap_err();
    let VariantError::Inheritance(issue) = &error else {
        panic!("inheritance error: {error:?}");
    };
    assert_eq!(issue.problem, InheritanceProblem::MissingParent);
    assert!(issue.message.contains("Choose another parent"));

    let error =
        LocalVariant::save(&registry, &presets, "v", "V", base, Some("p4"), []).unwrap_err();
    assert!(matches!(error, VariantError::Inheritance(_)));
    println!("UIX-008 inheritance: {error}");
}

#[test]
fn ordinary_sliders_share_the_keyboard_semantics() {
    let registry = registry();
    let effective = effective(&registry, &SettingLayers::default());
    let catalog = ascii_ui::controls::editor_registry().unwrap();
    let controls = ascii_ui::controls::build_controls(
        &catalog,
        &resolve_settings(&catalog, &SettingLayers::default(), &Constraints::default()).unwrap(),
        SourceKind::Raster,
        &BTreeSet::new(),
    )
    .unwrap();
    let columns = controls
        .iter()
        .find(|control| control.spec.key == "grid.columns")
        .unwrap();
    assert_eq!(columns.step(), Some(1.0));
    assert_eq!(
        columns.keyboard_value(SliderKey::PageIncrease),
        Some(SettingValue::Integer(250))
    );
    assert_eq!(
        columns.keyboard_value(SliderKey::End),
        Some(SettingValue::Integer(1024))
    );
    let custom = custom(&registry, &density_fields(), &SettingLayers::default());
    assert_eq!(
        effective.get(custom.key()).unwrap().requested(),
        &custom.requested,
        "a custom control reads the same resolved value as the ordinary control"
    );
}
