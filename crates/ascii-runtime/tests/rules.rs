use ascii_runtime::power::PauseReason;
use ascii_runtime::rules::{
    Action, Condition, Constraints, Override, Rule, RuleError, RuleLimits, RuleOrigin, RuleSet,
    RuleStatus, SignalKind, SignalSet, SignalValue, Test, Tri, parse_rule,
};

fn cond(signal: SignalKind, test: Test) -> Condition {
    Condition { signal, test }
}

fn set_param(id: &str, origin: RuleOrigin, priority: i32, key: &str, value: i32) -> Rule {
    Rule {
        id: id.to_owned(),
        enabled: true,
        origin,
        trigger: cond(SignalKind::Pointer, Test::Is { value: true }),
        conditions: vec![],
        priority,
        cooldown_ms: 1000,
        action: Action::SetParameter {
            key: key.to_owned(),
            value,
        },
    }
}

fn pointer_on() -> SignalSet {
    SignalSet::from_samples([(SignalKind::Pointer, SignalValue::Bool(true))])
}

fn set(rules: Vec<Rule>) -> RuleSet {
    let mut s = RuleSet::new(RuleLimits::default());
    for r in rules {
        s.add(r).unwrap();
    }
    s
}

#[test]
fn priority_then_id_and_arrival_order_independence() {
    let rules = || {
        vec![
            set_param("b", RuleOrigin::User, 5, "glow", 1),
            set_param("a", RuleOrigin::User, 5, "glow", 2),
            set_param("c", RuleOrigin::User, 9, "glow", 3),
            set_param("d", RuleOrigin::User, 1, "speed", 4),
        ]
    };
    let samples = [
        (SignalKind::Pointer, SignalValue::Bool(true)),
        (SignalKind::Button, SignalValue::Bool(false)),
        (SignalKind::Power, SignalValue::Level(80)),
    ];
    let mut reversed = samples.clone();
    reversed.reverse();
    let c = Constraints::default();
    let a = set(rules()).evaluate(0, &SignalSet::from_samples(samples), &c);
    let b = set(rules()).evaluate(0, &SignalSet::from_samples(reversed), &c);
    assert_eq!(a, b);
    let ids: Vec<_> = a.intents.iter().map(|i| i.rule_id.as_str()).collect();
    assert_eq!(ids, ["c", "d"]);
    let statuses: Vec<_> = a
        .snapshot
        .rules
        .iter()
        .map(|r| (r.rule_id.as_str(), r.status.clone()))
        .collect();
    assert!(statuses.contains(&(
        "a",
        RuleStatus::Overridden(Override::HigherRule("c".into()))
    )));
}

#[test]
fn tie_breaks_by_stable_id() {
    let mut s = set(vec![
        set_param("zeta", RuleOrigin::User, 5, "glow", 1),
        set_param("alpha", RuleOrigin::User, 5, "glow", 2),
    ]);
    let e = s.evaluate(0, &pointer_on(), &Constraints::default());
    assert_eq!(e.intents.len(), 1);
    assert_eq!(e.intents[0].rule_id, "alpha");
}

#[test]
fn conflicting_samples_are_unknown_and_neutral() {
    let signals = SignalSet::from_samples([
        (SignalKind::Pointer, SignalValue::Bool(true)),
        (SignalKind::Pointer, SignalValue::Bool(false)),
    ]);
    let mut s = set(vec![set_param("a", RuleOrigin::User, 1, "glow", 1)]);
    let e = s.evaluate(0, &signals, &Constraints::default());
    assert!(e.intents.is_empty());
    assert_eq!(e.snapshot.rules[0].status, RuleStatus::Unknown);
    assert_eq!(
        e.snapshot.rules[0].conditions,
        vec![(SignalKind::Pointer, Tri::Unknown)]
    );
}

