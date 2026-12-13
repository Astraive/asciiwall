use ascii_config::{
    Confirmation, ConfirmationRequired, Constraints, DraftError, EditCommand, EditorDraft,
    InvalidationClass, MAX_EDIT_HISTORY, Preset, PresetError, PresetLibrary, Provenance, Registry,
    SemanticValidator, SettingDescriptor, SettingKey, SettingLayers, SettingPhase, SettingScope,
    SettingSource, SettingType, SettingValue, StorageArea, cache_clear_areas, factory_reset,
    reset_assignment, reset_control, reset_section, resolve_settings,
};

fn key(name: &str) -> SettingKey {
    SettingKey::new(name).unwrap()
}

fn int(value: i64) -> SettingValue {
    SettingValue::Integer(value)
}

fn desc(name: &str, default: i64, scope: SettingScope) -> SettingDescriptor {
    SettingDescriptor::new(
        key(name),
        int(default),
        SettingType::Integer { min: 0, max: 100 },
        scope,
        SettingPhase::V1,
        None,
        InvalidationClass::Controller,
        SemanticValidator::None,
    )
    .unwrap()
}

fn registry() -> Registry {
    Registry::new([
        desc("grid.columns", 10, SettingScope::P),
        desc("grid.rows", 20, SettingScope::P),
        desc("effects.glow", 5, SettingScope::P),
        desc("output.preference", 1, SettingScope::O),
        desc("privacy.pointer", 0, SettingScope::A),
        desc("startup.autostart", 0, SettingScope::A),
        desc("session.scratch", 0, SettingScope::S),
    ])
    .unwrap()
}

fn preset(id: &str, parent: Option<&str>, columns: Option<i64>) -> Preset {
    let mut p = Preset::new(id, "Sunset", 1).unwrap();
    if let Some(parent) = parent {
        p = p.with_parent(parent);
    }
    if let Some(columns) = columns {
        p.set_portable(key("grid.columns"), int(columns));
    }
    p
}

fn chain_library(registry: &Registry, depth: usize) -> PresetLibrary {
    let mut library = PresetLibrary::default();
    for level in 0..depth {
        let id = format!("p{level}");
        let parent = (level > 0).then(|| format!("p{}", level - 1));
        library
            .insert(registry, preset(&id, parent.as_deref(), Some(level as i64)))
            .unwrap();
    }
    library
}

#[test]
fn depth_four_resolves_and_fifth_level_is_rejected_without_damage() {
    let registry = registry();
    let mut library = chain_library(&registry, 4);
    let flat = library.flatten("p3").unwrap();
    assert_eq!(flat.portable[&key("grid.columns")], int(3));
    assert_eq!(library.chain("p3").unwrap(), ["p0", "p1", "p2", "p3"]);

    let err = library
        .insert(&registry, preset("p4", Some("p3"), Some(9)))
        .unwrap_err();
    assert!(matches!(err, PresetError::TooDeep(_)));
    assert!(library.get("p4").is_none());
    assert_eq!(library.len(), 4);
    assert_eq!(library.flatten("p3").unwrap(), flat);
}

#[test]
fn cycles_are_rejected_and_existing_preset_is_preserved() {
    let registry = registry();
    let mut library = chain_library(&registry, 3);
    let before = library.get("p0").unwrap().clone();
    let err = library
        .insert(&registry, preset("p0", Some("p2"), Some(99)))
        .unwrap_err();
    assert!(matches!(err, PresetError::Cycle(_)));
    assert_eq!(library.get("p0").unwrap(), &before);

    let err = library
        .insert(&registry, preset("self", Some("self"), None))
        .unwrap_err();
    assert!(matches!(err, PresetError::Cycle(_)));
    assert!(library.get("self").is_none());

    let err = library
        .insert(&registry, preset("orphan", Some("missing"), None))
        .unwrap_err();
    assert!(matches!(err, PresetError::UnknownPreset(_)));
}

#[test]
fn replacing_a_root_cannot_push_descendants_past_the_bound() {
    let registry = registry();
    let mut library = chain_library(&registry, 4);
    library
        .insert(&registry, preset("extra", None, None))
        .unwrap();
    let err = library
        .insert(&registry, preset("p0", Some("extra"), None))
        .unwrap_err();
    assert!(matches!(err, PresetError::TooDeep(_)));
    assert_eq!(library.get("p0").unwrap().parent(), None);
}

#[test]
fn sections_are_physically_separate_and_validated() {
    let registry = registry();
    let mut library = PresetLibrary::default();
    let mut wrong = Preset::new("a", "A", 1).unwrap();
    wrong.set_portable(key("output.preference"), int(2));
    assert!(matches!(
        library.insert(&registry, wrong).unwrap_err(),
        PresetError::WrongSection(_)
    ));
    let mut policy = Preset::new("b", "B", 1).unwrap();
    policy.set_portable(key("privacy.pointer"), int(1));
    assert!(matches!(
        library.insert(&registry, policy).unwrap_err(),
        PresetError::WrongSection(_)
    ));
    let mut bad = Preset::new("c", "C", 1).unwrap();
    bad.set_portable(key("grid.columns"), int(1000));
    assert!(matches!(
        library.insert(&registry, bad).unwrap_err(),
        PresetError::Invalid(_)
    ));
    assert!(library.is_empty());
}

