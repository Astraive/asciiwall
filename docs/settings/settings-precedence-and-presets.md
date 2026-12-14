# Settings precedence, presets, and customization

## Composition order

Compute requested settings in this order, lowest priority first: engine defaults; package visual suggestions; selected user preset; per-assignment overrides; temporary session edits. Then apply hard safety limits, permission/capability constraints, user accessibility policy, and power/resource policy to derive effective settings.

Safety is not merely another layer that a higher-priority package can overwrite. Permissions are held outside portable visual data. A package requesting pointer repulsion does not enable pointer observation. Machine paths, autostart, remote catalogs, and app rules never come from package suggestions.

## Requested versus effective

Each control can explain its source, requested value, effective value, and overriding rule. Example: requested 60 FPS from a package; effective 10 FPS due to battery profile. The editor must not silently rewrite the package's stored value to 10, because the original request should return when the policy clears.

An unsupported feature should be marked unavailable or preview-only, with the exact missing capability. Do not gray out the entire settings page because one observer is unavailable.

## Preset model

A preset is a named versioned partial set of portable visual controls plus optional local assignment preferences. Separate portable and local sections physically. Package export includes only the portable subset. A preset can inherit from one other local preset, with cycle detection and a bounded depth of four.

Resolve inheritance into a concrete snapshot when exporting. Exporting an identifier that only exists on the author's machine would not be portable. Keep the original package immutable; a user's customization is a separate override document.

## Reset behavior

Reset control removes its override, revealing the next lower layer. Reset section removes overrides for that section. Reset assignment returns to its chosen preset/package. Factory reset clears app configuration after confirmation but does not delete library assets or user files. Cache clear is not any of those operations.

Undo/redo operates on editor drafts with a bounded command history. Apply commits a revision; Cancel discards uncommitted edits. A permission grant, file deletion, library download, or autostart change is a separate action and is not hidden in slider undo history.

## Custom UI parameters

A scene can expose labelled controls mapped to allowlisted built-in parameters. The descriptor names type, bounds, step, default, group, and help text. It cannot create arbitrary native widgets, execute code, or point at application-only settings. The engine validates that the mapping target exists and both bounds intersect safely.

For v1, the scene schema exposes the core visual controls and built-in node parameters only. More expressive node editors are later UI work, not an unrestricted scripting language smuggled through settings.

## Sharing

Save a customized wallpaper as a new local variant. Preserve attribution and base package identity in provenance. A portable export contains resolved visual choices and permitted assets, not diagnostic logs, local path history, machine identifiers, app rules, or permissions.

