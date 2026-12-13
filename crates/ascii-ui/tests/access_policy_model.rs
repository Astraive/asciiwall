//! ACC-002: live reduced motion, contrast, preview motion and independent UI scale.

use ascii_config::{
    Constraints, EffectiveSettings, ResolveError, SettingKey, SettingLayers, SettingSource,
    SettingValue, SystemPreference, resolve_settings, standard_registry,
};
use ascii_ui::access_policy::{
    AccessibilityPolicy, ActiveTransition, Arrangement, Base, ControlScale, ControlState,
    CriticalAction, EffectiveTransition, LayoutError, Marker, PREVIEW_MOTION_MAX_CONCURRENT,
    PolicyReason, SystemSignal, SystemSignals, ThumbnailMotion, Transition, chrome_theme,
    constraint_rows, effective_transition, pause_all_control, plan_critical_actions,
    safe_startup_commands, state_cues, thumbnail_motion,
};
use ascii_ui::shell::ShellCommand;

fn key(name: &str) -> SettingKey {
    SettingKey::new(name).unwrap()
}

fn layers(app: &[(&str, SettingValue)], package: &[(&str, SettingValue)]) -> SettingLayers {
    let mut layers = SettingLayers::default();
    for (name, value) in app {
        layers.set(SettingSource::Application, key(name), value.clone());
    }
    for (name, value) in package {
        layers.set(SettingSource::Package, key(name), value.clone());
    }
    layers
}

fn resolve(layers: &SettingLayers, constraints: &Constraints) -> EffectiveSettings {
    resolve_settings(&standard_registry().unwrap(), layers, constraints).unwrap()
}

fn signals(motion: SystemSignal) -> SystemSignals {
    SystemSignals {
        reduced_motion: motion,
        high_contrast: SystemSignal::Unavailable,
        dark_theme: Some(true),
    }
}

fn text(value: &str) -> SettingValue {
    SettingValue::text(value)
}

#[test]
fn explicit_preference_beats_system_and_unavailable_is_reported() {
    let system = resolve(&layers(&[], &[]), &Constraints::default());
    let cases = [
        (SystemSignal::Active, true, PolicyReason::SystemSignal),
        (SystemSignal::Inactive, false, PolicyReason::SystemSignal),
        (
            SystemSignal::Unavailable,
            false,
            PolicyReason::SystemUnavailable,
        ),
    ];
    for (signal, effective, reason) in cases {
        let policy = AccessibilityPolicy::resolve(&system, signals(signal), false).unwrap();
        assert_eq!(
            policy.reduced_motion().requested(),
            SystemPreference::System
        );
        assert_eq!(policy.reduced_motion().effective(), effective);
        assert_eq!(policy.reduced_motion().reason(), reason);
    }
    let on = resolve(
        &layers(&[("accessibility.reduced-motion", text("on"))], &[]),
        &Constraints::default(),
    );
    let policy = AccessibilityPolicy::resolve(&on, signals(SystemSignal::Inactive), false).unwrap();
    assert!(policy.reduced_motion().effective());
    assert_eq!(policy.reduced_motion().reason(), PolicyReason::UserOn);
    let off = resolve(
        &layers(&[("accessibility.reduced-motion", text("off"))], &[]),
        &Constraints::default(),
    );
    let policy = AccessibilityPolicy::resolve(&off, signals(SystemSignal::Active), false).unwrap();
    assert!(!policy.reduced_motion().effective());
    assert_eq!(policy.reduced_motion().reason(), PolicyReason::UserOff);
    assert!(
        PolicyReason::SystemUnavailable
            .explain()
            .contains("does not report")
    );
}

#[test]
fn a_package_cannot_set_accessibility_keys() {
    for name in [
        "accessibility.reduced-motion",
        "accessibility.disable-flashes",
        "accessibility.high-contrast",
        "accessibility.preview-motion",
        "accessibility.ui-scale",
    ] {
        let value = match name {
            "accessibility.reduced-motion" | "accessibility.high-contrast" => text("off"),
            "accessibility.ui-scale" => SettingValue::Number(1.0),
            _ => SettingValue::Boolean(false),
        };
        let result = resolve_settings(
            &standard_registry().unwrap(),
            &layers(&[], &[(name, value)]),
            &Constraints::default(),
        );
        assert!(
            matches!(result, Err(ResolveError::UnauthorizedSource { .. })),
            "{name} must be rejected from a package"
        );
    }
}