#[test]
fn portable_export_is_self_contained_and_private_free() {
    let registry = registry();
    let mut library = PresetLibrary::default();
    let mut root = preset("local-root-id", None, Some(30));
    root.set_portable(key("grid.rows"), int(40));
    root.set_local(key("output.preference"), int(7));
    let root = root.with_provenance(Provenance::new("pkg.base", "Alice, CC-BY").unwrap());
    library.insert(&registry, root).unwrap();
    let mut child = preset("child-id", Some("local-root-id"), Some(31));
    child.set_local(key("output.preference"), int(8));
    library.insert(&registry, child).unwrap();

    let snapshot = library.export_portable(&registry, "child-id").unwrap();
    assert_eq!(snapshot.values().len(), 2);
    assert_eq!(snapshot.values()[&key("grid.columns")], int(31));
    assert_eq!(snapshot.values()[&key("grid.rows")], int(40));
    for k in snapshot.values().keys() {
        assert_eq!(registry.get(k).unwrap().scope(), SettingScope::P);
    }
    let rendered = format!("{snapshot:?}");
    assert!(!rendered.contains("local-root-id"));
    assert!(!rendered.contains("child-id"));
    assert!(!rendered.contains("output.preference"));
    let provenance = snapshot.provenance().unwrap();
    assert_eq!(provenance.base_id(), "pkg.base");
    assert_eq!(provenance.attribution(), "Alice, CC-BY");
}

#[test]
fn provenance_rejects_local_paths_and_control_text() {
    for bad in [
        "C:\\Users\\me\\wall",
        "D:/x",
        "/home/me",
        "a\nb",
        "",
        "x\\y",
    ] {
        assert!(Provenance::new(bad, "ok").is_err(), "{bad:?}");
        assert!(Provenance::new("ok", bad).is_err(), "{bad:?}");
    }
}

#[test]
fn reset_reveals_the_next_lower_layer_never_a_hardcoded_default() {
    let registry = registry();
    let mut library = PresetLibrary::default();
    library
        .insert(&registry, preset("base", None, Some(33)))
        .unwrap();
    let mut layers = SettingLayers::default();
    library.apply_to_layers("base", &mut layers).unwrap();
    let columns = key("grid.columns");
    layers.set(SettingSource::Package, columns.clone(), int(11));
    layers.set(SettingSource::Assignment, columns.clone(), int(44));
    layers.set(SettingSource::Session, columns.clone(), int(55));

    let value = |layers: &SettingLayers| {
        let effective = resolve_settings(&registry, layers, &Constraints::default()).unwrap();
        let resolved = effective.get(&columns).unwrap();
        (resolved.requested().clone(), resolved.source())
    };
    assert_eq!(value(&layers), (int(55), Some(SettingSource::Session)));
    assert!(reset_control(&mut layers, SettingSource::Session, &columns));
    assert_eq!(value(&layers), (int(44), Some(SettingSource::Assignment)));
    assert!(reset_control(
        &mut layers,
        SettingSource::Assignment,
        &columns
    ));
    assert_eq!(value(&layers), (int(33), Some(SettingSource::Preset)));
    // Resetting a control without an override changes nothing.
    assert!(!reset_control(
        &mut layers,
        SettingSource::Assignment,
        &columns
    ));
    layers.remove(SettingSource::Preset, &columns);
    assert_eq!(value(&layers), (int(11), Some(SettingSource::Package)));
    layers.remove(SettingSource::Package, &columns);
    assert_eq!(value(&layers), (int(10), None));
}

#[test]
fn reset_section_and_assignment_remove_only_their_overrides() {
    let registry = registry();
    let mut library = PresetLibrary::default();
    let mut base = preset("base", None, Some(33));
    base.set_portable(key("grid.rows"), int(22));
    library.insert(&registry, base).unwrap();
    let mut layers = SettingLayers::default();
    library.apply_to_layers("base", &mut layers).unwrap();
    layers.set(SettingSource::Assignment, key("grid.columns"), int(1));
    layers.set(SettingSource::Assignment, key("grid.rows"), int(2));
    layers.set(SettingSource::Assignment, key("effects.glow"), int(3));
    layers.set(SettingSource::Session, key("effects.glow"), int(4));

    assert_eq!(
        reset_section(&mut layers, SettingSource::Assignment, "grid"),
        2
    );
    assert!(
        layers
            .values(SettingSource::Assignment)
            .contains_key(&key("effects.glow"))
    );
    let effective = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    assert_eq!(
        effective.get(&key("grid.columns")).unwrap().requested(),
        &int(33)
    );
    assert_eq!(
        effective.get(&key("grid.rows")).unwrap().requested(),
        &int(22)
    );

    assert_eq!(reset_assignment(&mut layers), 2);
    let effective = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    assert_eq!(
        effective.get(&key("effects.glow")).unwrap().requested(),
        &int(5)
    );
    assert_eq!(
        effective.get(&key("grid.columns")).unwrap().source(),
        Some(SettingSource::Preset)
    );
}