#[test]
fn unavailable_signal_and_disabled_rule_are_neutral() {
    let mut idle = set_param("idle", RuleOrigin::User, 1, "glow", 1);
    idle.trigger = cond(SignalKind::Idle, Test::AtLeast { bound: 300 });
    let mut off = set_param("off", RuleOrigin::User, 2, "speed", 1);
    off.enabled = false;
    let mut s = set(vec![idle, off]);
    let e = s.evaluate(0, &pointer_on(), &Constraints::default());
    assert!(e.intents.is_empty());
    let st: Vec<_> = e.snapshot.rules.iter().map(|r| r.status.clone()).collect();
    assert!(st.contains(&RuleStatus::Unknown) && st.contains(&RuleStatus::Disabled));
}

#[test]
fn overnight_time_range_wraps() {
    let mut r = set_param("night", RuleOrigin::User, 1, "dim", 500);
    r.trigger = cond(
        SignalKind::Time,
        Test::Between {
            start: 22 * 60,
            end: 6 * 60,
        },
    );
    let mut s = set(vec![r]);
    let at = |m| SignalSet::from_samples([(SignalKind::Time, SignalValue::Level(m))]);
    assert_eq!(
        s.evaluate(0, &at(23 * 60), &Constraints::default())
            .intents
            .len(),
        1
    );
    let e = s.evaluate(5000, &at(12 * 60), &Constraints::default());
    assert_eq!(e.snapshot.rules[0].status, RuleStatus::NotMatched);
}

#[test]
fn safety_then_user_pause_override_and_are_explained() {
    let mut s = set(vec![set_param("a", RuleOrigin::User, 1, "glow", 1)]);
    let mut c = Constraints::default();
    c.hard_safety.insert(PauseReason::SessionLocked);
    c.user_pause = true;
    let e = s.evaluate(0, &pointer_on(), &c);
    assert!(e.intents.is_empty());
    assert_eq!(
        e.snapshot.overriding,
        Some(Override::HardSafety(PauseReason::SessionLocked))
    );
    c.hard_safety.clear();
    let e = s.evaluate(1, &pointer_on(), &c);
    assert_eq!(e.snapshot.overriding, Some(Override::UserPause));
    assert_eq!(
        e.snapshot.rules[0].status,
        RuleStatus::Overridden(Override::UserPause)
    );
    c.user_pause = false;
    assert_eq!(s.evaluate(2, &pointer_on(), &c).intents.len(), 1);
}

#[test]
fn manual_lock_beats_user_and_package_rules() {
    let mut s = set(vec![
        set_param("pkg", RuleOrigin::Package, 100, "glow", 1),
        set_param("usr", RuleOrigin::User, 1, "glow", 2),
    ]);
    let mut c = Constraints::default();
    c.manual_locks.insert("glow".into());
    let e = s.evaluate(0, &pointer_on(), &c);
    assert!(e.intents.is_empty());
    assert_eq!(
        e.snapshot.overriding,
        Some(Override::ManualLock("glow".into()))
    );
}

#[test]
fn user_rule_outranks_package_rule_on_same_slot() {
    let mut s = set(vec![
        set_param("pkg", RuleOrigin::Package, 100, "glow", 1),
        set_param("usr", RuleOrigin::User, 1, "glow", 2),
    ]);
    let e = s.evaluate(0, &pointer_on(), &Constraints::default());
    assert_eq!(e.intents.len(), 1);
    assert_eq!(e.intents[0].rule_id, "usr");
    assert_eq!(e.intents[0].origin, RuleOrigin::User);
}

#[test]
fn cooldown_and_idempotence() {
    let mut s = set(vec![set_param("a", RuleOrigin::User, 1, "glow", 1)]);
    let c = Constraints::default();
    assert_eq!(s.evaluate(0, &pointer_on(), &c).intents.len(), 1);
    let e = s.evaluate(500, &pointer_on(), &c);
    assert_eq!(e.snapshot.rules[0].status, RuleStatus::CoolingDown);
    // After cooldown the identical action is redundant, not re-emitted.
    let e = s.evaluate(2000, &pointer_on(), &c);
    assert!(e.intents.is_empty());
    assert_eq!(e.snapshot.rules[0].status, RuleStatus::Redundant);
}

