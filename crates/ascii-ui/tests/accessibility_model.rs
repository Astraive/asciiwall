//! ACC-003: localized messages, stable identifiers, safe names, locale fallback and layout.

use std::sync::Arc;

use ascii_config::{
    Constraints, EffectiveSettings, Registry, ResolveError, SettingKey, SettingLayers,
    SettingSource, SettingValue, resolve_settings, ui_descriptors,
};
use ascii_ui::accessibility::{
    announce_file_not_found, announce_ui_scale, effective_columns, visual_index, wrap_label,
};
use ascii_ui::locale::{
    Arg, Date, Locale, MAX_NAME_CHARS, MessageKey, NameError, Plural, SUPPORTED_LOCALES,
    explain_artwork_glyph, format_message, pseudo_localize, resolve_ui_locale, validate_name,
};

fn loc(tag: &str) -> Locale {
    Locale::new(tag).unwrap()
}

fn resolve(value: &str) -> Result<EffectiveSettings, ResolveError> {
    let registry = Arc::new(Registry::new(ui_descriptors()).unwrap());
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        SettingKey::new("ui.language").unwrap(),
        SettingValue::text(value),
    );
    resolve_settings(&registry, &layers, &Constraints::default())
}

fn effective_language(value: &str) -> EffectiveSettings {
    resolve(value).unwrap()
}

#[test]
fn identifiers_are_stable_english_dotted_and_unique() {
    let ids: Vec<&str> = MessageKey::ALL.iter().map(|k| k.id()).collect();
    assert_eq!(ids[0], "nav.library");
    assert_eq!(ids[4], "progress.items");
    assert_eq!(ids[5], "status.applied-to-displays");
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len());
    for id in ids {
        assert!(
            id.is_ascii() && id.contains('.') && !id.contains(' '),
            "{id}"
        );
    }
    // Identifiers do not change with locale; only the human text does.
    assert_eq!(MessageKey::NavLibrary.id(), "nav.library");
    assert_eq!(
        format_message(loc("de"), MessageKey::NavLibrary, &[]),
        "Bibliothek"
    );
}

#[test]
fn plurals_numbers_and_dates_localize() {
    let items = |tag: &str, n: u64| {
        format_message(
            loc(tag),
            MessageKey::ProgressItems,
            &[("count", Arg::Count(n))],
        )
    };
    assert_eq!(items("en", 1), "1 item processed");
    assert_eq!(items("en", 1234), "1,234 items processed");
    assert_eq!(items("de", 1), "1 Element verarbeitet");
    assert_eq!(items("de", 1234), "1.234 Elemente verarbeitet");
    // Arabic has six plural categories and Arabic-Indic digits.
    let ar = loc("ar");
    assert_eq!(ar.plural(0), Plural::Zero);
    assert_eq!(ar.plural(2), Plural::Two);
    assert_eq!(ar.plural(7), Plural::Few);
    assert_eq!(ar.plural(11), Plural::Many);
    assert_eq!(ar.plural(100), Plural::Other);
    assert_eq!(items("ar", 7), "تمت معالجة ٧ عناصر");
    assert_eq!(items("ar", 12), "تمت معالجة ١٢ عنصرًا");
    assert_eq!(items("ar", 2), "تمت معالجة عنصرين");

    assert_eq!(loc("en").format_decimal(1234.5, 2), "1,234.50");
    assert_eq!(loc("de").format_decimal(1234.5, 2), "1.234,50");
    assert_eq!(loc("ar").format_decimal(1.5, 1), "١\u{066B}٥");
    assert_eq!(loc("de").format_decimal(-0.25, 2), "-0,25");

    let date = Date::new(2026, 12, 14).unwrap();
    assert_eq!(loc("en").format_date(date), "2026-12-14");
    assert_eq!(loc("de").format_date(date), "14.12.2026");
    assert_eq!(loc("ar").format_date(date), "١٤/١٢/٢٠٢٦");
    assert!(Date::new(2026, 2, 29).is_none());
    assert!(Date::new(2028, 2, 29).is_some());
    assert!(Date::new(2026, 13, 1).is_none());

    let applied = format_message(
        loc("de"),
        MessageKey::AppliedToDisplays,
        &[("count", Arg::Count(2)), ("date", Arg::Date(date))],
    );
    assert_eq!(applied, "Auf 2 Bildschirme angewendet am 14.12.2026");
}