#[test]
fn factory_reset_needs_confirmation_and_keeps_presets_and_package() {
    let registry = registry();
    let mut library = PresetLibrary::default();
    library
        .insert(&registry, preset("keep", None, Some(33)))
        .unwrap();
    let mut layers = SettingLayers::default();
    library.apply_to_layers("keep", &mut layers).unwrap();
    layers.set(SettingSource::Package, key("grid.rows"), int(12));
    layers.set(SettingSource::Application, key("startup.autostart"), int(1));
    layers.set(SettingSource::Assignment, key("grid.columns"), int(9));

    assert_eq!(factory_reset(&mut layers, None), Err(ConfirmationRequired));
    assert!(
        layers
            .values(SettingSource::Application)
            .contains_key(&key("startup.autostart"))
    );

    let areas = factory_reset(&mut layers, Some(Confirmation::user_confirmed())).unwrap();
    assert_eq!(
        areas.into_iter().collect::<Vec<_>>(),
        [StorageArea::AppConfig]
    );
    assert!(layers.values(SettingSource::Application).is_empty());
    assert!(layers.values(SettingSource::Assignment).is_empty());
    assert_eq!(layers.values(SettingSource::Package).len(), 1);
    assert_eq!(layers.values(SettingSource::Preset).len(), 1);
    assert!(library.get("keep").is_some());
    for area in [
        StorageArea::Library,
        StorageArea::Assets,
        StorageArea::UserFiles,
        StorageArea::Cache,
    ] {
        assert!(!areas_touched_by_factory(&mut layers).contains(&area));
    }
    assert_eq!(
        cache_clear_areas().into_iter().collect::<Vec<_>>(),
        [StorageArea::Cache]
    );
}

fn areas_touched_by_factory(layers: &mut SettingLayers) -> Vec<StorageArea> {
    factory_reset(layers, Some(Confirmation::user_confirmed()))
        .unwrap()
        .into_iter()
        .collect()
}

#[test]
fn draft_apply_cancel_undo_redo_and_bounds() {
    let registry = registry();
    let columns = key("grid.columns");
    let mut draft = EditorDraft::new(SettingSource::Assignment, SettingLayers::default());
    let set = |v| EditCommand::Set {
        key: key("grid.columns"),
        value: int(v),
    };
    draft.execute(&registry, set(1)).unwrap();
    draft.execute(&registry, set(2)).unwrap();
    draft.undo().unwrap();
    assert_eq!(
        draft.draft().values(SettingSource::Assignment)[&columns],
        int(1)
    );
    draft.redo().unwrap();
    assert_eq!(
        draft.draft().values(SettingSource::Assignment)[&columns],
        int(2)
    );
    assert!(
        draft
            .committed()
            .values(SettingSource::Assignment)
            .is_empty()
    );
    draft.cancel();
    assert!(draft.draft().values(SettingSource::Assignment).is_empty());
    assert_eq!(draft.undo(), Err(DraftError::NothingToUndo));

    draft.execute(&registry, set(3)).unwrap();
    assert_eq!(draft.apply(), 1);
    assert_eq!(
        draft.committed().values(SettingSource::Assignment)[&columns],
        int(3)
    );
    draft
        .execute(
            &registry,
            EditCommand::Reset {
                key: columns.clone(),
            },
        )
        .unwrap();
    draft.undo().unwrap();
    assert_eq!(
        draft.draft().values(SettingSource::Assignment)[&columns],
        int(3)
    );

    for v in 0..(MAX_EDIT_HISTORY as i64 + 10) {
        draft.execute(&registry, set(v % 100)).unwrap();
    }
    assert_eq!(draft.undo_len(), MAX_EDIT_HISTORY);
    assert!(matches!(
        draft.execute(&registry, set(101)),
        Err(DraftError::Invalid(_))
    ));
}

#[test]
fn draft_cannot_carry_permission_autostart_or_policy_changes() {
    let registry = registry();
    let mut draft = EditorDraft::new(SettingSource::Session, SettingLayers::default());
    for name in ["privacy.pointer", "startup.autostart"] {
        let err = draft
            .execute(
                &registry,
                EditCommand::Set {
                    key: key(name),
                    value: int(1),
                },
            )
            .unwrap_err();
        assert!(matches!(err, DraftError::ApplicationScope(_)));
    }
    assert_eq!(draft.undo_len(), 0);
    assert!(draft.draft().values(SettingSource::Session).is_empty());
    let mut app = EditorDraft::new(SettingSource::Application, SettingLayers::default());
    assert!(matches!(
        app.execute(
            &registry,
            EditCommand::Set {
                key: key("grid.columns"),
                value: int(1)
            }
        ),
        Err(DraftError::ApplicationScope(_))
    ));
    draft
        .execute(
            &registry,
            EditCommand::Set {
                key: key("session.scratch"),
                value: int(1),
            },
        )
        .unwrap();
}
