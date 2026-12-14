//! QA-124 model-level coverage for EC-116 (many animated gallery entries) and EC-117 (unsupported
//! optional reaction). EC-118 (unsaved draft then output switch) is covered against the real
//! WPH-002 controller in `tests/editor_model/draft_apply.rs` (`panel` module).
//!
//! These are MODEL results: they prove the static-by-default decision, the bounded preview work
//! and the requested/effective distinction that the native front end binds to. They are not the
//! native walkthroughs EC-116 and EC-117 require (named Windows host, GPU, reviewer); those stay
//! recorded as not run in `tests/platform/ux_accessibility.md`. Run with
//! `cargo test -p ascii-ui --test ux_scenarios -- --nocapture` to print the receipts.

use std::fmt::Write as _;
use std::sync::Arc;

use ascii_config::{
    Constraints, Registry, SettingKey, SettingLayers, SettingSource, SettingValue,
    resolve_settings, standard_registry,
};
use ascii_core::MonitorId;
use ascii_ui::access_policy::{
    AccessibilityPolicy, PREVIEW_MOTION_MAX_DURATION_MS, PREVIEW_MOTION_MAX_FPS, SystemSignal,
    SystemSignals,
};
use ascii_ui::capability::{
    CapabilityConfidence, CapabilityFact, CapabilityScope, CapabilityState, HostCapabilities,
};
use ascii_ui::editor::{
    EditorAction, EditorModel, EditorPanel, SavedAssignment, SideEffect, UiCommand,
};
use ascii_ui::gallery::{
    Gallery, GalleryCommand, GalleryError, GalleryItem, MAX_THUMBNAIL_JOBS, THUMBNAIL_PREFETCH,
    Thumbnail, ThumbnailDisplay,
};
use ascii_ui::reaction::{
    Liveness, Reaction, ReactionStatus, reaction_constraints, reaction_statuses,
};
use ascii_ui::settings::ValueSource;
use sha2::{Digest, Sha256};

fn registry() -> Arc<Registry> {
    Arc::new(standard_registry().expect("standard registry"))
}

fn key(name: &str) -> SettingKey {
    SettingKey::new(name).unwrap()
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut out, byte| {
            write!(out, "{byte:02x}").unwrap();
            out
        })
}

fn policy(registry: &Registry, preview_motion: bool, reduced_motion: &str) -> AccessibilityPolicy {
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        key("accessibility.preview-motion"),
        SettingValue::Boolean(preview_motion),
    );
    layers.set(
        SettingSource::Application,
        key("accessibility.reduced-motion"),
        SettingValue::text(reduced_motion),
    );
    let effective = resolve_settings(registry, &layers, &Constraints::default()).unwrap();
    AccessibilityPolicy::resolve(
        &effective,
        SystemSignals {
            reduced_motion: SystemSignal::Inactive,
            high_contrast: SystemSignal::Inactive,
            dark_theme: None,
        },
        false,
    )
    .unwrap()
}

fn decodes(commands: &[GalleryCommand]) -> Vec<u64> {
    commands
        .iter()
        .filter_map(|command| match command {
            GalleryCommand::DecodeStill { ticket, .. } => Some(*ticket),
            _ => None,
        })
        .collect()
}