#[test]
fn unsupported_locale_falls_back_visibly_without_rewriting_the_request() {
    let fr = resolve_ui_locale(&effective_language("fr-CA"), "en-US").unwrap();
    assert_eq!(fr.requested(), "fr-CA");
    assert_eq!(fr.locale().tag(), "en");
    assert!(SUPPORTED_LOCALES.contains(&fr.locale().tag()));
    let notice = fr.fallback_notice().expect("visible fallback");
    assert!(
        notice.contains("fr-CA") && notice.contains("not supported"),
        "{notice}"
    );

    // Registry default stays exactly `system`; an unsupported system locale is also visible.
    let system = resolve_ui_locale(&effective_language("system"), "ja-JP").unwrap();
    assert_eq!(system.requested(), "system");
    assert_eq!(system.locale().tag(), "en");
    assert!(system.fallback_notice().unwrap().contains("ja-JP"));

    // Supported cases: exact, primary-subtag and system resolution carry no notice.
    let de = resolve_ui_locale(&effective_language("de-AT"), "en-US").unwrap();
    assert_eq!(de.locale().tag(), "de");
    assert!(de.fallback_notice().is_none());
    let sys = resolve_ui_locale(&effective_language("system"), "ar-EG").unwrap();
    assert_eq!(sys.locale().tag(), "ar");
    assert!(sys.locale().is_rtl());

    // Malformed tags are rejected at resolution of settings, never persisted as effective state.
    assert!(resolve("not a locale").is_err());
    // A hostile system locale is never echoed into the notice.
    let hostile =
        resolve_ui_locale(&effective_language("system"), "C:\\Users\\me\\secret").unwrap();
    assert!(!hostile.fallback_notice().unwrap().contains("secret"));
}

#[test]
fn names_stay_unicode_and_inert_but_unsafe_names_are_rejected_unchanged() {
    for ok in ["Sunset", "日本の夕焼け", "שקיעה", "غروب الشمس", "Ünïcode ✓"]
    {
        assert_eq!(validate_name(ok).unwrap().as_str(), ok);
    }
    assert_eq!(validate_name("a\nb"), Err(NameError::ControlCharacter));
    assert_eq!(validate_name("a\u{0}b"), Err(NameError::ControlCharacter));
    assert_eq!(
        validate_name("x\u{202E}gpj"),
        Err(NameError::ControlCharacter)
    );
    assert_eq!(validate_name("   "), Err(NameError::Empty));
    let long = "é".repeat(MAX_NAME_CHARS + 1);
    assert_eq!(
        validate_name(&long),
        Err(NameError::TooLong {
            max_chars: MAX_NAME_CHARS
        })
    );
    assert!(validate_name(&"é".repeat(MAX_NAME_CHARS)).is_ok());

    // A name that looks like a template, key, path or markup is only ever a value.
    let sneaky = validate_name("{count} nav.library ..\\..\\x <b>hi</b> {name}").unwrap();
    let text = format_message(
        loc("en"),
        MessageKey::ErrorFileNotFound,
        &[("name", Arg::Name(sneaky.clone()))],
    );
    assert!(
        text.contains("{count} nav.library ..\\..\\x <b>hi</b> {name}"),
        "{text}"
    );
    assert_eq!(text.matches("The file").count(), 1);
}

#[test]
fn announcements_carry_names_only_never_paths_or_titles() {
    let name = validate_name("Beach").unwrap();
    for tag in SUPPORTED_LOCALES {
        let text = announce_file_not_found(loc(tag), &name);
        assert!(text.contains("Beach"), "{tag}: {text}");
        assert!(
            !text.contains('\\') && !text.contains(":/"),
            "{tag}: {text}"
        );
    }
    let scale = announce_ui_scale(loc("de"), 2.0);
    assert_eq!(scale.text(), "Einstellungen: Skalierung 2,00");
    let invalid = format_message(loc("en"), MessageKey::ErrorInvalidName, &[]);
    assert_eq!(invalid, "That name is not valid; nothing was changed.");
}

