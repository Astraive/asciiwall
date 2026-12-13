//! UIX-006 evidence: policy, permission, display and effective-setting inspectors.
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