#[test]
fn toggling_reduced_motion_mid_transition_replaces_it_and_keeps_the_request() {
    let package = [
        ("transition.in", text("cascade")),
        ("transition.duration-ms", SettingValue::Integer(800)),
    ];
    let base = layers(&[("accessibility.reduced-motion", text("off"))], &package);
    let off = resolve(&base, &Constraints::default());
    let policy_off =
        AccessibilityPolicy::resolve(&off, signals(SystemSignal::Inactive), false).unwrap();

    let mut run = ActiveTransition::new(Transition::Cascade, 800);
    let frame = run.tick(200, &policy_off);
    assert_eq!(
        frame.shape,
        EffectiveTransition::AsRequested(Transition::Cascade)
    );
    assert!(!frame.finished && frame.progress > 0.0);

    // The user turns reduced motion on while the cascade is running.
    let on_layers = layers(&[("accessibility.reduced-motion", text("on"))], &package);
    let on = resolve(&on_layers, &Constraints::default());
    let policy_on =
        AccessibilityPolicy::resolve(&on, signals(SystemSignal::Inactive), false).unwrap();
    let frame = run.tick(16, &policy_on);
    assert_eq!(frame.shape, EffectiveTransition::Immediate);
    assert!(frame.finished);
    assert!((frame.progress - 1.0).abs() < f64::EPSILON);
    assert_eq!(
        run.requested(),
        Transition::Cascade,
        "the request is never lost"
    );

    // Constraints derived from the policy keep the requested value visible.
    let constrained = resolve(&on_layers, &policy_on.constraints(true));
    let rows = constraint_rows(&constrained, &["transition.in", "transition.duration-ms"]);
    assert_eq!(rows[0].requested, "cascade");
    assert_eq!(rows[0].effective, "none");
    assert_eq!(
        rows[0].reason.as_deref(),
        Some("your accessibility settings")
    );
    assert_eq!(rows[1].requested, "800");
    assert_eq!(rows[1].effective, "0");
}

#[test]
fn glitch_becomes_fade_when_only_flashes_are_disabled_and_toggles_back_live() {
    let settings = resolve(
        &layers(&[("accessibility.reduced-motion", text("off"))], &[]),
        &Constraints::default(),
    );
    let policy =
        AccessibilityPolicy::resolve(&settings, signals(SystemSignal::Inactive), false).unwrap();
    assert!(policy.disable_flashes());
    assert_eq!(
        effective_transition(Transition::Glitch, &policy),
        EffectiveTransition::Fade
    );
    assert_eq!(
        effective_transition(Transition::Radial, &policy),
        EffectiveTransition::AsRequested(Transition::Radial)
    );
    assert_eq!(
        effective_transition(Transition::None, &policy),
        EffectiveTransition::Immediate
    );
    let mut run = ActiveTransition::new(Transition::Glitch, 400);
    assert_eq!(run.tick(100, &policy).shape, EffectiveTransition::Fade);
    // Turning reduced motion on mid-glitch ends it at once; no stale glitch frame follows.
    let on = resolve(
        &layers(&[("accessibility.reduced-motion", text("on"))], &[]),
        &Constraints::default(),
    );
    let policy_on =
        AccessibilityPolicy::resolve(&on, signals(SystemSignal::Inactive), false).unwrap();
    assert_eq!(
        run.tick(1, &policy_on).shape,
        EffectiveTransition::Immediate
    );
}

#[test]
fn pause_all_and_safe_startup_are_keyboard_reachable_commands() {
    let running = pause_all_control(false);
    assert!(running.tab_stop);
    assert_eq!(running.accessible_name, "Pause all wallpapers");
    assert_eq!(running.command, ShellCommand::SetUserPaused(true));
    let paused = pause_all_control(true);
    assert_eq!(paused.accessible_name, "Resume all wallpapers");
    assert_eq!(paused.command, ShellCommand::SetUserPaused(false));
    assert_eq!(
        safe_startup_commands(true),
        vec![ShellCommand::SetUserPaused(true)]
    );
    assert!(safe_startup_commands(false).is_empty());

    let settings = resolve(
        &layers(
            &[
                ("accessibility.reduced-motion", text("off")),
                ("accessibility.preview-motion", SettingValue::Boolean(true)),
            ],
            &[],
        ),
        &Constraints::default(),
    );
    let policy =
        AccessibilityPolicy::resolve(&settings, signals(SystemSignal::Inactive), true).unwrap();
    assert!(policy.safe_startup());
    assert!(policy.reduced_motion().effective());
    assert_eq!(policy.reduced_motion().requested(), SystemPreference::Off);
    assert_eq!(policy.reduced_motion().reason(), PolicyReason::SafeStartup);
    assert!(!policy.preview_motion_effective());
}