#[test]
fn recursive_trigger_stays_bounded() {
    // Each rule's action feeds the other's trigger; both fire once, then stop.
    let mut a = set_param("a", RuleOrigin::User, 2, "x", 1);
    a.cooldown_ms = 0;
    let mut b = set_param("b", RuleOrigin::User, 1, "y", 1);
    b.cooldown_ms = 0;
    b.trigger = cond(SignalKind::Button, Test::Is { value: true });
    let mut s = set(vec![a, b]);
    let mut calls = 0;
    let e = s.evaluate_with_feedback(0, &pointer_on(), &Constraints::default(), &mut |action| {
        calls += 1;
        match action {
            Action::SetParameter { key, .. } if key == "x" => {
                vec![(SignalKind::Button, SignalValue::Bool(true))]
            }
            _ => vec![(SignalKind::Pointer, SignalValue::Bool(true))],
        }
    });
    assert_eq!(e.intents.len(), 2);
    assert_eq!(calls, 2);
    assert!(e.snapshot.passes <= RuleLimits::default().max_passes);
}

#[test]
fn action_storm_is_capped_by_budgets() {
    let limits = RuleLimits {
        max_actions: 3,
        max_rules: 200,
        ..RuleLimits::default()
    };
    let mut s = RuleSet::new(limits);
    for i in 0..100 {
        s.add(set_param(
            &format!("r{i:03}"),
            RuleOrigin::User,
            0,
            &format!("k{i}"),
            1,
        ))
        .unwrap();
    }
    let e = s.evaluate(0, &pointer_on(), &Constraints::default());
    assert_eq!(e.intents.len(), 3);
    assert!(e.snapshot.budget_exhausted);

    let limits = RuleLimits {
        max_condition_evaluations: 10,
        max_rules: 200,
        ..RuleLimits::default()
    };
    let mut s = RuleSet::new(limits);
    for i in 0..100 {
        s.add(set_param(
            &format!("r{i:03}"),
            RuleOrigin::User,
            0,
            &format!("k{i}"),
            1,
        ))
        .unwrap();
    }
    let e = s.evaluate(0, &pointer_on(), &Constraints::default());
    assert!(e.intents.len() <= 10);
    assert!(e.snapshot.budget_exhausted);
}

#[test]
fn rule_count_and_condition_bounds() {
    let mut s = RuleSet::new(RuleLimits {
        max_rules: 1,
        ..RuleLimits::default()
    });
    s.add(set_param("a", RuleOrigin::User, 0, "k", 1)).unwrap();
    assert_eq!(
        s.add(set_param("b", RuleOrigin::User, 0, "k", 1)),
        Err(RuleError::LimitExceeded)
    );
    let mut many = set_param("c", RuleOrigin::User, 0, "k", 1);
    many.conditions = vec![cond(SignalKind::Button, Test::Is { value: true }); 9];
    assert_eq!(
        RuleSet::new(RuleLimits::default()).add(many),
        Err(RuleError::LimitExceeded)
    );
}

