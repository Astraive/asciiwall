//! UIX-006 evidence: policy, permission, display and effective-setting inspectors.
//! UIX-008 evidence: allowlisted scene controls, local variants and portable export
//! (`custom_params`).
//! UIX-002 evidence: revisioned drafts and output-targeted Apply (`draft_apply`).
//! UIX-005 evidence: Locate and font repair flows (`source_repair`).
//! UIX-004 evidence: offline library, import receipts, conflicts and safe removal
//! (`library_import`).
//! UIX-001 evidence: shell navigation, truthful status, offline first run, tray/close/relaunch,
//! error categories and phase-based progress (`shell`).
//! UIX-007 evidence: export review wizard, exact preview and batch receipts (`export_wizard`).
//!
//! Run with `cargo test -p ascii-ui --test editor_model -- --nocapture`.

use std::collections::BTreeMap;
use std::sync::Arc;

use ascii_config::{
    ConstraintReason, ConstraintRule, Constraints, EffectiveConstraint, PolicyCapabilities,
    Registry, SettingDescriptor, SettingKey, SettingLayers, SettingScope, SettingSource,
    SettingValue, conversion_descriptors, display_descriptors, effects_descriptors,
    export_descriptors, grid_font_descriptors, interaction_descriptors, later_control_descriptors,
    playback_scene, policy_descriptors, power_visibility_constraints, privacy_descriptors,
    resolve_settings, startup_recovery_diagnostics_descriptors, storage_library_descriptors,
    ui_descriptors,
};
use ascii_core::{MonitorFallbackMatch, MonitorId, MonitorIdentity};
use ascii_ui::capability::{
    CapabilityConfidence, CapabilityFact, CapabilityScope, CapabilityState, HostCapabilities,
};
use ascii_ui::displays::{
    AppRuleDescriptor, AppRules, AssignmentFact, AssignmentMode, DisplayError, DisplaysView,
    OutputFact, RuleError, RuleScope,
};
use ascii_ui::editor::{
    EditError, PreviewInput, ReactiveEffect, ReactiveFlow, ReactiveStage, SeparateAction,
    SettingsEditor, SideEffect, SideEffectError, SideEffects, SuggestionRejection, UiCommand,
    portable_values, screen_package_suggestions,
};
use ascii_ui::settings::{ControlState, Inspector, SettingsGroup, ValueSource};
use ascii_ui::{Navigation, Page};

/// Every domain descriptor set the application composes into its registry.
fn all_descriptors() -> Vec<SettingDescriptor> {
    let mut all: Vec<SettingDescriptor> = Vec::new();
    all.extend(conversion_descriptors().unwrap());
    all.extend(display_descriptors());
    all.extend(effects_descriptors().unwrap());
    all.extend(export_descriptors());
    all.extend(grid_font_descriptors().unwrap());
    all.extend(interaction_descriptors());
    all.extend(later_control_descriptors());
    all.extend(playback_scene::descriptors());
    all.extend(policy_descriptors().unwrap());
    all.extend(privacy_descriptors());
    all.extend(startup_recovery_diagnostics_descriptors());
    all.extend(storage_library_descriptors());
    all.extend(ui_descriptors());
    // Later controls and UI share accessibility keys; keep the first owner.
    let mut seen = std::collections::BTreeSet::new();
    all.retain(|descriptor| seen.insert(descriptor.key().clone()));
    all
}

fn registry() -> Arc<Registry> {
    Arc::new(Registry::new(all_descriptors()).expect("composed registry is valid"))
}

fn key(name: &str) -> SettingKey {
    SettingKey::new(name).unwrap()
}

fn fact(feature: &str, state: CapabilityState) -> CapabilityFact {
    CapabilityFact::new(
        feature,
        state,
        CapabilityConfidence::High,
        CapabilityScope::Session,
    )
    .unwrap()
}

/// All policy observers available, pointer observation denied by the user/OS.
fn pointer_denied() -> HostCapabilities {
    let mut caps = HostCapabilities::default();
    for feature in [
        "battery-state",
        "lock-state",
        "window-state",
        "window-rectangles",
    ] {
        caps.insert(fact(feature, CapabilityState::Available))
            .unwrap();
    }
    caps.insert(fact("pointer-position", CapabilityState::Denied))
        .unwrap();
    caps.insert(fact("pointer-buttons", CapabilityState::Denied))
        .unwrap();
    caps
}

fn monitor(seed: u8, x: i32) -> MonitorIdentity {
    MonitorIdentity::new(
        MonitorId::new([seed; 16]).unwrap(),
        MonitorFallbackMatch::new(x, 0, 1920, 1080).unwrap(),
    )
}

fn first_p_key(registry: &Registry, kind: fn(&SettingValue) -> bool) -> SettingKey {
    registry
        .descriptors()
        .find(|descriptor| {
            descriptor.scope() == SettingScope::P
                && kind(descriptor.default())
                && matches!(
                    ascii_ui::settings::control_state(descriptor, &HostCapabilities::default()),
                    ControlState::Editable | ControlState::CapabilityLimited(_)
                )
        })
        .expect("a portable control exists")
        .key()
        .clone()
}

#[test]
fn inspector_explains_every_registry_key_with_provenance() {
    let registry = registry();
    let effective = resolve_settings(
        &registry,
        &SettingLayers::default(),
        &Constraints::default(),
    )
    .unwrap();
    let inspector = Inspector::build(&registry, &effective, &pointer_denied());

    assert_eq!(inspector.controls().len(), registry.len());
    for descriptor in registry.descriptors() {
        let control = inspector
            .control(descriptor.key().as_str())
            .unwrap_or_else(|| panic!("{} is inspected", descriptor.key()));
        assert_eq!(control.source, ValueSource::Default);
        assert!(
            control.explain().starts_with("Requested "),
            "{}",
            control.explain()
        );
    }
    // Every Settings section named by the information architecture is populated.
    assert_eq!(
        inspector.settings_sections(),
        SettingsGroup::SETTINGS_SECTIONS.to_vec()
    );
    for group in [
        SettingsGroup::Displays,
        SettingsGroup::Editor,
        SettingsGroup::Later,
    ] {
        assert!(inspector.group(group).next().is_some(), "{group:?}");
    }
    println!(
        "inspected {} keys across {} settings sections",
        inspector.controls().len(),
        inspector.settings_sections().len()
    );
}

#[test]
fn effective_caps_explain_rule_and_preserve_the_original_request() {
    let registry = registry();
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        key("power.battery-fps"),
        SettingValue::Integer(30),
    );
    let mut constraints = Constraints::default();
    constraints.set_with_rule(
        key("power.battery-fps"),
        EffectiveConstraint::AtMost {
            value: SettingValue::Integer(10),
            reason: ConstraintReason::PowerPolicy,
        },
        ConstraintRule::new("pwr-001.low-battery", None).unwrap(),
    );
    let capped = resolve_settings(&registry, &layers, &constraints).unwrap();
    let inspector = Inspector::build(&registry, &capped, &pointer_denied());
    let control = inspector.control("power.battery-fps").unwrap();
    assert_eq!(control.source, ValueSource::Application);
    assert_eq!(control.requested, SettingValue::Integer(30));
    assert_eq!(control.effective, SettingValue::Integer(10));
    let applied = control.override_rule.as_ref().unwrap();
    assert_eq!(applied.reason, ConstraintReason::PowerPolicy);
    assert_eq!(applied.rule.as_deref(), Some("pwr-001.low-battery"));
    let text = control.explain();
    assert!(
        text.contains("Requested 30") && text.contains("effective 10"),
        "{text}"
    );
    assert!(
        text.contains("pwr-001.low-battery") && text.contains("power policy"),
        "{text}"
    );
    assert_eq!(inspector.overridden().count(), 1);

    // Policy clears: the original request returns without any rewrite.
    let cleared = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    let control = Inspector::build(&registry, &cleared, &pointer_denied())
        .control("power.battery-fps")
        .cloned()
        .unwrap();
    assert_eq!(control.effective, SettingValue::Integer(30));
    assert!(control.override_rule.is_none());
}