#[test]
fn thumbnails_are_static_by_default_and_motion_is_opt_in_and_bounded() {
    let default = resolve(&layers(&[], &[]), &Constraints::default());
    let policy =
        AccessibilityPolicy::resolve(&default, signals(SystemSignal::Inactive), false).unwrap();
    assert!(!policy.preview_motion_effective());
    assert_eq!(thumbnail_motion(&policy, true, 0), ThumbnailMotion::Static);
    assert_eq!(thumbnail_motion(&policy, false, 0), ThumbnailMotion::Static);

    let opted = resolve(
        &layers(
            &[
                ("accessibility.reduced-motion", text("off")),
                ("accessibility.preview-motion", SettingValue::Boolean(true)),
            ],
            &[],
        ),
        &Constraints::default(),
    );
    let policy =
        AccessibilityPolicy::resolve(&opted, signals(SystemSignal::Inactive), false).unwrap();
    assert!(policy.preview_motion_effective());
    assert_eq!(thumbnail_motion(&policy, false, 0), ThumbnailMotion::Static);
    assert!(matches!(
        thumbnail_motion(&policy, true, 0),
        ThumbnailMotion::Bounded { .. }
    ));
    assert_eq!(
        thumbnail_motion(&policy, true, PREVIEW_MOTION_MAX_CONCURRENT),
        ThumbnailMotion::Static
    );

    // Reduced motion wins over the preview opt-in, and the request stays visible.
    let reduced = resolve(
        &layers(
            &[
                ("accessibility.reduced-motion", text("on")),
                ("accessibility.preview-motion", SettingValue::Boolean(true)),
            ],
            &[],
        ),
        &Constraints::default(),
    );
    let policy =
        AccessibilityPolicy::resolve(&reduced, signals(SystemSignal::Inactive), false).unwrap();
    assert_eq!(thumbnail_motion(&policy, true, 0), ThumbnailMotion::Static);
    let row = policy
        .rows()
        .into_iter()
        .find(|row| row.key == "accessibility.preview-motion")
        .unwrap();
    assert_eq!(
        (row.requested.as_str(), row.effective.as_str()),
        ("on", "off")
    );
    assert_eq!(row.reason.as_deref(), Some("reduced motion is on"));
    assert_eq!(
        ascii_ui::access_policy::GENERIC_SAMPLE_RECTANGLE,
        "Sample rectangle"
    );
}

#[test]
fn state_cues_never_rely_on_color_alone_in_any_theme() {
    let states = [
        ControlState::Focused,
        ControlState::Selected,
        ControlState::Disabled,
        ControlState::Error,
        ControlState::Warning,
        ControlState::Success,
    ];
    for high in [false, true] {
        let mut markers = Vec::new();
        for state in states {
            let cues = state_cues(state, high);
            assert!(!cues.text.is_empty(), "{state:?} needs text");
            assert_ne!(cues.marker, Marker::None, "{state:?} needs a shape");
            markers.push(cues.marker);
        }
        markers.sort_by_key(|m| format!("{m:?}"));
        markers.dedup();
        assert_eq!(markers.len(), states.len(), "markers are distinct");
        assert!(state_cues(ControlState::Disabled, high).help_visible);
    }
    assert!(
        state_cues(ControlState::Focused, true).outline_px
            > state_cues(ControlState::Focused, false).outline_px
    );
}

#[test]
fn high_contrast_combines_with_every_theme_and_never_touches_artwork_settings() {
    let artwork = [
        ("color.foreground", text("#336699ff")),
        ("grid.columns", SettingValue::Integer(120)),
    ];
    let mut by_state = Vec::new();
    for contrast in ["on", "off", "system"] {
        for theme in ["system", "dark", "light"] {
            let app = vec![
                ("accessibility.high-contrast", text(contrast)),
                ("ui.theme", text(theme)),
            ];
            let settings = resolve(&layers(&app, &artwork), &Constraints::default());
            let policy = AccessibilityPolicy::resolve(
                &settings,
                SystemSignals {
                    reduced_motion: SystemSignal::Inactive,
                    high_contrast: SystemSignal::Active,
                    dark_theme: Some(false),
                },
                false,
            )
            .unwrap();
            let (chrome, fell_back) = chrome_theme(theme, Some(false), &policy);
            assert!(!fell_back);
            assert_eq!(chrome.high_contrast, contrast != "off");
            assert_eq!(
                chrome.base,
                if theme == "dark" {
                    Base::Dark
                } else {
                    Base::Light
                }
            );
            for (name, value) in &artwork {
                assert_eq!(settings.get_str(name).unwrap().effective(), value);
            }
            by_state.push(chrome);
        }
    }
    assert_eq!(by_state.len(), 9);
    let (chrome, fell_back) = chrome_theme(
        "system",
        None,
        &AccessibilityPolicy::resolve(
            &resolve(&layers(&[], &[]), &Constraints::default()),
            SystemSignals::UNAVAILABLE,
            false,
        )
        .unwrap(),
    );
    assert!(fell_back && chrome.base == Base::Light && !chrome.high_contrast);
}