#[test]
fn forbidden_actions_are_rejected() {
    let template = |action: &str| {
        format!(
            r#"{{"id":"x","enabled":true,"trigger":{{"signal":"pointer","test":{{"op":"is","value":true}}}},
            "priority":1,"cooldown_ms":0,"action":{action}}}"#
        )
    };
    for kind in [
        "install_package",
        "open_url",
        "run_shell",
        "write_file",
        "grant_permission",
        "set_os_setting",
    ] {
        let json = template(&format!(r#"{{"kind":"{kind}","target":"x"}}"#));
        assert!(
            matches!(
                parse_rule(&json, RuleOrigin::Package),
                Err(RuleError::ForbiddenAction(_))
            ),
            "{kind}"
        );
    }
    // Smuggled URL/command fields on an allowed kind are rejected too.
    let json = template(r#"{"kind":"set_parameter","key":"glow","value":1,"url":"http://evil"}"#);
    assert!(matches!(
        parse_rule(&json, RuleOrigin::Package),
        Err(RuleError::Invalid(_))
    ));
    let ok = template(r#"{"kind":"set_parameter","key":"glow","value":1}"#);
    let rule = parse_rule(&ok, RuleOrigin::Package).unwrap();
    assert_eq!(rule.origin, RuleOrigin::Package);
    // A package cannot claim User origin through data.
    let spoof = ok.replace(r#""id":"x""#, r#""id":"x","origin":"User""#);
    assert!(parse_rule(&spoof, RuleOrigin::Package).is_err());
}

#[test]
fn identifiers_reject_urls_paths_and_commands() {
    for bad in ["http://x", "c:/win", "../x", "a b", "rm -rf;", "UPPER", ""] {
        let mut r = set_param("ok", RuleOrigin::User, 0, "k", 1);
        r.action = Action::SwitchPreset {
            preset: bad.to_owned(),
        };
        assert_eq!(
            RuleSet::new(RuleLimits::default()).add(r),
            Err(RuleError::InvalidIdentifier),
            "{bad}"
        );
    }
}

#[test]
fn package_rules_are_scene_only() {
    let mut machine = set_param("m", RuleOrigin::Package, 0, "k", 1);
    machine.trigger = cond(
        SignalKind::Application,
        Test::AppIs {
            id: "game.exe".into(),
        },
    );
    let mut s = RuleSet::new(RuleLimits::default());
    assert_eq!(s.add(machine), Err(RuleError::PackageScope));
    let mut pause = set_param("p", RuleOrigin::Package, 0, "k", 1);
    pause.action = Action::Pause {
        reason: "mine".into(),
    };
    assert_eq!(s.add(pause), Err(RuleError::PackageScope));
    let mut preset = set_param("q", RuleOrigin::Package, 0, "k", 1);
    preset.action = Action::SwitchPreset {
        preset: "other".into(),
    };
    assert_eq!(s.add(preset), Err(RuleError::PackageScope));
}

#[test]
fn portable_export_excludes_user_local_rules_and_inspector_hides_app_ids() {
    let mut app = set_param("app", RuleOrigin::User, 5, "k", 1);
    app.trigger = cond(
        SignalKind::Application,
        Test::AppIs {
            id: "secret-game.exe".into(),
        },
    );
    app.action = Action::Pause {
        reason: "game".into(),
    };
    let mut sched = set_param("sched", RuleOrigin::User, 5, "dim", 1);
    sched.trigger = cond(SignalKind::Time, Test::Between { start: 0, end: 60 });
    let mut s = set(vec![
        app,
        sched,
        set_param("scene", RuleOrigin::Package, 0, "glow", 1),
    ]);
    let exported = s.portable_export();
    assert_eq!(exported.len(), 1);
    let json = serde_json::to_string(&exported).unwrap();
    assert!(
        !json.contains("secret-game")
            && !json.contains("application")
            && !json.contains("\"time\"")
    );

    let signals = SignalSet::from_samples([
        (
            SignalKind::Application,
            SignalValue::App("secret-game.exe".into()),
        ),
        (SignalKind::Pointer, SignalValue::Bool(true)),
    ]);
    let e = s.evaluate(0, &signals, &Constraints::default());
    assert!(
        e.intents
            .iter()
            .any(|i| matches!(i.action, Action::Pause { .. }))
    );
    let snapshot = serde_json::to_string(&e.snapshot).unwrap();
    assert!(!snapshot.contains("secret-game"));
}

#[test]
fn package_unload_removes_only_package_rules() {
    let mut s = set(vec![
        set_param("u", RuleOrigin::User, 0, "a", 1),
        set_param("p", RuleOrigin::Package, 0, "b", 1),
    ]);
    s.remove_package_rules();
    assert!(s.portable_export().is_empty());
    assert_eq!(
        s.evaluate(0, &pointer_on(), &Constraints::default())
            .intents
            .len(),
        1
    );
}