#[test]
fn one_missing_observer_limits_only_its_controls_and_names_the_feature() {
    let registry = registry();
    let mut caps = pointer_denied();
    caps.insert(fact("battery-state", CapabilityState::Unsupported))
        .unwrap();
    let constraints = power_visibility_constraints(PolicyCapabilities {
        battery_state: false,
        ..PolicyCapabilities::all()
    });
    let effective = resolve_settings(&registry, &SettingLayers::default(), &constraints).unwrap();
    let inspector = Inspector::build(&registry, &effective, &caps);

    let battery = inspector.control("power.on-battery").unwrap();
    let ControlState::CapabilityLimited(limit) = &battery.state else {
        panic!("battery control is limited: {:?}", battery.state);
    };
    assert_eq!(limit.feature(), "battery-state");
    assert_eq!(limit.state(), CapabilityState::Unsupported);
    assert_eq!(limit.confidence(), CapabilityConfidence::High);
    assert_eq!(limit.scope(), CapabilityScope::Session);
    let applied = battery.override_rule.as_ref().unwrap();
    assert_eq!(applied.rule.as_deref(), Some("cfg-011.battery-state"));
    assert_eq!(applied.missing_capability.as_deref(), Some("battery-state"));
    assert!(
        battery
            .explain()
            .contains("`battery-state` is not supported")
    );

    // Unrelated performance/power controls stay editable.
    for name in [
        "performance.profile",
        "power.pause-on-display-sleep",
        "visibility.pause-covered",
    ] {
        assert_eq!(
            inspector.control(name).unwrap().state,
            ControlState::Editable,
            "{name}"
        );
    }
    // Every limited control names a descriptor capability that is not available.
    for control in inspector.controls() {
        if let ControlState::CapabilityLimited(limit) = &control.state {
            assert_eq!(
                registry.get(&control.key).unwrap().capability(),
                Some(limit.feature())
            );
            assert!(!limit.is_available());
        }
    }
    let editable = inspector
        .controls()
        .iter()
        .filter(|control| control.draft_editable())
        .count();
    assert!(
        editable > inspector.controls().len() / 2,
        "page is not grayed out"
    );
}

#[test]
fn synthetic_preview_works_under_denied_permission_and_denial_keeps_app_usable() {
    let registry = registry();
    let caps = pointer_denied();
    let visual = first_p_key(&registry, |value| matches!(value, SettingValue::Boolean(_)));
    let SettingValue::Boolean(default) = *registry.get(&visual).unwrap().default() else {
        unreachable!()
    };
    let effect = ReactiveEffect {
        id: "pointer-repel".to_owned(),
        required_feature: "pointer-position".to_owned(),
        visual_values: vec![(visual.as_str().to_owned(), SettingValue::Boolean(!default))],
    };
    let mut flow = ReactiveFlow::start(effect.clone(), &caps);
    assert!(
        flow.explanation()
            .contains("`pointer-position` is permission denied")
    );
    let preview = flow.preview(32);
    assert_eq!(preview.input, PreviewInput::Synthetic);
    assert_eq!(preview.samples.len(), 32);
    assert!(
        preview
            .samples
            .iter()
            .all(|(x, y)| (0.0..=1.0).contains(x) && (0.0..=1.0).contains(y))
    );
    assert_eq!(flow.stage(), ReactiveStage::Previewed);

    // Denied: no grant is offered and no observer command can be produced.
    assert_eq!(flow.grant_offer(), None);
    let mut side_effects = SideEffects::default();
    assert!(matches!(
        flow.request_grant(&mut side_effects, &caps),
        Err(SideEffectError::GrantUnsupported(_))
    ));
    assert_eq!(side_effects.pending(), None);
    assert_eq!(flow.stage(), ReactiveStage::ObservationDeclined);

    // Navigation and the editor remain fully usable.
    let mut navigation = Navigation::default();
    for page in Page::ALL {
        assert_eq!(navigation.go(page), page);
    }
    let mut editor = SettingsEditor::new(registry.clone(), SettingLayers::default(), 7);
    flow.apply(&mut editor).unwrap();
    assert_eq!(flow.stage(), ReactiveStage::Applied);
    editor
        .edit("performance.profile", SettingValue::text("quiet"))
        .unwrap();
    let command = editor.apply(&Constraints::default()).unwrap();
    let UiCommand::ApplySettings {
        base_revision,
        edits,
    } = command
    else {
        panic!("apply emits only settings");
    };
    assert_eq!(base_revision, 7);
    assert_eq!(edits.len(), 2);
    assert!(
        edits
            .iter()
            .all(|edit| !edit.key.as_str().starts_with("privacy."))
    );
}

#[test]
fn only_an_explicit_supported_grant_issues_an_observer_command() {
    let mut caps = pointer_denied();
    caps.insert(fact(
        "pointer-position",
        CapabilityState::PermissionRequired,
    ))
    .unwrap();
    let effect = ReactiveEffect {
        id: "pointer-repel".to_owned(),
        required_feature: "pointer-position".to_owned(),
        visual_values: Vec::new(),
    };
    let mut flow = ReactiveFlow::start(effect, &caps);
    flow.preview(8);
    assert_eq!(
        flow.grant_offer(),
        Some(SideEffect::ObserverGrant {
            feature: "pointer-position".to_owned()
        })
    );
    let mut side_effects = SideEffects::default();

    // Declining the confirmation emits nothing.
    let confirmation = flow.request_grant(&mut side_effects, &caps).unwrap();
    assert_eq!(flow.stage(), ReactiveStage::GrantPending);
    assert!(confirmation.prompt().contains("processed locally"));
    assert_eq!(side_effects.confirm(&confirmation, false).unwrap(), None);
    // A used confirmation cannot be replayed.
    assert_eq!(
        side_effects.confirm(&confirmation, true),
        Err(SideEffectError::StaleConfirmation)
    );

    let confirmation = flow.request_grant(&mut side_effects, &caps).unwrap();
    assert_eq!(
        side_effects.confirm(&confirmation, true).unwrap(),
        Some(UiCommand::Run(SideEffect::ObserverGrant {
            feature: "pointer-position".to_owned()
        }))
    );

    // Unknown and unsupported features never offer a grant.
    for state in [CapabilityState::Unknown, CapabilityState::Unsupported] {
        caps.insert(fact("pointer-position", state)).unwrap();
        assert!(matches!(
            side_effects.request(
                SideEffect::ObserverGrant {
                    feature: "pointer-position".to_owned()
                },
                &caps
            ),
            Err(SideEffectError::GrantUnsupported(_))
        ));
    }
}