#[test]
fn long_pseudo_and_rtl_labels_wrap_at_narrow_and_200_percent_without_loss() {
    let pseudo = format_message(
        loc("en-XA"),
        MessageKey::AppliedToDisplays,
        &[
            ("count", Arg::Count(3)),
            ("date", Arg::Date(Date::new(2026, 1, 2).unwrap())),
        ],
    );
    assert!(pseudo.starts_with('[') && pseudo.ends_with(']'));
    assert!(pseudo.len() > "Applied to 3 displays on 2026-01-02".len() * 13 / 10);
    assert_eq!(pseudo_localize("{x} ok"), "[{x} ók~]");

    assert_eq!(effective_columns(80, 2.0), 40);
    assert_eq!(effective_columns(30, 2.5), 12);
    assert_eq!(effective_columns(0, f64::NAN), 1);

    let ar = format_message(
        loc("ar"),
        MessageKey::LanguageFallbackRequested,
        &[
            ("requested", Arg::tag("fr").unwrap()),
            ("effective", Arg::tag("ar").unwrap()),
        ],
    );
    for (text, width) in [
        (pseudo.as_str(), 12usize),
        (ar.as_str(), 10),
        (ar.as_str(), 1),
    ] {
        let lines = wrap_label(text, width);
        assert!(
            lines.iter().all(|l| l.chars().count() <= width),
            "{lines:?}"
        );
        let rejoined: String = lines.concat().split_whitespace().collect();
        let original: String = text.split_whitespace().collect();
        assert_eq!(rejoined, original, "no characters dropped at width {width}");
    }
    let long_name = validate_name(&"שלום".repeat(16)).unwrap();
    let lines = wrap_label(long_name.as_str(), 8);
    assert_eq!(lines.concat(), long_name.as_str());
}

