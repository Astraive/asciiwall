use ascii_runtime::signals::{
    AudioPlayback, SignalLevel, SignalPolicy, SignalSource, Unavailable, availability, sanitize,
};

#[test]
fn sanitize_clamps_extremes_and_nonfinite_to_neutral() {
    assert_eq!(sanitize(f32::NAN), 0.0);
    assert_eq!(sanitize(f32::INFINITY), 0.0);
    assert_eq!(sanitize(f32::NEG_INFINITY), 0.0);
    assert_eq!(sanitize(-5.0), 0.0);
    assert_eq!(sanitize(9.0), 1.0);
    assert_eq!(sanitize(0.25), 0.25);
}

#[test]
fn silence_and_extremes_stay_in_range() {
    let mut l = SignalLevel::new(0.5, 0.25);
    for s in [0.0, 1e30, f32::NAN, -1e30, 1.0, f32::INFINITY] {
        let v = l.step(Some(s));
        assert!((0.0..=1.0).contains(&v));
    }
    let mut l = SignalLevel::new(1.0, 1.0);
    assert_eq!(l.step(Some(0.0)), 0.0);
}

#[test]
fn missing_samples_decay_to_neutral_not_maximum() {
    let mut l = SignalLevel::new(1.0, 0.5);
    l.step(Some(1.0));
    let mut prev = l.level();
    for _ in 0..40 {
        let v = l.step(None);
        assert!(v <= prev);
        prev = v;
    }
    assert!(prev < 1e-6);
}

#[test]
fn nothing_is_available_by_default() {
    for s in [
        SignalSource::SelectedFile,
        SignalSource::Load,
        SignalSource::Loopback,
        SignalSource::Microphone,
    ] {
        assert_eq!(
            availability(s, SignalPolicy::default(), false),
            Err(Unavailable::NotEnabled)
        );
    }
}

#[test]
fn capture_sources_never_available_and_denial_is_silent() {
    let granted = SignalPolicy {
        user_enabled: true,
        permission_granted: true,
        file_selected: true,
        allow_while_paused: true,
    };
    assert_eq!(
        availability(SignalSource::Microphone, granted, false),
        Err(Unavailable::NotImplemented)
    );
    assert_eq!(
        availability(SignalSource::Loopback, granted, false),
        Err(Unavailable::NotImplemented)
    );
    let denied = SignalPolicy {
        permission_granted: false,
        ..granted
    };
    assert_eq!(
        availability(SignalSource::Load, denied, false),
        Err(Unavailable::PermissionDenied)
    );
}

#[test]
fn file_analysis_requires_explicit_selection() {
    let p = SignalPolicy {
        user_enabled: true,
        ..SignalPolicy::default()
    };
    assert_eq!(
        availability(SignalSource::SelectedFile, p, false),
        Err(Unavailable::NoSelection)
    );
    let p = SignalPolicy {
        file_selected: true,
        ..p
    };
    assert_eq!(availability(SignalSource::SelectedFile, p, false), Ok(()));
}

#[test]
fn pause_or_lock_stops_unless_explicit_policy() {
    let p = SignalPolicy {
        user_enabled: true,
        permission_granted: true,
        ..Default::default()
    };
    assert_eq!(
        availability(SignalSource::Load, p, true),
        Err(Unavailable::PausedOrLocked)
    );
    let p = SignalPolicy {
        allow_while_paused: true,
        ..p
    };
    assert_eq!(availability(SignalSource::Load, p, true), Ok(()));
}

#[test]
fn audio_defaults_muted_and_never_duplicates() {
    let mut a = AudioPlayback::default();
    assert!(a.is_muted());
    assert!(!a.try_play(1));
    a.set_unmuted(true);
    assert!(a.try_play(1));
    assert!(!a.try_play(2));
    assert!(a.try_play(1));
    assert_eq!(a.owner(), Some(1));
    a.stop(2);
    assert_eq!(a.owner(), Some(1));
    a.set_unmuted(false);
    assert_eq!(a.owner(), None);
}