#[test]
fn visual_settings_never_enable_authority_and_side_effects_stay_separate() {
    let registry = registry();
    let mut editor = SettingsEditor::new(registry.clone(), SettingLayers::default(), 0);
    for (name, action) in [
        (
            "privacy.pointer-observation",
            SeparateAction::ObservationGrant,
        ),
        (
            "privacy.window-observation",
            SeparateAction::ObservationGrant,
        ),
        ("startup.autostart", SeparateAction::Autostart),
        ("privacy.network-enabled", SeparateAction::Network),
    ] {
        assert_eq!(
            editor.edit(name, SettingValue::Boolean(true)),
            Err(EditError::SeparateAction(key(name), action)),
            "{name}"
        );
        assert!(matches!(
            editor.reset(name),
            Err(EditError::SeparateAction(..))
        ));
    }
    // Reserved v1 policy is explained as enforced, not as an opt-out switch.
    assert_eq!(
        editor.edit("privacy.crash-upload", SettingValue::Boolean(true)),
        Err(EditError::EnforcedPolicy(key("privacy.crash-upload")))
    );
    assert_eq!(
        editor.edit("power.pause-on-lock", SettingValue::Boolean(false)),
        Err(EditError::EnforcedPolicy(key("power.pause-on-lock")))
    );
    // Later features remain planning-only.
    for name in [
        "audio.playback-enabled",
        "signals.cpu.enabled",
        "playlist.shuffle",
    ] {
        assert_eq!(
            editor.edit(name, SettingValue::Boolean(true)),
            Err(EditError::Planning(key(name))),
            "{name}"
        );
    }
    assert!(!editor.has_unsaved_changes());

    let effective = resolve_settings(
        &registry,
        &SettingLayers::default(),
        &Constraints::default(),
    )
    .unwrap();
    let inspector = Inspector::build(&registry, &effective, &pointer_denied());
    let crash = inspector.control("privacy.crash-upload").unwrap();
    assert!(
        matches!(crash.state, ControlState::EnforcedPolicy(text) if text.contains("not an opt-out"))
    );
    let lock = inspector.control("power.pause-on-lock").unwrap();
    assert!(matches!(lock.state, ControlState::EnforcedPolicy(_)));
    let audio = inspector.control("audio.playback-enabled").unwrap();
    assert_eq!(audio.group, SettingsGroup::Later);
    assert!(matches!(audio.state, ControlState::Planning(text) if text.contains("later release")));

    // Section reset leaves side-effect and enforced controls alone, and undo
    // history only ever holds settings edits.
    editor
        .edit("performance.profile", SettingValue::text("quiet"))
        .unwrap();
    editor.reset_group(SettingsGroup::Permissions).unwrap();
    editor.reset_group(SettingsGroup::Startup).unwrap();
    assert!(editor.draft().all(|edit| {
        edit.key.as_str() != "startup.autostart"
            && !edit.key.as_str().ends_with("-observation")
            && edit.key.as_str() != "privacy.network-enabled"
    }));
    assert!(editor.undo() && editor.undo() && editor.undo());
    assert!(!editor.has_unsaved_changes());
    assert!(editor.redo());
    let UiCommand::ApplySettings { edits, .. } = editor.apply(&Constraints::default()).unwrap()
    else {
        panic!("settings apply")
    };
    assert_eq!(edits.len(), 1);

    // Each side effect needs its own confirmation; full diagnostics consent is single use.
    let caps = pointer_denied();
    let mut side_effects = SideEffects::default();
    for effect in [
        SideEffect::Autostart { enabled: true },
        SideEffect::ClearCache,
        SideEffect::FactoryReset,
        SideEffect::ExportDiagnostics { full: true },
    ] {
        let confirmation = side_effects.request(effect.clone(), &caps).unwrap();
        assert!(!confirmation.prompt().is_empty());
        assert_eq!(
            side_effects.confirm(&confirmation, true).unwrap(),
            Some(UiCommand::Run(effect))
        );
    }
    let first = side_effects
        .request(SideEffect::ExportDiagnostics { full: true }, &caps)
        .unwrap();
    let second = side_effects
        .request(SideEffect::ExportDiagnostics { full: true }, &caps)
        .unwrap();
    assert_eq!(
        side_effects.confirm(&first, true),
        Err(SideEffectError::StaleConfirmation)
    );
    assert!(side_effects.confirm(&second, true).unwrap().is_some());
    assert_eq!(
        side_effects.confirm(&second, true),
        Err(SideEffectError::StaleConfirmation)
    );
}

#[test]
fn package_suggestions_cannot_request_local_policy_or_consent() {
    let registry = registry();
    let visual = first_p_key(&registry, |value| matches!(value, SettingValue::Boolean(_)));
    let screening = screen_package_suggestions(
        &registry,
        [
            (visual.as_str(), SettingValue::Boolean(true)),
            ("visibility.global-app-rule", SettingValue::Boolean(true)),
            ("startup.autostart", SettingValue::Boolean(true)),
            ("privacy.network-enabled", SettingValue::Boolean(true)),
            ("privacy.pointer-observation", SettingValue::Boolean(true)),
            ("display.assignment-mode", SettingValue::text("span")),
            ("storage.copy-imported-media", SettingValue::Boolean(true)),
            ("not.a-key", SettingValue::Boolean(true)),
        ],
    );
    assert_eq!(
        screening.accepted,
        vec![(visual.clone(), SettingValue::Boolean(true))]
    );
    assert_eq!(screening.rejected.len(), 7);
    assert!(screening.rejected.iter().any(|(name, reason)| {
        name == "not.a-key" && *reason == SuggestionRejection::UnknownKey
    }));
    assert!(
        screening
            .rejected
            .iter()
            .filter(|(name, _)| name != "not.a-key")
            .all(|(_, reason)| matches!(reason, SuggestionRejection::NotPortable(_)))
    );

    // The accepted package layer resolves, and no local policy changes.
    let effective = resolve_settings(
        &registry,
        &screening.package_layer(),
        &Constraints::default(),
    )
    .unwrap();
    let inspector = Inspector::build(&registry, &effective, &pointer_denied());
    assert_eq!(
        inspector.control(visual.as_str()).unwrap().source,
        ValueSource::Package
    );
    for name in [
        "startup.autostart",
        "privacy.pointer-observation",
        "visibility.global-app-rule",
    ] {
        assert_eq!(
            inspector.control(name).unwrap().source,
            ValueSource::Default,
            "{name}"
        );
    }
}

#[test]
fn displays_distinguish_modes_scales_and_never_remap_disconnected_outputs() {
    let registry = registry();
    let left = monitor(1, 0);
    let right = monitor(2, 1920);
    let gone = MonitorId::new([9; 16]).unwrap();
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Assignment,
        key("display.assignment-mode"),
        SettingValue::text("synchronized"),
    );
    layers.set(
        SettingSource::Assignment,
        key("display.output-scale"),
        SettingValue::text("manual"),
    );
    layers.set(
        SettingSource::Assignment,
        key("display.manual-scale"),
        SettingValue::Number(1.5),
    );
    layers.set(
        SettingSource::Application,
        key("accessibility.ui-scale"),
        SettingValue::Number(1.25),
    );
    let effective = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    let outputs = [
        OutputFact {
            identity: left,
            primary: true,
            host_scale: Some(1.0),
        },
        OutputFact {
            identity: right,
            primary: false,
            host_scale: Some(2.0),
        },
    ];
    let assignments = [
        AssignmentFact {
            output: left.id(),
            content_label: "Rain".to_owned(),
        },
        AssignmentFact {
            output: gone,
            content_label: "Garden".to_owned(),
        },
    ];
    let view = DisplaysView::build(&outputs, &assignments, &effective).unwrap();
    assert_eq!(view.mode, AssignmentMode::Synchronized);
    for (mode, text) in [
        (AssignmentMode::Independent, "own wallpaper"),
        (AssignmentMode::Mirror, "same wallpaper"),
        (AssignmentMode::Span, "combined desktop"),
        (AssignmentMode::Synchronized, "kept in step"),
    ] {
        assert!(mode.explanation().contains(text), "{mode:?}");
    }
    assert_eq!(view.outputs[0].label, "Display 1 (primary)");
    assert_eq!(view.outputs[0].assignment.as_deref(), Some("Rain"));
    assert_eq!(view.outputs[1].assignment, None);
    assert_eq!(view.outputs[1].scale.host_reported, Some(2.0));
    assert_eq!(view.outputs[1].scale.manual, Some(1.5));
    assert_eq!(
        view.ui_scale,
        Some(1.25),
        "UI scale is separate from diagnostic scale"
    );

    assert_eq!(view.unresolved.len(), 1);
    assert_eq!(view.unresolved[0].output, gone);
    assert!(
        view.unresolved[0]
            .explain()
            .contains("not applied to any other display")
    );
    assert_eq!(view.target(right.id()), Ok(right.id()));
    assert_eq!(
        view.target(gone),
        Err(DisplayError::OutputNotConnected(gone))
    );

    // Display and output data never enter portable values.
    let mut values = BTreeMap::new();
    for (name, value) in [
        ("display.assignment-mode", SettingValue::text("span")),
        ("display.manual-scale", SettingValue::Number(2.0)),
        ("visibility.global-app-rule", SettingValue::Boolean(true)),
        ("accessibility.ui-scale", SettingValue::Number(1.5)),
    ] {
        values.insert(key(name), value);
    }
    let visual = first_p_key(&registry, |value| matches!(value, SettingValue::Boolean(_)));
    values.insert(visual.clone(), SettingValue::Boolean(true));
    let portable = portable_values(&registry, &values);
    assert_eq!(portable.keys().cloned().collect::<Vec<_>>(), vec![visual]);
}