fn actions() -> Vec<CriticalAction> {
    ["Apply", "Cancel", "Pause all", "Reset"]
        .into_iter()
        .map(|name| CriticalAction {
            name,
            min_width: 96,
            min_height: 32,
        })
        .collect()
}

#[test]
fn ui_scale_changes_never_change_the_wallpaper_grid() {
    let grid_keys = ["grid.columns", "grid.rows", "grid.cell-aspect", "grid.fit"];
    let mut snapshots = Vec::new();
    for scale in [0.75, 1.0, 2.0, 2.5] {
        let settings = resolve(
            &layers(
                &[("accessibility.ui-scale", SettingValue::Number(scale))],
                &[("grid.columns", SettingValue::Integer(140))],
            ),
            &Constraints::default(),
        );
        let policy =
            AccessibilityPolicy::resolve(&settings, signals(SystemSignal::Inactive), false)
                .unwrap();
        assert!((policy.ui_scale() - scale).abs() < f64::EPSILON);
        let grid: Vec<String> = grid_keys
            .iter()
            .map(|k| format!("{:?}", settings.get_str(k).unwrap().effective()))
            .collect();
        let others: Vec<String> = settings
            .iter()
            .filter(|(k, _)| k.as_str() != "accessibility.ui-scale")
            .map(|(k, v)| format!("{}={:?}/{:?}", k.as_str(), v.requested(), v.effective()))
            .collect();
        snapshots.push((grid, others));
    }
    assert!(snapshots.windows(2).all(|pair| pair[0] == pair[1]));
}

#[test]
fn crossing_monitors_updates_control_scale_only() {
    let scale = ControlScale::new(1.0, 1.0).unwrap();
    let moved = scale.moved_to_monitor(2.0).unwrap();
    assert!((moved.factor() - 2.0).abs() < f64::EPSILON);
    let back = moved.moved_to_monitor(1.0).unwrap();
    assert_eq!(back, scale);
    assert!(ControlScale::new(f64::NAN, 1.0).is_none());
    assert!(ControlScale::new(1.0, 0.0).is_none());
    assert!(scale.moved_to_monitor(-1.0).is_none());
}

#[test]
fn critical_actions_stay_reachable_at_200_percent_and_narrow_windows() {
    let list = actions();
    let wide =
        plan_critical_actions(&list, ControlScale::new(1.0, 1.0).unwrap(), 1200, 800).unwrap();
    assert_eq!(wide.arrangement, Arrangement::Row);
    assert!(wide.overflow.is_empty());

    // 200 percent in a narrow window: the row cannot fit, so the actions stack.
    let scale = ControlScale::new(2.0, 1.0).unwrap();
    let narrow = plan_critical_actions(&list, scale, 420, 700).unwrap();
    assert_eq!(narrow.arrangement, Arrangement::Stacked);
    assert_eq!(narrow.visible.len() + narrow.overflow.len(), list.len());
    assert!(narrow.overflow.is_empty());

    // Short and narrow: Apply and Cancel stay pinned, the rest move to a menu.
    let short = plan_critical_actions(&list, scale, 420, 230).unwrap();
    assert!(short.visible.starts_with(&["Apply", "Cancel"]));
    assert_eq!(short.visible.len() + short.overflow.len(), list.len());
    assert!(!short.overflow.is_empty());

    // Impossible windows are an error, not silent clipping.
    assert_eq!(
        plan_critical_actions(&list, scale, 150, 700),
        Err(LayoutError::WindowTooSmall)
    );
    assert_eq!(
        plan_critical_actions(&list, scale, 420, 100),
        Err(LayoutError::WindowTooSmall)
    );
    assert_eq!(
        plan_critical_actions(&[], scale, 420, 700),
        Err(LayoutError::NoActions)
    );
}