Status (UIX-007): the export wizard keeps only `Visual` and `Attribution` metadata categories and lists every excluded key before Save. See [export implementation status](../ui/library-and-import-flows.md#implementation-status-uix-007).

## Implementation status (CFG-002)

`ascii_config::resolve_settings` is implemented and exercised by `cargo test -p ascii-config --test settings_resolution` (Windows host run; no other platform run). Verified behavior:

- Package, preset, assignment, application and session layers resolve in ascending priority with per-value source attribution (`ResolvedValue::source`; `None` means the registry default). The package layer may set only P keys; any A/O/S key fails resolution with `UnauthorizedSource` before any value is produced, so nothing is enabled.
- Constraints (`Constraints`) produce effective values without mutating the layers. A 60 FPS request capped to 10 reports requested 60 / effective 10 with its `ConstraintReason`, and returns to 60 when the constraint is removed.
- `Constraints::set_with_rule` attaches a `ConstraintRule` (bounded ASCII rule id and, for capability constraints, the specific missing capability) that `ResolvedValue::constraint_rule` exposes per control. Only the constrained control is affected.

Not yet verified or implemented here: a policy engine that produces the constraints from live battery, accessibility or capability state; that remains draft and belongs to later tickets. The inspector view model that reads these values is described under UIX-006 below; native egui rendering of it is not implemented.

## Implementation status (CFG-003)

`crates/ascii-config/src/preset.rs` implements the preset model as pure in-memory logic; it is exercised by `cargo test -p ascii-config --test presets` (11 tests). Persistence of presets to disk and wiring into `SettingsController` are not implemented and remain draft/not-verified.

- `Preset` is a named, versioned partial set with physically separate portable (scope `P`) and local-assignment (scope `O`) maps and at most one local parent. `PresetLibrary::insert` validates sections (a `P` key in the local map, or any `A`/`S` key, is `WrongSection`), values (via the shared validator), parent existence, cycles and depth before swapping state in, so a rejected insert leaves every existing preset unchanged.
- Depth is counted in presets including the preset itself: a chain of four resolves, a fifth level yields `TooDeep`, and a cycle (including self-parent) yields `Cycle`. Replacing an ancestor re-validates every descendant.
- `export_portable` resolves inheritance into a `PortableSnapshot` containing only the merged `P` values (validated through `resolve_settings`), name, version and provenance. The local section, preset ids, parent link and all `A`/`O`/`S` keys are absent. Provenance (base id and attribution, bounded single-line text that is not a path) comes from the nearest ancestor recording it.
- `reset_control`, `reset_section` and `reset_assignment` only delete override entries from `SettingLayers`; the next resolve reveals the lower layer (session, assignment, preset, package, then the registry default). `factory_reset` requires a `Confirmation` and clears the application, assignment and session layers only; presets, packages, library, assets and user files are untouched. `cache_clear_areas()` is a separate operation that names only the cache. The functions operate on settings layers; deleting files is the storage owner's job and this crate never touches them.
- `EditorDraft` holds a bounded (64) undo/redo history of `Set`/`Reset` value commands over one non-application layer. Apply commits a revision and clears history; Cancel restores the committed layers. Application-scope keys (permissions, autostart, download and other policy) are rejected with `ApplicationScope`, and the command type has no variant for grants, deletion, downloads or autostart, so they cannot enter or be undone through slider history.

## Implementation status (UIX-006)

`ascii_ui::settings::Inspector` builds one control per registry descriptor from a validated `EffectiveSettings`, carrying source, requested value, effective value and the overriding `ConstraintRule` and missing capability. It only reads the snapshot, so a request capped by policy (30 FPS requested, 10 effective under rule `pwr-001.low-battery` in the test) returns unchanged when the constraint clears. `ascii_ui::editor::SettingsEditor` stages edits at the layer the descriptor scope allows, keeps a bounded undo history (64 snapshots), and `Apply` emits only `UiCommand::ApplySettings`. Reset control/section removes overrides for editable controls only; observation switches, autostart and network are excluded and go through their own confirmed `SideEffect`. Evidence: `cargo test -p ascii-ui --test editor_model` (Windows host run). Preset inheritance, factory reset and cache-clear areas are owned by `ascii-config` (CFG-003 above); the UI only emits the separately confirmed commands and does not yet call them.

## Implementation status (UIX-008)

Custom UI parameters, local variants and variant export are implemented as portable models in `crates/ascii-ui` (`custom_controls.rs`, `variant.rs`). Evidence: `cargo test -p ascii-ui --test editor_model custom_params -- --nocapture` (9 tests, Windows host run; the output prints each rejection message, the draft/preview trace and the export manifest). No native egui panel hosts these models yet.

- **Descriptors.** `SceneControlDescriptor::from_fields` reads untrusted scene metadata with the fields `label`, `target`, `kind`, `min`, `max`, `step`, `default`, `group` and `help` only. Any other field is rejected. Fields that describe widgets, scripts, commands, handlers, links, plugins, paths or permissions (`widget`, `script`, `on-change`, `url`, `permission` and similar) and widget-like kinds (`webview`, `button`, `html` and similar) are rejected as `ExecutableDefinition`. Validation only parses and compares; nothing is executed, loaded or prompted.
- **Allowlist.** `target` is `setting:<key>` for a core visual control from `CONTROL_SPECS`, or `node:<parameter>` for a built-in scene node parameter of `ascii_scene::GENERATOR_DESCRIPTOR`. Node parameters are edited through their `scene.*` key (`seed`, `time_scale`, `max_particles`, `simulation_hz`, `background_motion`). A/O/S keys are refused as `PolicyTarget`, unknown keys and parameters as `UnknownTarget`, and portable keys outside the core visual set, or ones that are planning-only, enforced or a separate action, as `NotAllowlisted`.
- **Types and bounds.** `kind` must match the registry type and node kind (`integer`, `number`, `toggle`/`boolean`, `choice`). `text` and colors are not supported in v1. Descriptor bounds are intersected with the registry range and the node range. Inverted bounds, empty intersections, a zero, negative or fractional-integer step, or a step wider than the range are refused. So is a default outside the intersected range, and bounds on toggles or choices. Label, group and help are bounded plain text. Control characters and bidirectional or zero-width format characters are refused, and the text is never treated as markup or links. A scene may declare at most 32 controls, and two controls may not target the same key.
- **Same semantics as ordinary controls.** `CustomControl` reuses the ordinary catalog's typed numeric entry, availability and effective-value explanation (`controls.rs`). `SliderKey` gives both kinds of slider the same keyboard semantics: arrows move one step, Page Up/Down move ten steps, Home/End jump to the bounds. The default marker and reset value are the descriptor default. A requested value from a lower layer that lies outside the scene range is shown and explained, never rewritten. Edits leave the control only as an ordinary `EditorAction::Edit` of the mapped key, so they use the existing draft, bounded undo, generation-aware preview and Apply pipeline. The test checks that a newer preview retires the older ticket.
- **Local variants.** `LocalVariant::save` takes the `UiCommand::SaveVariant` values and a `BaseIdentity` (package id, exact version, the SHA-256 the library recorded for the installed archive, attribution). It stores the overrides in a separate `OverrideDocument` that accepts registered `P` keys only. `overlay()` maps the overrides to the string overlay of `ascii_library::Variant`. `ascii-ui` never reads, hashes or writes package bytes (the UIX-005 contract still forbids `sha2` as a normal dependency). The test hashes an inert fixture before and after saving and finds the bytes and recorded hash unchanged.
- **Preset UI.** `preset_sections` returns the resolved portable section ("Portable visual settings (included when you export)") and the local section ("This computer only (never exported)") separately, plus the inheritance chain. `save_preset` maps CFG-003 errors to an `InheritanceIssue` with an action to take. Cycles, a fifth level and missing parents are covered, and on failure the library is unchanged.
- **Export.** `export_variant` resolves the preset chain through `PresetLibrary::export_portable`, layers the variant overrides on top, re-validates, and keeps base identity, hash and attribution. Assets are reviewed: absolute, drive, parent-relative and backslash paths, local-only files and non-redistributable assets are left out and listed for the user. `VariantExport` has no field for variant or preset ids, parent links, assignment values, permissions, logs, machine details or app rules. A variant whose preset is gone fails with an actionable `MissingParent` issue instead of exporting a dangling reference.

Not implemented or not verified: native rendering, focus order and screen-reader output for custom controls; the manual procedure below; persisting variants through `ascii-library` and writing an export archive (the models produce the overlay and manifest those owners consume); text and color custom controls; expressive node/graph editors (later UI work, not a scripting language).

### Manual procedure (UIX-008, not yet executed)

Run once a native editor hosts these models, and record the date, build revision and results here. No result has been recorded.

1. Open a scene with a valid descriptor. Edit and reset the control with the keyboard only (arrows, Page Up/Down, Home/End, typed entry). Confirm the bounds, help and explanation match the registry.
2. Save a named local variant. Inspect its provenance and confirm the base package hash is unchanged on disk.
3. Repeat with a descriptor that targets an A setting and with inverted bounds. Confirm each is refused with its explanation and no control appears.
4. Export a variant built on an inherited preset. Confirm the export holds resolved values and no local preset or variant ids.