#[test]
fn app_rules_come_only_from_runtime_descriptors_with_exact_scope() {
    let registry = registry();
    let effective = resolve_settings(
        &registry,
        &SettingLayers::default(),
        &Constraints::default(),
    )
    .unwrap();
    let left = monitor(1, 0);
    let view = DisplaysView::build(
        &[OutputFact {
            identity: left,
            primary: true,
            host_scale: None,
        }],
        &[],
        &effective,
    )
    .unwrap();

    // No runtime descriptors: nothing can be created, no support is claimed.
    let none = AppRules::default();
    assert!(AppRules::none_supported_explanation().contains("does not assume"));
    assert_eq!(
        none.command("fullscreen", true, RuleScope::AllOutputs, &view),
        Err(RuleError::UnsupportedRule("fullscreen".to_owned()))
    );

    let rules = AppRules::from_runtime(vec![
        AppRuleDescriptor::new(
            "fullscreen",
            "Fullscreen applications",
            true,
            false,
            "window-state",
        )
        .unwrap(),
        AppRuleDescriptor::new(
            "covered",
            "Covered display",
            false,
            true,
            "window-rectangles",
        )
        .unwrap(),
    ])
    .unwrap();
    let mut caps = HostCapabilities::default();
    caps.insert(
        CapabilityFact::new(
            "window-state",
            CapabilityState::Available,
            CapabilityConfidence::Medium,
            CapabilityScope::AllOutputs,
        )
        .unwrap(),
    )
    .unwrap();
    let views = rules.views(&caps);
    assert_eq!(views[0].visibility_confidence, CapabilityConfidence::Medium);
    assert!(views[0].explanation.contains("all displays only"));
    assert!(views[1].explanation.contains("one display at a time"));
    assert!(!views[1].visibility_available);
    assert!(
        views[1]
            .explanation
            .contains("`window-rectangles` is not yet known")
    );
    assert!(AppRules::scope_explanation().contains("never titles"));

    assert_eq!(
        rules.command("fullscreen", true, RuleScope::AllOutputs, &view),
        Ok(UiCommand::SetAppRule {
            rule_id: "fullscreen".to_owned(),
            enabled: true,
            scope: RuleScope::AllOutputs,
        })
    );
    assert_eq!(
        rules.command("fullscreen", true, RuleScope::Output(left.id()), &view),
        Err(RuleError::ScopeUnsupported)
    );
    assert!(
        rules
            .command("covered", true, RuleScope::Output(left.id()), &view)
            .is_ok()
    );
    let gone = MonitorId::new([7; 16]).unwrap();
    assert_eq!(
        rules.command("covered", true, RuleScope::Output(gone), &view),
        Err(RuleError::OutputNotConnected(gone))
    );
    // Labels with control characters (e.g. pasted raw titles) are refused.
    assert!(
        AppRuleDescriptor::new("x", "Title\nwith newline", true, true, "window-state").is_none()
    );
}

#[path = "../../ascii-convert/tests/support/synthetic_font.rs"]
#[allow(dead_code)]
mod synthetic_font;

/// UIX-003 contract: shared-engine preview parity, generation-aware cancellation, simulated
/// preview interaction, control catalog and honest comparisons.
mod preview_contract {
    use super::synthetic_font;

    use std::collections::BTreeSet;
    use std::time::Duration;

    use ascii_config::{
        Constraints, EffectiveSettings, Registry, SettingKey, SettingLayers, SettingSource,
        SettingValue, resolve_settings,
    };
    use ascii_convert::{
        ConversionSettings, FitMode, GlyphConfig, GlyphRepertoire, GlyphTable, GridSizing,
        NormalizedRasterResources, SamplingFilter, SamplingOptions, build_glyph_table,
        convert_density_detailed, convert_structural, match_coverage,
    };
    use ascii_core::{
        AlphaMode, Budget, CancellationToken, ColorDescription, FrameMetadata, Generation,
        GlyphTableId, PixelFormat, RasterFrameView, RasterOrientation,
    };
    use ascii_render::RenderQuality;
    use ascii_scene::{
        NormalizedPoint, ParticleFieldGenerator, SceneDimensions, SceneParameters,
        SceneResourceBudget, SceneRuntime,
    };
    use ascii_ui::{
        Availability, BasicItem, BasisField, BeforeAfterComparison, CONTROL_SPECS, ComparisonError,
        ControlGroup, ControlTier, ConversionPlan, Delivery, EffectiveExplanation, EntryError,
        InspectError, InteractionOrigin, MatchScore, Matcher, OriginalAsciiComparison,
        PreviewError, PreviewFidelity, PreviewJob, PreviewPolicy, PreviewRequest, PreviewScheduler,
        PreviewState, SIMULATION_NOTICE, SceneTime, SimulatedInteraction, SourceKind, basic_panel,
        build_controls, compare_matchers, editor_registry, inspect_cell, render_preview,
    };

    const CELL_WIDTH: u32 = 8;
    const CELL_HEIGHT: u32 = 12;
    const WIDTH: u32 = 128;
    const HEIGHT: u32 = 96;

    fn glyph_table() -> GlyphTable {
        build_glyph_table(
            &synthetic_font::synthetic_font(false),
            &GlyphRepertoire::new("BA ").expect("fixture repertoire"),
            &GlyphConfig::new(8.0, CELL_WIDTH, CELL_HEIGHT, 9).expect("fixture geometry"),
            &Budget::new(1_000_000, 2_000_000, 2_000_000),
            &CancellationToken::new(),
        )
        .expect("synthetic font builds a table")
    }

    fn budget() -> Budget {
        Budget::new(64_000_000, 64_000_000, 64_000_000)
    }

    fn resources() -> NormalizedRasterResources {
        NormalizedRasterResources::new(u64::MAX)
    }

    /// Diagonal gray gradient: every cell differs, so parity covers many glyph choices.
    fn gradient_pixels() -> Vec<u8> {
        (0..HEIGHT)
            .flat_map(|y| {
                (0..WIDTH).map(move |x| u8::try_from((x + y) * 255 / (WIDTH + HEIGHT)).unwrap())
            })
            .collect()
    }