#[test]
fn focus_order_is_logical_and_rtl_only_mirrors_position() {
    let count = 4;
    let order: Vec<usize> = (0..count).collect();
    assert_eq!(
        order
            .iter()
            .map(|&i| visual_index(i, count, false))
            .collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
    assert_eq!(
        order
            .iter()
            .map(|&i| visual_index(i, count, true))
            .collect::<Vec<_>>(),
        [3, 2, 1, 0]
    );
    assert_eq!(visual_index(9, count, true), 9);
}

#[test]
fn artwork_limits_do_not_restrict_translated_ui_text() {
    assert!(explain_artwork_glyph('e').is_none());
    assert!(
        explain_artwork_glyph('\u{0301}')
            .unwrap()
            .contains("Combining")
    );
    assert!(explain_artwork_glyph('\u{202E}').unwrap().contains("Bidi"));
    assert!(explain_artwork_glyph('日').unwrap().contains("two cells"));
    // The same glyphs are fine in translated UI strings and names.
    assert!(!format_message(loc("ar"), MessageKey::NavLibrary, &[]).is_empty());
    assert!(validate_name("日本").is_ok());
}

// ---------------------------------------------------------------------------------------------
// ACC-001: keyboard-complete controls and accessible-semantics model completeness.
// These checks validate the MODEL; they are not screen-reader operation evidence.
// ---------------------------------------------------------------------------------------------

mod semantics {
    use std::collections::BTreeSet;

    use ascii_config::{Constraints, SettingLayers, resolve_settings};
    use ascii_ui::accessibility::model::{
        AccessNode, ControlClass, FocusManager, IssueKind, KeyAction, ModalSpec, Role,
        UiAccessibilityModel, exposes_private_text, neutral_denial_message, safe_announcement,
        sample_rectangle_description,
    };
    use ascii_ui::controls::{Availability, SourceKind, build_controls, editor_registry};

    fn controls_model() -> UiAccessibilityModel {
        let registry = editor_registry().unwrap();
        let effective = resolve_settings(
            &registry,
            &SettingLayers::default(),
            &Constraints::default(),
        )
        .unwrap();
        let controls =
            build_controls(&registry, &effective, SourceKind::Raster, &BTreeSet::new()).unwrap();
        UiAccessibilityModel::from_controls(&controls, 100)
    }

    fn kinds(model: &UiAccessibilityModel, id: &str) -> Vec<IssueKind> {
        model
            .validate()
            .into_iter()
            .filter(|issue| issue.id == id)
            .map(|issue| issue.kind)
            .collect()
    }

    #[test]
    fn real_controls_workflow_and_shell_models_are_complete() {
        let model = controls_model()
            .merged(UiAccessibilityModel::shell())
            .merged(UiAccessibilityModel::workflow(1000));
        assert_eq!(model.validate(), vec![]);
        assert!(model.flow_gaps().is_empty());
        let classes: BTreeSet<_> = model
            .nodes
            .iter()
            .map(|n| format!("{:?}", n.class))
            .collect();
        for class in [
            "Slider",
            "NumericEntry",
            "Toggle",
            "Button",
            "TextInput",
            "ListItem",
        ] {
            assert!(classes.contains(class), "{class} control class covered");
        }
    }

    #[test]
    fn every_slider_has_a_numeric_entry_with_bounds_and_unit_in_its_label() {
        let model = controls_model();
        let sliders: Vec<_> = model
            .nodes
            .iter()
            .filter(|n| n.class == ControlClass::Slider)
            .collect();
        assert!(!sliders.is_empty());
        for slider in sliders {
            assert!(slider.bounds.is_some());
            let entry = model
                .nodes
                .iter()
                .find(|n| n.id == format!("{}.entry", slider.id))
                .expect("typed numeric alternative");
            assert_eq!(entry.bounds, slider.bounds);
            assert!(entry.keyboard.contains(&KeyAction::TypeValue));
        }
        assert!(model.nodes.iter().any(|n| n.name.contains("(cells)")));
    }

    #[test]
    fn removing_each_metadata_field_is_detected_per_control_class() {
        let classes = [
            ControlClass::Button,
            ControlClass::Toggle,
            ControlClass::Choice,
            ControlClass::Slider,
            ControlClass::NumericEntry,
            ControlClass::TextInput,
            ControlClass::ListItem,
            ControlClass::Dialog,
        ];
        for class in classes {
            let make = || {
                let mut node = AccessNode::new("c", class, "Control", 1);
                if matches!(class, ControlClass::Slider | ControlClass::NumericEntry) {
                    node = node.with_bounds(0.0, 10.0);
                }
                if node.value.is_some() {
                    node.value = Some("1".to_owned());
                }
                node
            };
            let check = |node: AccessNode, expected: IssueKind| {
                let model = UiAccessibilityModel {
                    nodes: vec![node],
                    ..UiAccessibilityModel::default()
                };
                assert!(
                    kinds(&model, "c").contains(&expected),
                    "{class:?} {expected:?}"
                );
            };
            assert!(
                kinds(
                    &UiAccessibilityModel {
                        nodes: vec![make()],
                        ..Default::default()
                    },
                    "c"
                )
                .is_empty()
            );

            let mut n = make();
            n.name = " ".into();
            check(n, IssueKind::MissingName);
            let mut n = make();
            n.role = None;
            check(n, IssueKind::MissingRole);
            let mut n = make();
            n.role = Some(Role::Group);
            check(n, IssueKind::WrongRole);
            let mut n = make();
            n.focus_order = None;
            check(n, IssueKind::MissingFocusOrder);
            if matches!(class, ControlClass::Slider | ControlClass::NumericEntry) {
                let mut n = make();
                n.bounds = None;
                check(n, IssueKind::MissingBounds);
                let mut n = make();
                n.bounds = Some((5.0, 1.0));
                check(n, IssueKind::InvalidBounds);
            }
            if make().value.is_some() {
                let mut n = make();
                n.value = None;
                check(n, IssueKind::MissingValue);
            }
            for key in make().keyboard {
                let mut n = make();
                n.keyboard.retain(|k| *k != key);
                check(n, IssueKind::MissingKeyboard(key));
            }
        }
    }

    #[test]
    fn duplicate_focus_order_disabled_help_and_color_only_state_are_reported() {
        let mut a = AccessNode::new("a", ControlClass::Button, "A", 1);
        let mut b = AccessNode::new("b", ControlClass::Button, "B", 1);
        b.disabled = true;
        a.color_coded = true;
        let model = UiAccessibilityModel {
            nodes: vec![a, b],
            ..Default::default()
        };
        assert!(kinds(&model, "b").contains(&IssueKind::DuplicateFocusOrder));
        assert!(kinds(&model, "b").contains(&IssueKind::DisabledWithoutHelp));
        assert!(kinds(&model, "a").contains(&IssueKind::ColorOnlyState));

        let mut a = AccessNode::new("a", ControlClass::Button, "A", 1);
        a.color_coded = true;
        a.state_text = Some("Compatible (check mark)".into());
        a.disabled = true;
        a.disabled_help = Some("Needs a video source".into());
        let model = UiAccessibilityModel {
            nodes: vec![a],
            ..Default::default()
        };
        assert_eq!(model.validate(), vec![]);
    }

    #[test]
    fn disabled_controls_keep_help_in_the_accessible_tree() {
        let registry = editor_registry().unwrap();
        let effective = resolve_settings(
            &registry,
            &SettingLayers::default(),
            &Constraints::default(),
        )
        .unwrap();
        let controls = build_controls(
            &registry,
            &effective,
            SourceKind::Procedural,
            &BTreeSet::new(),
        )
        .unwrap();
        let model = UiAccessibilityModel::from_controls(&controls, 1);
        let disabled = controls
            .iter()
            .filter(|c| !matches!(c.availability, Availability::Enabled))
            .count();
        assert!(model.nodes.iter().filter(|n| n.disabled).count() >= disabled);
        assert_eq!(model.validate(), vec![]);
    }

    #[test]
    fn paths_and_window_titles_never_reach_accessible_text() {
        let titles = vec!["Quarterly Budget - Excel".to_owned()];
        for leaky in [
            r"C:\Users\ana\Pictures\cat.png",
            "D:/media/a.mp4",
            r"\\server\share\x",
            "~/Pictures/x.png",
            "opened /home/ana/pics/x.png",
            "Quarterly Budget - Excel is open",
        ] {
            assert!(exposes_private_text(leaky, &titles), "{leaky}");
            assert_eq!(safe_announcement(leaky, &titles), None);
        }
        assert!(!exposes_private_text("Cell width: 12 cells", &titles));
        assert!(!exposes_private_text("Import 3 of 5", &titles));

        let mut node = AccessNode::new("i", ControlClass::Button, "Open cat.png", 1);
        node.description = Some(r"C:\Users\ana\cat.png".into());
        let model = UiAccessibilityModel {
            nodes: vec![node],
            private_titles: titles,
            ..Default::default()
        };
        assert!(kinds(&model, "i").contains(&IssueKind::PrivateTextExposed));
    }

    #[test]
    fn announcements_for_missing_file_denied_observer_and_rectangles_are_safe() {
        let name = ascii_ui::locale::validate_name("cat").unwrap();
        let missing = ascii_ui::accessibility::announce_file_not_found(
            ascii_ui::locale::Locale::new("en").unwrap(),
            &name,
        );
        let denied = neutral_denial_message("Window observation");
        let rect = sample_rectangle_description(0);
        for text in [&missing, &denied, &rect] {
            assert!(!exposes_private_text(text, &[]), "{text}");
        }
        assert!(denied.contains("keeps working without it"));
        for pressure in [
            "must",
            "required",
            "grant",
            "allow now",
            "enable to continue",
        ] {
            assert!(!denied.to_lowercase().contains(pressure), "{pressure}");
        }
        assert!(rect.contains("generic"));
    }

    fn modal(id: &str, parent: Option<&str>) -> ModalSpec {
        ModalSpec {
            id: id.into(),
            name: "Dialog".into(),
            escape_dismisses: true,
            cancel_control: Some("cancel".into()),
            restores_focus_to: Some("import".into()),
            parent: parent.map(Into::into),
            members: vec!["cancel".into(), "ok".into()],
        }
    }

    #[test]
    fn modal_declarations_require_dismissal_focus_restore_and_parent() {
        let import = AccessNode::new("import", ControlClass::Button, "Import", 1);
        let mut bad = modal("m", Some("nope"));
        bad.escape_dismisses = false;
        bad.cancel_control = None;
        bad.restores_focus_to = None;
        bad.members.clear();
        let model = UiAccessibilityModel {
            nodes: vec![import.clone()],
            modals: vec![bad],
            ..Default::default()
        };
        let found = kinds(&model, "m");
        for expected in [
            IssueKind::ModalWithoutDismissal,
            IssueKind::ModalWithoutFocusRestore,
            IssueKind::ModalNestedWithoutParent,
            IssueKind::ModalEmpty,
        ] {
            assert!(found.contains(&expected), "{expected:?}");
        }
        let mut gone = modal("m", None);
        gone.restores_focus_to = Some("ghost".into());
        let model = UiAccessibilityModel {
            nodes: vec![import],
            modals: vec![gone],
            ..Default::default()
        };
        assert!(kinds(&model, "m").contains(&IssueKind::ModalFocusTargetMissing));
    }

    #[test]
    fn modal_traps_focus_only_while_open_and_restores_the_invoker() {
        let order: Vec<String> = ["a", "import", "b"].map(String::from).to_vec();
        let mut focus = FocusManager::default();
        focus.set_focus("import");
        assert!(!focus.trap_active());

        focus.open_modal(&modal("m1", None));
        assert!(focus.trap_active());
        assert_eq!(focus.focus(), Some("cancel"));
        for _ in 0..5 {
            focus.tab(&order, true);
            assert!(
                matches!(focus.focus(), Some("cancel" | "ok")),
                "stays trapped"
            );
        }
        focus.tab(&order, false);
        assert!(matches!(focus.focus(), Some("cancel" | "ok")));

        // Nested modal: Escape unwinds one level at a time back to the original invoker.
        focus.open_modal(&modal("m2", Some("m1")));
        assert!(focus.dismiss());
        assert!(focus.trap_active());
        assert!(focus.dismiss());
        assert!(!focus.trap_active());
        assert_eq!(focus.focus(), Some("import"));
        assert!(!focus.dismiss());

        focus.tab(&order, true);
        assert_eq!(focus.focus(), Some("b"));
    }
}

mod h04_gate {
    use std::path::{Path, PathBuf};

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    const SCENARIOS: [&str; 12] = [
        "H04-KEYBOARD-FLOW",
        "H04-CONTROL-SEMANTICS",
        "H04-NUMERIC-ENTRY",
        "H04-LIBRARY-LIST",
        "H04-MODAL-FOCUS",
        "H04-STATUS-ERRORS",
        "H04-REDUCED-MOTION",
        "H04-PAUSE-SAFE-START",
        "H04-HIGH-CONTRAST",
        "H04-SCALING",
        "H04-LOCALE",
        "H04-CHARSET",
    ];

    /// Supporting evidence only: this is not native accessibility certification.
    #[test]
    fn native_claims_require_receipts() {
        let doc =
            std::fs::read_to_string(repo_root().join("tests/platform/accessibility.md")).unwrap();
        for id in SCENARIOS {
            assert!(
                doc.contains(id),
                "scenario {id} missing from the H04 script"
            );
        }
        for combo in ["win-nvda", "mac-voiceover", "linux-orca"] {
            let receipt = repo_root()
                .join("tests/evidence/acc-004")
                .join(combo)
                .join("receipt.json");
            let row = doc
                .lines()
                .find(|l| l.starts_with(&format!("| `{combo}`")))
                .unwrap_or_else(|| panic!("combination {combo} missing"));
            let verified = row.contains("| VERIFIED") || row.contains("| PASS");
            if verified {
                assert!(
                    receipt.exists(),
                    "{combo} claims verification without a receipt"
                );
            } else {
                assert!(row.contains("NOT VERIFIED"), "{combo} must be NOT VERIFIED");
            }
        }
    }
}