#[test]
fn ec_116_many_animated_entries_show_stills_with_bounded_preview_work() {
    let registry = registry();
    let items: Vec<GalleryItem> = (0..1000)
        .map(|index| GalleryItem {
            id: format!("pkg-{index:04}"),
            title: format!("Animated wallpaper {index}"),
            animated: true,
        })
        .collect();
    let fixture = items
        .iter()
        .map(|item| item.id.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let mut gallery = Gallery::new(items).unwrap();
    assert!(
        (0..gallery.len())
            .all(|index| gallery.display(index) == Some(ThumbnailDisplay::Placeholder))
    );
    assert_eq!(
        gallery.work().decodes_in_flight,
        0,
        "nothing decodes before a viewport"
    );

    // First screen: only the bounded number of still decodes start.
    let first = gallery.set_viewport(0, 24);
    let mut pending = decodes(&first);
    assert_eq!(pending.len(), MAX_THUMBNAIL_JOBS);
    let mut decoded = 0;
    let mut max_in_flight = 0;
    while let Some(ticket) = pending.pop() {
        max_in_flight = max_in_flight.max(gallery.work().decodes_in_flight);
        pending.extend(decodes(&gallery.thumbnail_ready(ticket, true)));
        decoded += 1;
    }
    assert_eq!(
        decoded,
        24 + THUMBNAIL_PREFETCH,
        "visible window plus prefetch only"
    );
    assert!(max_in_flight <= MAX_THUMBNAIL_JOBS);
    assert!((0..24).all(|index| gallery.display(index) == Some(ThumbnailDisplay::Still)));
    assert_eq!(gallery.thumbnail(500), Some(Thumbnail::Placeholder));

    // Scrolling far cancels in-flight work outside the window.
    let scrolled = gallery.set_viewport(400, 24);
    let in_flight: Vec<u64> = decodes(&scrolled);
    assert_eq!(in_flight.len(), MAX_THUMBNAIL_JOBS);
    let jump = gallery.set_viewport(900, 24);
    let cancelled = jump
        .iter()
        .filter(|command| matches!(command, GalleryCommand::CancelDecode { .. }))
        .count();
    assert_eq!(cancelled, MAX_THUMBNAIL_JOBS);
    assert!(
        gallery.thumbnail_ready(in_flight[0], true).is_empty(),
        "stale ticket ignored"
    );
    assert_eq!(gallery.work().decodes_in_flight, MAX_THUMBNAIL_JOBS);

    // Motion is off by default: no entry plays, even on explicit request.
    let default_policy = policy(&registry, false, "off");
    assert_eq!(
        gallery.request_preview("pkg-0900", &default_policy),
        Err(GalleryError::MotionOff)
    );
    // Opted in: one bounded preview at a time; a second request moves it.
    let opted_in = policy(&registry, true, "off");
    let started = gallery.request_preview("pkg-0900", &opted_in).unwrap();
    assert_eq!(
        started,
        vec![GalleryCommand::StartPreview {
            id: "pkg-0900".to_owned(),
            max_fps: PREVIEW_MOTION_MAX_FPS,
            max_duration_ms: PREVIEW_MOTION_MAX_DURATION_MS,
        }]
    );
    let moved = gallery.request_preview("pkg-0901", &opted_in).unwrap();
    assert_eq!(
        moved[0],
        GalleryCommand::StopPreview {
            id: "pkg-0900".to_owned()
        }
    );
    assert_eq!(gallery.work().previews_playing, 1);
    assert_eq!(
        gallery.request_preview("pkg-0010", &opted_in),
        Err(GalleryError::NotVisible)
    );
    // Reduced motion holds preview motion off and stops the playing preview.
    let reduced = policy(&registry, true, "on");
    assert_eq!(gallery.policy_changed(&reduced).len(), 1);
    assert_eq!(gallery.work().previews_playing, 0);
    // Scrolling away stops a preview too.
    gallery.request_preview("pkg-0901", &opted_in).unwrap();
    let away = gallery.set_viewport(0, 24);
    assert!(away.contains(&GalleryCommand::StopPreview {
        id: "pkg-0901".to_owned()
    }));
    let tree = gallery.accessibility_model(1);
    assert!(tree.validate().is_empty());
    assert!(
        tree.nodes[0]
            .name
            .ends_with("animated wallpaper, shown as a still image")
    );
    println!(
        "QA-124 receipt ec=EC-116 level=model fixture_sha256={} result=pass outcome=1000 animated \
         entries drawn still by default; max {} still decodes in flight; {} decodes for a 24-entry \
         screen; motion refused by default; opted-in preview 1 at a time at {} fps for {} ms; \
         reduced motion and scrolling stop it",
        sha256(fixture.as_bytes()),
        MAX_THUMBNAIL_JOBS,
        24 + THUMBNAIL_PREFETCH,
        PREVIEW_MOTION_MAX_FPS,
        PREVIEW_MOTION_MAX_DURATION_MS
    );
}

fn caps(feature: &str, state: CapabilityState) -> HostCapabilities {
    let mut capabilities = HostCapabilities::default();
    capabilities
        .insert(
            CapabilityFact::new(
                feature,
                state,
                CapabilityConfidence::High,
                CapabilityScope::Session,
            )
            .unwrap(),
        )
        .unwrap();
    capabilities
}

#[test]
fn ec_117_unsupported_reaction_shows_requested_and_effective_and_never_blocks_apply() {
    let registry = registry();
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Package,
        key("interaction.pointer.mode"),
        SettingValue::text("attract"),
    );
    let unsupported = caps("pointer-position", CapabilityState::Unsupported);
    let effective =
        resolve_settings(&registry, &layers, &reaction_constraints(&unsupported)).unwrap();
    let status = ReactionStatus::of(Reaction::Pointer, &effective, &unsupported).unwrap();
    assert_eq!(status.requested, "attract");
    assert_eq!(status.effective, "none");
    assert!(status.differs());
    assert_eq!(status.source, ValueSource::Package);
    assert_eq!(
        status.rule.as_deref(),
        Some("uix.reaction.pointer-position")
    );
    assert!(matches!(status.liveness, Liveness::Unavailable(_)));
    assert_eq!(
        status.effective_label(),
        "Not running (needs pointer-position)"
    );
    let explanation = status.explanation();
    assert!(explanation.contains("requested attract from package suggestion"));
    assert!(explanation.contains("effective none"));
    assert!(explanation.contains("not supported on this system"));
    assert!(explanation.contains("Apply still saves the look"));
    assert_eq!(status.grant_offer(), None, "unsupported is never prompted");
    let node = status.access_node();
    assert_eq!(
        node.value.as_deref(),
        Some("requested attract, Not running (needs pointer-position)")
    );

    // Permission required: a separate grant is offered, nothing observed meanwhile.
    let ask = caps("pointer-position", CapabilityState::PermissionRequired);
    let effective_ask = resolve_settings(&registry, &layers, &reaction_constraints(&ask)).unwrap();
    let pending = ReactionStatus::of(Reaction::Pointer, &effective_ask, &ask).unwrap();
    assert_eq!(
        pending.grant_offer(),
        Some(SideEffect::ObserverGrant {
            feature: "pointer-position".to_owned()
        })
    );
    // Available: live; and an unrequested reaction is simply off.
    let live_caps = caps("pointer-position", CapabilityState::Available);
    let live_effective =
        resolve_settings(&registry, &layers, &reaction_constraints(&live_caps)).unwrap();
    let statuses = reaction_statuses(&live_effective, &live_caps);
    assert_eq!(statuses.len(), 3);
    assert_eq!(statuses[0].liveness, Liveness::Live);
    assert_eq!(statuses[1].liveness, Liveness::Off);

    // The editor keeps Apply available and the capability explanation visible.
    let monitor = MonitorId::new([7; 16]).unwrap();
    let mut editor = EditorModel::new(registry.clone(), reaction_constraints(&unsupported));
    editor
        .dispatch(EditorAction::OutputsChanged(vec![(
            monitor,
            SavedAssignment {
                content: "reactive.awp".to_owned(),
                layers: layers.clone(),
                revision: 3,
            },
        )]))
        .unwrap();
    editor
        .dispatch(EditorAction::CapabilitiesChanged(unsupported.clone()))
        .unwrap();
    editor.set_required_feature(Some("pointer-position".to_owned()));
    editor
        .dispatch(EditorAction::Edit {
            key: "interaction.pointer.strength".to_owned(),
            value: SettingValue::Number(0.75),
        })
        .unwrap();
    let panel = EditorPanel::build(&editor);
    assert!(
        panel
            .capability
            .as_deref()
            .unwrap()
            .contains("Preview and Apply still work")
    );
    let commands = editor.dispatch(EditorAction::Apply).unwrap();
    assert!(
        commands
            .iter()
            .any(|command| matches!(command, UiCommand::ApplyAssignment(_)))
    );
    println!(
        "QA-124 receipt ec=EC-117 level=model result=pass outcome=pointer reaction requested \
         attract (package) / effective none with rule uix.reaction.pointer-position and missing \
         pointer-position; request kept; no grant offered when unsupported, separate grant when \
         permission is required; Apply still emitted; explanation: {explanation}"
    );
}