    fn raster(pixels: &[u8]) -> RasterFrameView<'_> {
        RasterFrameView::new(
            WIDTH,
            HEIGHT,
            WIDTH as usize,
            PixelFormat::gray8(),
            ColorDescription::srgb(AlphaMode::Opaque),
            RasterOrientation::TopDown,
            pixels,
        )
    }

    fn registry() -> Registry {
        editor_registry().expect("editor descriptors assemble")
    }

    fn effective(registry: &Registry, overrides: &[(&str, SettingValue)]) -> EffectiveSettings {
        let mut layers = SettingLayers::default();
        for (key, value) in overrides {
            let source = if key.starts_with("ui.") {
                SettingSource::Application
            } else {
                SettingSource::Session
            };
            layers.set(source, SettingKey::new(key).unwrap(), value.clone());
        }
        resolve_settings(registry, &layers, &Constraints::default())
            .expect("fixture settings resolve")
    }

    fn policy(max_cells: u64) -> PreviewPolicy {
        PreviewPolicy::new(Duration::from_millis(120), true, 20, max_cells).unwrap()
    }

    fn request<'a>(
        pixels: &'a [u8],
        glyphs: &'a GlyphTable,
        plan: ConversionPlan,
        policy: PreviewPolicy,
        inspector: bool,
    ) -> PreviewRequest<'a> {
        PreviewRequest {
            raster: raster(pixels),
            glyphs,
            plan,
            time: SceneTime {
                step_index: 42,
                pts_us: 1_400_000,
            },
            policy,
            inspector,
        }
    }

    fn production_density(
        pixels: &[u8],
        glyphs: &GlyphTable,
        plan: &ConversionPlan,
        columns: u32,
    ) -> Vec<ascii_core::AsciiCell> {
        let cancellation = CancellationToken::new();
        let settings = ConversionSettings::new(
            GridSizing::columns(columns),
            FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 0, 0, 0, 0),
            &cancellation,
            plan.foreground,
            plan.background,
        )
        .unwrap()
        .with_sampling(SamplingOptions::new(
            FitMode::Contain,
            SamplingFilter::Box,
            None,
        ));
        convert_density_detailed(raster(pixels), glyphs, &settings, &budget(), &resources())
            .unwrap()
            .frame()
            .cells()
            .to_vec()
    }

    #[test]
    fn full_quality_preview_is_the_production_engine_output() {
        let registry = registry();
        let glyphs = glyph_table();
        let pixels = gradient_pixels();
        let settings = effective(&registry, &[("grid.columns", SettingValue::Integer(32))]);
        let plan = ConversionPlan::from_effective(&settings).unwrap();
        let request = request(&pixels, &glyphs, plan, policy(16_384), false);

        let still = render_preview(
            &request,
            &PreviewJob::detached(Generation::from_value(1), PreviewFidelity::FullQualityStill),
            &budget(),
            &resources(),
        )
        .unwrap();
        assert_eq!(still.quality(), RenderQuality::Final);
        assert_eq!(still.approximation_label(), None);
        assert_eq!(still.saved_grid(), still.effective_grid());
        assert_eq!(
            still.frame().cells(),
            production_density(&pixels, &glyphs, &plan, 32)
        );
        // Scene time and preview generation travel with the frame.
        assert_eq!(still.frame().frame_id(), 42);
        assert_eq!(still.frame().pts_us(), 1_400_000);
        assert_eq!(still.frame().generation(), 1);

        // Same source/settings/seed/time renders identical cells and basis.
        let again = render_preview(
            &request,
            &PreviewJob::detached(Generation::from_value(2), PreviewFidelity::FullQualityStill),
            &budget(),
            &resources(),
        )
        .unwrap();
        assert_eq!(again.frame().cells(), still.frame().cells());
        assert_eq!(again.basis(), still.basis());

        // Structural matcher parity uses the production structural path.
        let structural_settings = effective(
            &registry,
            &[
                ("grid.columns", SettingValue::Integer(32)),
                ("conversion.matcher", SettingValue::text("structural")),
            ],
        );
        let structural_plan = ConversionPlan::from_effective(&structural_settings).unwrap();
        let structural = render_preview(
            &request_with(&request, structural_plan),
            &PreviewJob::detached(Generation::from_value(3), PreviewFidelity::FullQualityStill),
            &budget(),
            &resources(),
        )
        .unwrap();
        let cancellation = CancellationToken::new();
        let direct = convert_structural(
            raster(&pixels),
            &glyphs,
            &ConversionSettings::new(
                GridSizing::columns(32),
                FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 0, 0, 0, 0),
                &cancellation,
                structural_plan.foreground,
                structural_plan.background,
            )
            .unwrap(),
            None,
            &budget(),
        )
        .unwrap();
        assert_eq!(structural.frame().cells(), direct.cells());
    }

    fn request_with<'a>(base: &PreviewRequest<'a>, plan: ConversionPlan) -> PreviewRequest<'a> {
        PreviewRequest { plan, ..*base }
    }

    #[test]
    fn responsive_approximation_is_labelled_and_engine_consistent() {
        let registry = registry();
        let glyphs = glyph_table();
        let pixels = gradient_pixels();
        let settings = effective(&registry, &[("grid.columns", SettingValue::Integer(32))]);
        let plan = ConversionPlan::from_effective(&settings).unwrap();

        // A small cell budget forces a reduced grid; it must be labelled.
        let reduced = render_preview(
            &request(&pixels, &glyphs, plan, policy(128), false),
            &PreviewJob::detached(Generation::from_value(1), PreviewFidelity::Responsive),
            &budget(),
            &resources(),
        )
        .unwrap();
        assert!(reduced.is_approximation());
        assert!(reduced.effective_grid().cell_count() < reduced.saved_grid().cell_count());
        let label = reduced
            .approximation_label()
            .expect("reduction is disclosed");
        assert!(label.contains("instead of 32x16"), "{label}");
        assert!(label.contains("20 fps instead of 30 fps"), "{label}");
        assert!(label.contains("full-quality still"), "{label}");
        // The reduced frame is still the shared engine's output at the reduced grid.
        assert_eq!(
            reduced.frame().cells(),
            production_density(&pixels, &glyphs, &plan, reduced.effective_grid().columns())
        );

        // Requesting the full-quality still removes every approximation.
        let still = render_preview(
            &request(&pixels, &glyphs, plan, policy(128), false),
            &PreviewJob::detached(Generation::from_value(2), PreviewFidelity::FullQualityStill),
            &budget(),
            &resources(),
        )
        .unwrap();
        assert!(!still.is_approximation());
        assert_eq!(still.effective_grid(), still.saved_grid());
    }

    #[test]
    fn preview_policy_is_independent_of_the_desktop_frame_budget() {
        let registry = registry();
        let defaults = PreviewPolicy::from_effective(&effective(&registry, &[])).unwrap();
        assert_eq!(defaults.debounce(), Duration::from_millis(120));
        assert_eq!(defaults.fps(), 20);
        assert!(defaults.auto_update());
        let desktop_changed = PreviewPolicy::from_effective(&effective(
            &registry,
            &[("playback.fps", SettingValue::Integer(5))],
        ))
        .unwrap();
        assert_eq!(desktop_changed, defaults);
        let tuned = PreviewPolicy::from_effective(&effective(
            &registry,
            &[
                ("ui.preview-debounce-ms", SettingValue::Integer(300)),
                ("ui.preview-fps", SettingValue::Integer(10)),
            ],
        ))
        .unwrap();
        assert_eq!(tuned.debounce(), Duration::from_millis(300));
        assert_eq!(tuned.fps(), 10);
    }

    #[test]
    fn slider_storm_shows_only_the_newest_generation_and_never_touches_the_desktop() {
        let registry = registry();
        let glyphs = glyph_table();
        let pixels = gradient_pixels();
        // The applied desktop assignment, captured before editing.
        let desktop = effective(&registry, &[("grid.columns", SettingValue::Integer(40))]);
        let desktop_before = desktop.clone();

        let mut scheduler = PreviewScheduler::new(policy(16_384));
        assert_eq!(scheduler.state(), PreviewState::Idle);

        // Twenty edits 10 ms apart: the debounce keeps every intermediate value from rendering.
        let mut now = Duration::ZERO;
        let mut last = Generation::INITIAL;
        for step in 0..20_u32 {
            last = scheduler.edit(now);
            assert_eq!(
                scheduler.state(),
                PreviewState::Pending { generation: last }
            );
            assert!(scheduler.poll(now).is_none(), "edit {step} rendered early");
            now += Duration::from_millis(10);
        }
        assert!(scheduler.poll(now).is_none());
        now += Duration::from_millis(120);
        let job_a = scheduler.poll(now).expect("debounce elapsed");
        assert_eq!(job_a.generation(), last);
        assert_eq!(
            scheduler.state(),
            PreviewState::Rendering { generation: last }
        );

        // A newer edit supersedes job A and cancels it.
        let settings_a = effective(&registry, &[("grid.columns", SettingValue::Integer(32))]);
        let plan_a = ConversionPlan::from_effective(&settings_a).unwrap();
        let generation_b = scheduler.edit(now);
        assert!(job_a.cancellation().is_cancelled());
        now += Duration::from_millis(120);
        let job_b = scheduler.poll(now).expect("debounced edit");
        assert_eq!(scheduler.in_flight(), 2);

        // Out-of-order completion: B finishes first, then A's (cancelled) render arrives.
        let settings_b = effective(&registry, &[("grid.columns", SettingValue::Integer(48))]);
        let plan_b = ConversionPlan::from_effective(&settings_b).unwrap();
        let frame_b = render_preview(
            &request(&pixels, &glyphs, plan_b, policy(16_384), false),
            &job_b,
            &budget(),
            &resources(),
        );
        assert!(matches!(
            scheduler.deliver(job_b, frame_b),
            Delivery::Presented(generation) if generation == generation_b
        ));
        let frame_a = render_preview(
            &request(&pixels, &glyphs, plan_a, policy(16_384), false),
            &job_a,
            &budget(),
            &resources(),
        );
        assert_eq!(frame_a.as_ref().err(), Some(&PreviewError::Cancelled));
        assert!(matches!(
            scheduler.deliver(job_a, frame_a),
            Delivery::Discarded(_)
        ));
        let canvas = scheduler.canvas().expect("newest frame on canvas");
        assert_eq!(canvas.generation(), generation_b);
        assert_eq!(canvas.saved_grid().columns(), 48);
        assert_eq!(
            scheduler.state(),
            PreviewState::Ready {
                generation: generation_b
            }
        );

        // A stale *successful* result is also rejected.
        now += Duration::from_millis(10);
        let generation_c = scheduler.request_full_quality_still(now);
        let job_c = scheduler.poll(now).expect("still is immediate");
        assert_eq!(job_c.fidelity(), PreviewFidelity::FullQualityStill);
        let generation_d = scheduler.edit(now);
        let stale_success = render_preview(
            &request(&pixels, &glyphs, plan_a, policy(16_384), false),
            &PreviewJob::detached(generation_c, PreviewFidelity::FullQualityStill),
            &budget(),
            &resources(),
        );
        assert!(stale_success.is_ok());
        assert!(matches!(
            scheduler.deliver(job_c, stale_success),
            Delivery::Discarded(generation) if generation == generation_c
        ));
        assert_eq!(scheduler.canvas().unwrap().generation(), generation_b);

        // The newest job fails: the error is shown, the last good canvas stays.
        now += Duration::from_millis(120);
        let job_d = scheduler.poll(now).unwrap();
        assert_eq!(job_d.generation(), generation_d);
        let failure = PreviewError::Unsupported {
            key: "conversion.sample",
            reason: "fixture",
        };
        assert!(matches!(
            scheduler.deliver(job_d, Err(failure)),
            Delivery::Failed(_, _)
        ));
        assert_eq!(
            scheduler.state(),
            PreviewState::Error {
                generation: generation_d,
                error: failure
            }
        );
        assert_eq!(scheduler.canvas().unwrap().generation(), generation_b);

        // Abandoned work (a worker dropping its job) cannot leak a tracking slot.
        scheduler.edit(now);
        now += Duration::from_millis(120);
        let abandoned = scheduler.poll(now).unwrap();
        assert_eq!(scheduler.in_flight(), 1);
        drop(abandoned);
        assert_eq!(scheduler.in_flight(), 0);
        assert_eq!(scheduler.discarded(), 2);

        // Nothing in the storm changed the applied desktop settings.
        assert_eq!(desktop, desktop_before);
    }

    #[test]
    fn manual_refresh_waits_when_auto_update_is_off() {
        let mut scheduler =
            PreviewScheduler::new(PreviewPolicy::new(Duration::ZERO, false, 20, 1_000).unwrap());
        let generation = scheduler.edit(Duration::ZERO);
        assert!(scheduler.poll(Duration::from_secs(10)).is_none());
        scheduler.refresh(Duration::from_secs(10));
        assert_eq!(
            scheduler
                .poll(Duration::from_secs(10))
                .unwrap()
                .generation(),
            generation
        );
        scheduler.cancel_all();
        assert_eq!(scheduler.in_flight(), 0);
    }

    #[test]
    fn simulated_pointer_click_and_window_stay_inside_the_preview() {
        let mut interaction = SimulatedInteraction::new();
        assert_eq!(interaction.origin(), InteractionOrigin::PreviewSimulation);
        assert_eq!(interaction.notice(), SIMULATION_NOTICE);
        assert!(SIMULATION_NOTICE.contains("does not show"));

        let original = interaction.example_window();
        assert!(interaction.begin_drag(NormalizedPoint::new(20_000, 20_000)));
        interaction.move_cursor(NormalizedPoint::new(60_000, 60_000));
        interaction.end_drag();
        let moved = interaction.example_window();
        assert_ne!(moved, original);
        // Dragging clamps the rectangle inside the canvas.
        assert!(u32::from(moved.x_q16()) + u32::from(moved.width_q16()) <= u32::from(u16::MAX));
        assert!(!interaction.begin_drag(NormalizedPoint::new(0, 0)));

        interaction.move_cursor(NormalizedPoint::new(1_000, 1_000));
        interaction.click(0);
        let snapshots = interaction.snapshots();
        assert_eq!(
            snapshots.pointer_position(),
            Some(NormalizedPoint::new(1_000, 1_000))
        );
        assert_eq!(snapshots.pointer_buttons().map(<[_]>::len), Some(2));
        assert_eq!(snapshots.window_rectangles(), Some(&[moved][..]));
        assert_eq!(snapshots.battery_state(), None);

        // The simulated signals drive the shared scene engine exactly like approved host input.
        let parameters = SceneParameters::new(7, 1.0, 64, 60, true).unwrap();
        let dimensions = SceneDimensions::new(32, 16).unwrap();
        let scene_budget = SceneResourceBudget::default();
        let mut with_input = SceneRuntime::try_new(
            parameters,
            dimensions,
            ParticleFieldGenerator::default(),
            &scene_budget,
        )
        .unwrap();
        let mut without_input = SceneRuntime::try_new(
            parameters,
            dimensions,
            ParticleFieldGenerator::default(),
            &scene_budget,
        )
        .unwrap();
        for _ in 0..30 {
            with_input
                .advance(Duration::from_millis(17), &interaction.snapshots())
                .unwrap();
            without_input
                .advance(
                    Duration::from_millis(17),
                    &SimulatedInteractionless::snapshots(),
                )
                .unwrap();
        }
        assert_ne!(with_input.frame(), without_input.frame());
        interaction.clear_clicks();
        assert!(interaction.clicks().is_empty());
    }

    struct SimulatedInteractionless;

    impl SimulatedInteractionless {
        fn snapshots() -> ascii_scene::ApprovedSnapshots<'static> {
            ascii_scene::ApprovedSnapshots::empty()
        }
    }

    #[test]
    fn the_ui_model_cannot_reach_os_observation() {
        // Structural guarantee: no platform crate means no consent prompt, hook or window query.
        let manifest = include_str!("../Cargo.toml");
        let dependencies = manifest
            .split("[dependencies]")
            .nth(1)
            .expect("manifest lists dependencies");
        assert!(!dependencies.contains("ascii-platform"));
        for source in [
            include_str!("../src/simulation.rs"),
            include_str!("../src/preview.rs"),
            include_str!("../src/controls.rs"),
            include_str!("../src/compare.rs"),
        ] {
            for forbidden in [
                "ascii_platform",
                "windows_sys",
                "GetCursorPos",
                "SetWindowsHookEx",
                "EnumWindows",
            ] {
                assert!(
                    !source.contains(forbidden),
                    "UI model references {forbidden}"
                );
            }
        }
    }

    #[test]
    fn catalog_groups_basic_and_advanced_controls() {
        let registry = registry();
        let settings = effective(&registry, &[]);
        let capabilities: BTreeSet<String> =
            ["pointer-position", "pointer-buttons", "window-rectangles"]
                .into_iter()
                .map(str::to_owned)
                .collect();
        let controls =
            build_controls(&registry, &settings, SourceKind::Raster, &capabilities).unwrap();
        assert_eq!(controls.len(), CONTROL_SPECS.len());

        assert_eq!(
            basic_panel(),
            vec![
                BasicItem::SourcePicker,
                BasicItem::PresetPicker,
                BasicItem::Control("color.mode"),
                BasicItem::Control("color.foreground"),
                BasicItem::Control("color.background"),
                BasicItem::Control("grid.columns"),
                BasicItem::Control("playback.speed"),
                BasicItem::Apply,
            ]
        );
        let advanced: BTreeSet<ControlGroup> = controls
            .iter()
            .filter(|control| control.spec.tier == ControlTier::Advanced)
            .map(|control| control.spec.group)
            .collect();
        for group in [
            ControlGroup::Sampling,
            ControlGroup::CalibratedDensity,
            ControlGroup::MatcherWeights,
            ControlGroup::Dithering,
            ControlGroup::TemporalStability,
            ControlGroup::Alpha,
            ControlGroup::FontMetrics,
            ControlGroup::Reaction,
            ControlGroup::Transitions,
            ControlGroup::NodeProperties,
        ] {
            assert!(
                advanced.contains(&group),
                "missing advanced group {group:?}"
            );
        }
        assert!(
            controls
                .iter()
                .all(|control| control.availability == Availability::Enabled)
        );
    }

    #[test]
    fn every_slider_has_entry_unit_bounds_reset_and_explanation() {
        let registry = registry();
        let settings = effective(
            &registry,
            &[("conversion.contrast", SettingValue::Number(2.0))],
        );
        let controls =
            build_controls(&registry, &settings, SourceKind::Raster, &BTreeSet::new()).unwrap();
        let mut sliders = 0;
        for control in controls.iter().filter(|control| control.input.is_slider()) {
            sliders += 1;
            let (min, max) = control.bounds().expect("sliders have bounds");
            assert!(min <= max);
            assert!(!control.help().is_empty());
            let _unit_label = control.unit().label();
            assert!(
                control.parse_entry(&min.to_string()).is_ok(),
                "{}",
                control.spec.key
            );
            assert!(
                control.parse_entry(&max.to_string()).is_ok(),
                "{}",
                control.spec.key
            );
            assert!(matches!(
                control.parse_entry(&(max + 1.0).to_string()),
                Err(EntryError::OutOfRange { .. })
            ));
            assert_eq!(control.parse_entry("abc"), Err(EntryError::NotANumber));
            assert_eq!(control.reset_value(), control.default);
            assert!(control.is_default());
            assert_eq!(control.explanation, EffectiveExplanation::Default);
            assert!(!control.explanation.to_string().is_empty());
        }
        assert!(sliders >= 20, "only {sliders} sliders");

        let columns = registry_control(&registry, "grid.columns", 64);
        assert!(!columns.is_default());
        assert_eq!(
            columns.explanation,
            EffectiveExplanation::Requested {
                source: SettingSource::Session
            }
        );
        assert_eq!(columns.unit().label(), "cells");
        assert_eq!(columns.parse_entry(" 64 "), Ok(SettingValue::Integer(64)));
        assert_eq!(columns.reset_value(), SettingValue::Integer(240));
        let toggle = controls
            .iter()
            .find(|control| control.spec.key == "charset.invert")
            .unwrap();
        assert_eq!(toggle.parse_entry("1"), Err(EntryError::NotNumeric));
    }

    fn registry_control(registry: &Registry, key: &str, columns: i64) -> ascii_ui::EditorControl {
        let settings = effective(
            registry,
            &[("grid.columns", SettingValue::Integer(columns))],
        );
        build_controls(registry, &settings, SourceKind::Raster, &BTreeSet::new())
            .unwrap()
            .into_iter()
            .find(|control| control.spec.key == key)
            .unwrap()
    }

    #[test]
    fn disabled_and_inapplicable_controls_keep_help_and_say_why() {
        let registry = registry();
        let settings = effective(&registry, &[]);
        let controls =
            build_controls(&registry, &settings, SourceKind::Raster, &BTreeSet::new()).unwrap();
        let pointer = controls
            .iter()
            .find(|control| control.spec.key == "interaction.pointer.strength")
            .unwrap();
        match &pointer.availability {
            Availability::Disabled { reason } => assert!(reason.contains("pointer-position")),
            other => panic!("pointer control should be disabled, got {other:?}"),
        }
        assert!(!pointer.help().is_empty());

        for (source, needle) in [
            (SourceKind::BakedVideo, "Baked video"),
            (SourceKind::Procedural, "procedural"),
        ] {
            let controls = build_controls(&registry, &settings, source, &BTreeSet::new()).unwrap();
            for control in &controls {
                let conversion_only =
                    control.spec.applicability == ascii_ui::Applicability::ConversionOnly;
                match (&control.availability, conversion_only) {
                    (Availability::NotApplicable { reason }, true) => {
                        assert!(reason.contains(needle), "{reason}");
                        assert!(!control.help().is_empty());
                    }
                    (Availability::NotApplicable { .. }, false) => {
                        panic!("{} is shared and must stay available", control.spec.key)
                    }
                    (_, true) => panic!("{} must explain inapplicability", control.spec.key),
                    _ => {}
                }
            }
            let density = controls
                .iter()
                .find(|control| control.spec.key == "grid.columns")
                .unwrap();
            assert_eq!(density.availability, Availability::Enabled);
        }
    }

    #[test]
    fn comparisons_keep_the_basis_fixed() {
        let registry = registry();
        let glyphs = glyph_table();
        let pixels = gradient_pixels();
        let plan = ConversionPlan::from_effective(&effective(
            &registry,
            &[("grid.columns", SettingValue::Integer(32))],
        ))
        .unwrap();
        let base = request(&pixels, &glyphs, plan, policy(16_384), true);

        let matchers = compare_matchers(
            &base,
            PreviewFidelity::FullQualityStill,
            &budget(),
            &resources(),
        )
        .unwrap();
        assert_eq!(matchers.density().matcher(), Matcher::Density);
        assert_eq!(matchers.structural().matcher(), Matcher::Structural);
        assert_eq!(matchers.density().basis(), matchers.structural().basis());
        assert_eq!(matchers.basis().time, base.time);
        assert_eq!(matchers.basis().seed, plan.seed);

        let original = OriginalAsciiComparison::new(matchers.density());
        assert_eq!(
            original.original_transform(),
            matchers.density().transform()
        );
        assert_eq!(original.basis().source_dimensions, (WIDTH, HEIGHT));

        let render = |plan: ConversionPlan, time: SceneTime| {
            render_preview(
                &PreviewRequest {
                    time,
                    ..request(&pixels, &glyphs, plan, policy(16_384), false)
                },
                &PreviewJob::detached(Generation::from_value(1), PreviewFidelity::FullQualityStill),
                &budget(),
                &resources(),
            )
            .unwrap()
        };
        // Before/after with only a color change is an honest comparison.
        let recolored = ConversionPlan::from_effective(&effective(
            &registry,
            &[
                ("grid.columns", SettingValue::Integer(32)),
                ("color.foreground", SettingValue::text("#ffffffff")),
            ],
        ))
        .unwrap();
        let pair =
            BeforeAfterComparison::new(render(plan, base.time), render(recolored, base.time))
                .unwrap();
        assert!(pair.changed_cells() > 0);
        // Different grid or time is refused with the differing fields named.
        let wider = ConversionPlan {
            columns: 40,
            ..plan
        };
        assert_eq!(
            BeforeAfterComparison::new(render(plan, base.time), render(wider, base.time))
                .unwrap_err(),
            ComparisonError::BasisMismatch(vec![BasisField::Grid])
        );
        let later = SceneTime {
            step_index: 43,
            pts_us: 1_433_333,
        };
        assert_eq!(
            BeforeAfterComparison::new(render(plan, base.time), render(plan, later)).unwrap_err(),
            ComparisonError::BasisMismatch(vec![BasisField::Time])
        );
        // Dithering would make density/structural differ in more than the matcher.
        let dithered = ConversionPlan::from_effective(&effective(
            &registry,
            &[
                ("grid.columns", SettingValue::Integer(32)),
                ("conversion.dither", SettingValue::text("ordered")),
            ],
        ))
        .unwrap();
        assert_eq!(
            compare_matchers(
                &request_with(&base, dithered),
                PreviewFidelity::FullQualityStill,
                &budget(),
                &resources()
            )
            .unwrap_err(),
            ComparisonError::DitherIncompatible
        );
    }

    #[test]
    fn inspector_reports_correct_fields_without_source_pixels() {
        let registry = registry();
        let glyphs = glyph_table();
        // Uniform mid-gray: every cell has the same known luminance.
        let pixels = vec![128_u8; (WIDTH * HEIGHT) as usize];
        let plan = ConversionPlan::from_effective(&effective(
            &registry,
            &[("grid.columns", SettingValue::Integer(32))],
        ))
        .unwrap();
        let base = request(&pixels, &glyphs, plan, policy(16_384), true);
        let job =
            PreviewJob::detached(Generation::from_value(9), PreviewFidelity::FullQualityStill);
        let frame = render_preview(&base, &job, &budget(), &resources()).unwrap();

        let expected_luminance = ascii_convert::decode_srgb(
            ascii_convert::EncodedSrgb::new(128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0).unwrap(),
        )
        .luminance()
        .value();
        let cell = inspect_cell(&frame, &glyphs, 3, 2).unwrap();
        let luminance = f64::from(cell.luminance.expect("inspector patches retained"));
        assert!((luminance - expected_luminance).abs() < 1e-4, "{luminance}");
        let MatchScore::DensityCoverage {
            target_coverage,
            glyph_coverage,
            error,
        } = cell.score
        else {
            panic!(
                "density frame reports a density score, got {:?}",
                cell.score
            );
        };
        let foreground = plan.foreground.luminance().value();
        let background = plan.background.luminance().value();
        let expected_target =
            ((expected_luminance - background) / (foreground - background)).clamp(0.0, 1.0);
        assert!((target_coverage - expected_target).abs() < 1e-4);
        // The chosen glyph is exactly the density matcher's choice for this target.
        assert_eq!(
            cell.glyph_slot,
            match_coverage(&glyphs, target_coverage).unwrap()
        );
        let record = &glyphs.glyphs()[cell.glyph_slot as usize];
        assert_eq!(cell.glyph, record.character());
        assert_eq!(glyph_coverage, f64::from(record.mean_coverage()));
        assert!((error - (glyph_coverage - target_coverage).abs()).abs() < 1e-12);
        let raw = frame.frame().cells()[2 * 32 + 3];
        assert_eq!(cell.foreground_srgba8, raw.fg_srgba8());
        assert_eq!(cell.background_srgba8, raw.bg_srgba8());

        // No structural score is claimed for density output, and vice versa.
        let structural = render_preview(
            &request_with(
                &base,
                ConversionPlan {
                    matcher: Matcher::Structural,
                    ..plan
                },
            ),
            &job,
            &budget(),
            &resources(),
        )
        .unwrap();
        let structural_cell = inspect_cell(&structural, &glyphs, 3, 2).unwrap();
        assert_eq!(structural_cell.score, MatchScore::StructuralNotExposed);
        assert_eq!(structural_cell.matcher, Matcher::Structural);

        let dithered = render_preview(
            &request_with(
                &base,
                ConversionPlan::from_effective(&effective(
                    &registry,
                    &[
                        ("grid.columns", SettingValue::Integer(32)),
                        ("conversion.dither", SettingValue::text("error-diffusion")),
                    ],
                ))
                .unwrap(),
            ),
            &job,
            &budget(),
            &resources(),
        )
        .unwrap();
        assert_eq!(
            inspect_cell(&dithered, &glyphs, 3, 2).unwrap().score,
            MatchScore::DitheredNotReported
        );
        assert_eq!(
            inspect_cell(&frame, &glyphs, 32, 0).unwrap_err(),
            InspectError::OutOfBounds
        );

        // Diagnostics carry no cell or patch payloads.
        let debug = format!("{frame:?} {cell:?}");
        assert!(!debug.contains("patches"), "{debug}");
        assert!(!debug.contains("cells"), "{debug}");
        assert!(!debug.contains("128, 128"), "{debug}");
    }

    #[test]
    fn unsupported_sampling_is_reported_not_approximated() {
        let registry = registry();
        let settings = effective(
            &registry,
            &[("conversion.sample", SettingValue::text("bilinear"))],
        );
        assert!(matches!(
            ConversionPlan::from_effective(&settings),
            Err(PreviewError::Unsupported {
                key: "conversion.sample",
                ..
            })
        ));
    }
}

/// UIX-002 contract: revisioned per-output drafts, undo/reset layer semantics and
/// output-targeted transactional Apply against the WPH-002 controller.
#[path = "editor_model/draft_apply.rs"]
mod draft_apply;
#[path = "editor_model/library_import.rs"]
mod library_import;
#[path = "editor_model/source_repair.rs"]
mod source_repair;

#[path = "editor_model/shell.rs"]
mod shell;

/// UIX-007 contract: export review wizard, exact job-plan preview and cancellable batch receipts.
#[path = "editor_model/export_wizard.rs"]
mod export_wizard;

#[path = "editor_model/custom_params.rs"]
mod custom_params;
