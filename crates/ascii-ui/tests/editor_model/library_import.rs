//! UIX-004 evidence: offline library filters and details, the separately enabled catalog,
//! mixed-batch import receipts with cancel, dedupe and ID/version conflicts, dependency-aware
//! removal, "Delete managed copy" and cache cleanup.
//!
//! Run with `cargo test -p ascii-ui --test editor_model -- --nocapture`.

use ascii_ui::editor::UiCommand;
use ascii_ui::library::{
    ApplyReadiness, CATALOG_CACHE_NOTICE, CATALOG_EXPIRED_NOTICE, CatalogError, CatalogFreshness,
    CatalogListing, CatalogSnapshot, CatalogTrust, CatalogView, Compatibility, CompatibilityClass,
    ConflictChoice, ContentPin, DELETE_MANAGED_COPY_LABEL, DROPPED_LINK, DependencyFact, DropItem,
    ImportBatch, ImportError, InspectionReceipt, InspectionRejection, InstallStatus, Integrity,
    ItemOutcome, ItemState, LibraryBrowser, LibraryCommand, LibraryFilter, LibraryItem,
    LibrarySort, LocalUse, MAX_BATCH_ITEMS, MAX_CONCURRENT_INSPECTIONS, ManagedCopyOutcome,
    MediaImportMode, MediaKind, MotionLevel, OptionalCapability, OriginTrust, Ownership,
    PickedFile, PropertyFact, REMOVE_REFERENCE_LABEL, RejectReason, RemovalChoice, RemovalError,
    RemovalFlow, RemovalReceipt, RemovalStage, RemovalStep, RequiredSupport, SourceMode,
    StorageClass, StoreReceipt, StoredAs, cache_cleanup,
};

const HASH_A: &str = "aaaaaaaaaaaa1111111111111111111111111111111111111111111111111111";
const HASH_B: &str = "bbbbbbbbbbbb2222222222222222222222222222222222222222222222222222";

fn pin(id: &str, version: &str, hash: &str) -> ContentPin {
    ContentPin::new(id, version, hash)
}

fn item(name: &str, id: &str, version: &str) -> LibraryItem {
    LibraryItem {
        pin: pin(id, version, HASH_A),
        name: name.to_owned(),
        authors: vec!["Ada".to_owned()],
        claimed_license: "CC-BY-4.0".to_owned(),
        attribution: Some("Photo by Ada".to_owned()),
        kind: MediaKind::Package,
        source_mode: SourceMode::PortableSource,
        tags: vec!["calm".to_owned()],
        required_features: vec!["text-grid".to_owned()],
        optional_capabilities: vec![OptionalCapability {
            name: "pointer-ripple".to_owned(),
            available: true,
        }],
        size_bytes: 4096,
        motion: MotionLevel::Subtle,
        low_power_suitable: true,
        trust: OriginTrust::Signed {
            signer: "astraive-catalog".to_owned(),
        },
        integrity: Integrity::Verified,
        compatibility: Compatibility::Supported,
        install: InstallStatus::Installed,
        properties: vec![
            PropertyFact {
                key: "palette".to_owned(),
                customizable: true,
            },
            PropertyFact {
                key: "glyph-set".to_owned(),
                customizable: false,
            },
        ],
        local: LocalUse::default(),
    }
}

fn library() -> LibraryBrowser {
    let mut rain = item("Rain", "org.example.rain", "1.0.0");
    rain.local.last_used_day = Some(20_000);
    let mut rain2 = item("Rain", "org.example.rain", "2.0.0");
    rain2.pin.sha256 = HASH_B.to_owned();
    rain2.motion = MotionLevel::Full;
    rain2.low_power_suitable = false;
    rain2.local.last_used_day = Some(20_100);
    let mut photo = item("Beach", "import.beach", "1");
    photo.kind = MediaKind::Image;
    photo.source_mode = SourceMode::Reference;
    photo.claimed_license = "personal".to_owned();
    photo.tags = vec!["holiday".to_owned()];
    photo.motion = MotionLevel::Static;
    photo.trust = OriginTrust::Unverified;
    photo.local.favorite = true;
    let mut blocked = item("Cursor Trail", "org.example.trail", "1.0.0");
    blocked.compatibility = Compatibility::RequiredFeaturesUnavailable {
        missing: vec!["window-observer".to_owned()],
        static_preview: true,
    };
    let (mut browser, commands) = LibraryBrowser::enter();
    assert_eq!(commands, vec![LibraryCommand::LoadLocalIndex]);
    browser.index_loaded(vec![rain, rain2, photo, blocked]);
    browser
}

fn ids(list: &[&LibraryItem]) -> Vec<String> {
    list.iter()
        .map(|item| format!("{}@{}", item.pin.id, item.pin.version))
        .collect()
}

/// Every command a Library flow emits, wrapped as the app sees it. None may activate.
fn assert_no_activation(commands: &[LibraryCommand]) {
    for command in commands {
        let ui: UiCommand = command.clone().into();
        assert!(
            !matches!(
                ui,
                UiCommand::ApplyAssignment(_) | UiCommand::ApplySettings { .. }
            ),
            "library emitted an activation: {ui:?}"
        );
    }
}

#[test]
fn entering_library_is_offline_and_catalog_is_separately_enabled() {
    let (_, commands) = LibraryBrowser::enter();
    assert_eq!(commands, vec![LibraryCommand::LoadLocalIndex]);
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, LibraryCommand::RefreshCatalog { .. }))
    );

    // Disabled catalog: no view and no refresh.
    let mut disabled = CatalogView::new(false, None);
    assert_eq!(disabled.open(100), Err(CatalogError::Disabled));
    assert_eq!(disabled.refresh(), Err(CatalogError::Disabled));

    // Enabled with a cache: opening shows the cache with its trust and age, and emits nothing.
    let snapshot = CatalogSnapshot {
        refreshed_at: 1_000,
        expires_at: 2_000,
        trust: CatalogTrust::Verified {
            key_id: "catalog-2026".to_owned(),
        },
        listings: vec![CatalogListing {
            id: "org.example.snow".to_owned(),
            version: "1.0.0".to_owned(),
            name: "Snow".to_owned(),
            claimed_license: "MIT".to_owned(),
        }],
    };
    let mut catalog = CatalogView::new(true, Some(snapshot.clone()));
    let status = catalog.open(1_500).unwrap();
    assert_eq!(status.last_refresh, Some(1_000));
    assert_eq!(status.expires_at, Some(2_000));
    assert_eq!(status.freshness, CatalogFreshness::Cached);
    assert_eq!(status.notice, CATALOG_CACHE_NOTICE);
    assert!(matches!(status.trust, Some(CatalogTrust::Verified { .. })));
    assert_eq!(catalog.listings().len(), 1);
    let expired = catalog.open(2_000).unwrap();
    assert_eq!(expired.freshness, CatalogFreshness::Expired);
    assert_eq!(expired.notice, CATALOG_EXPIRED_NOTICE);

    // Refresh is explicit, single-flight, and stale completions are ignored.
    let LibraryCommand::RefreshCatalog { ticket } = catalog.refresh().unwrap() else {
        panic!("refresh must emit RefreshCatalog");
    };
    assert_eq!(catalog.refresh(), Err(CatalogError::RefreshInProgress));
    catalog.refreshed(ticket + 7, None);
    assert_eq!(catalog.refresh(), Err(CatalogError::RefreshInProgress));
    let rejected = CatalogSnapshot {
        refreshed_at: 3_000,
        expires_at: 4_000,
        trust: CatalogTrust::Rejected {
            reason: "signature does not verify".to_owned(),
        },
        ..snapshot
    };
    catalog.refreshed(ticket, Some(rejected));
    assert!(
        catalog.listings().is_empty(),
        "rejected catalogs show no listings"
    );
    assert!(matches!(
        catalog.status(3_500).trust,
        Some(CatalogTrust::Rejected { .. })
    ));
    let never = CatalogView::new(true, None).open(0).unwrap();
    assert_eq!(never.freshness, CatalogFreshness::NeverRefreshed);
}

#[test]
fn offline_filters_cover_every_specified_dimension() {
    let browser = library();
    let all = LibraryFilter::default();
    assert_eq!(browser.list(&all, LibrarySort::Name).len(), 4);

    let by = |filter: LibraryFilter| ids(&browser.list(&filter, LibrarySort::Name));
    assert_eq!(
        by(LibraryFilter {
            kind: Some(MediaKind::Image),
            ..LibraryFilter::default()
        }),
        ["import.beach@1"]
    );
    assert_eq!(
        by(LibraryFilter {
            tags: vec!["HOLIDAY".to_owned()],
            ..LibraryFilter::default()
        }),
        ["import.beach@1"]
    );
    assert_eq!(
        by(LibraryFilter {
            license: Some("personal".to_owned()),
            ..LibraryFilter::default()
        }),
        ["import.beach@1"]
    );
    assert_eq!(
        by(LibraryFilter {
            compatibility: Some(CompatibilityClass::Blocked),
            ..LibraryFilter::default()
        }),
        ["org.example.trail@1.0.0"]
    );
    assert_eq!(
        by(LibraryFilter {
            max_motion: Some(MotionLevel::Static),
            ..LibraryFilter::default()
        }),
        ["import.beach@1"]
    );
    assert_eq!(
        by(LibraryFilter {
            low_power_only: true,
            text: Some("rain".to_owned()),
            ..LibraryFilter::default()
        }),
        ["org.example.rain@1.0.0"]
    );
    assert_eq!(
        by(LibraryFilter {
            version: Some("2.0.0".to_owned()),
            ..LibraryFilter::default()
        }),
        ["org.example.rain@2.0.0"]
    );
    assert_eq!(
        by(LibraryFilter {
            favorites_only: true,
            ..LibraryFilter::default()
        }),
        ["import.beach@1"]
    );

    // Recently used uses local metadata only; never-used items sort last.
    let recent = ids(&browser.list(&all, LibrarySort::RecentlyUsed));
    assert_eq!(recent[0], "org.example.rain@2.0.0");
    assert_eq!(recent[1], "org.example.rain@1.0.0");

    // Both immutable versions stay listed.
    assert_eq!(browser.versions("org.example.rain").len(), 2);
}

#[test]
fn favorites_stay_local() {
    let mut browser = library();
    let target = pin("org.example.rain", "1.0.0", HASH_A);
    let command = browser.toggle_favorite(&target).unwrap();
    assert_eq!(
        command,
        LibraryCommand::SetFavorite {
            pin: target.clone(),
            favorite: true
        }
    );
    assert!(browser.get(&target).unwrap().local.favorite);
    assert!(
        browser
            .toggle_favorite(&pin("missing", "0", HASH_A))
            .is_none()
    );
}

#[test]
fn details_expose_all_metadata_and_keep_states_distinct() {
    let browser = library();
    let rain = browser
        .get(&pin("org.example.rain", "1.0.0", HASH_A))
        .unwrap();
    let rows = rain.details();
    let labels: Vec<&str> = rows.iter().map(|row| row.label).collect();
    for label in [
        "Name",
        "Authors",
        "Claimed license",
        "Attribution",
        "ID",
        "Version",
        "Hash",
        "Origin",
        "Integrity",
        "Source mode",
        "Required features",
        "Optional capabilities",
        "Size",
        "Install status",
        "Customizable properties",
        "Baked properties",
    ] {
        assert!(labels.contains(&label), "details lack {label}");
    }
    let value = |label: &str| {
        rows.iter()
            .find(|row| row.label == label)
            .unwrap()
            .value
            .clone()
    };
    assert_eq!(value("Hash"), format!("sha256:{HASH_A}"));
    assert_eq!(value("Customizable properties"), "palette");
    assert_eq!(value("Baked properties"), "glyph-set");
    assert_eq!(value("Origin"), "signed by astraive-catalog");
    assert!(rain.states().is_empty());
    assert_eq!(rain.apply_readiness(), ApplyReadiness::Ready);

    // Unsigned origin and corrupt bytes are different states with different messages.
    let mut unsigned = rain.clone();
    unsigned.trust = OriginTrust::Unverified;
    let mut corrupt = rain.clone();
    corrupt.integrity = Integrity::HashMismatch;
    assert_eq!(unsigned.states(), vec![ItemState::UnverifiedOrigin]);
    assert_eq!(corrupt.states(), vec![ItemState::IntegrityError]);
    assert_ne!(
        ItemState::UnverifiedOrigin.message(),
        ItemState::IntegrityError.message()
    );
    assert_eq!(unsigned.apply_readiness(), ApplyReadiness::Ready);
    assert!(matches!(
        corrupt.apply_readiness(),
        ApplyReadiness::Blocked { .. }
    ));

    // A required-feature block blocks Apply; an unavailable optional effect does not.
    let blocked = browser
        .get(&pin("org.example.trail", "1.0.0", HASH_A))
        .unwrap();
    assert_eq!(
        blocked.states(),
        vec![ItemState::RequiredFeatureBlocked {
            missing: vec!["window-observer".to_owned()]
        }]
    );
    let ApplyReadiness::Blocked { reason } = blocked.apply_readiness() else {
        panic!("required features must block Apply");
    };
    assert!(reason.contains("window-observer"));
    assert!(
        blocked
            .details()
            .iter()
            .any(|row| row.value.contains("static preview available"))
    );
    let mut optional = rain.clone();
    optional.optional_capabilities[0].available = false;
    assert_eq!(
        optional.states(),
        vec![ItemState::OptionalEffectUnavailable {
            effects: vec!["pointer-ripple".to_owned()]
        }]
    );
    assert_eq!(optional.apply_readiness(), ApplyReadiness::Ready);
    let photo = browser.get(&pin("import.beach", "1", HASH_A)).unwrap();
    assert_eq!(photo.ownership(), Ownership::ReferencedOriginal);
}

fn file(token: u64, name: &str) -> DropItem {
    DropItem::File(PickedFile::new(token, name))
}

fn inspect_tickets(commands: &[LibraryCommand]) -> Vec<(u64, u64)> {
    commands
        .iter()
        .filter_map(|command| match command {
            LibraryCommand::InspectFile { ticket, file_token } => Some((*ticket, *file_token)),
            _ => None,
        })
        .collect()
}

fn store_ticket(commands: &[LibraryCommand]) -> u64 {
    commands
        .iter()
        .find_map(|command| match command {
            LibraryCommand::StoreMedia { ticket, .. }
            | LibraryCommand::InstallPackage { ticket, .. }
            | LibraryCommand::CreateLocalVariant { ticket, .. } => Some(*ticket),
            _ => None,
        })
        .expect("a store command")
}

fn package_receipt(id: &str, hash: &str, required: RequiredSupport) -> InspectionReceipt {
    InspectionReceipt::Package {
        pin: pin(id, "1.0.0", hash),
        trust: OriginTrust::Unverified,
        required,
        optional_unavailable: vec!["pointer-ripple".to_owned()],
    }
}

#[test]
fn mixed_batch_produces_separate_truthful_receipts_and_never_activates() {
    let drop = vec![
        file(11, r"C:\Users\alice\Pictures\beach.png"),
        file(12, "clip.mp4"),
        file(13, "rain.asciiwall"),
        file(14, "holiday.png"),
        file(15, "notes.asciiwall"),
        DropItem::ExternalLink,
    ];
    let (mut batch, mut all) = ImportBatch::start(drop, MediaImportMode::Reference).unwrap();
    // Names are basenames only; the link is rejected at once and not retained.
    assert_eq!(batch.items()[0].name(), "beach.png");
    assert_eq!(batch.items()[5].name(), DROPPED_LINK);
    assert_eq!(
        *batch.items()[5].outcome(),
        ItemOutcome::Rejected(RejectReason::ExternalLink)
    );
    // Bounded concurrency: only the first two files are being inspected.
    let first = inspect_tickets(&all);
    assert_eq!(first.len(), MAX_CONCURRENT_INSPECTIONS);
    assert_eq!(first[0].1, 11);

    // Image: inspected by content, then stored as a reference.
    let out = batch.inspected(
        first[0].0,
        InspectionReceipt::Media {
            kind: MediaKind::Image,
        },
    );
    all.extend(out.clone());
    assert!(out.iter().any(|command| matches!(
        command,
        LibraryCommand::StoreMedia {
            file_token: 11,
            kind: MediaKind::Image,
            mode: MediaImportMode::Reference,
            ..
        }
    )));
    let next = inspect_tickets(&out);
    assert_eq!(next.len(), 1, "a freed slot pulls the next queued file");
    let out2 = batch.stored(
        store_ticket(&out),
        StoreReceipt::Stored {
            pin: pin("import.beach", "1", HASH_A),
        },
    );
    all.extend(out2.clone());

    // Video.
    let out = batch.inspected(
        first[1].0,
        InspectionReceipt::Media {
            kind: MediaKind::Video,
        },
    );
    all.extend(out.clone());
    let video_store = store_ticket(&out);
    let mut queue: Vec<(u64, u64)> = next;
    queue.extend(inspect_tickets(&out));
    all.extend(batch.stored(
        video_store,
        StoreReceipt::Stored {
            pin: pin("import.clip", "1", HASH_B),
        },
    ));

    // Archive with unavailable required features the service allows storing.
    let (archive_ticket, archive_token) = queue[0];
    assert_eq!(archive_token, 13);
    let out = batch.inspected(
        archive_ticket,
        package_receipt(
            "org.example.rain",
            HASH_A,
            RequiredSupport::Unavailable {
                missing: vec!["window-observer".to_owned()],
                storage_allowed: true,
                static_preview: true,
            },
        ),
    );
    all.extend(out.clone());
    queue.extend(inspect_tickets(&out));
    all.extend(batch.stored(
        store_ticket(&out),
        StoreReceipt::Stored {
            pin: pin("org.example.rain", "1.0.0", HASH_A),
        },
    ));

    // Executable renamed holiday.png: rejected by inspection, not trusted by extension.
    let (exe_ticket, exe_token) = queue[1];
    assert_eq!(exe_token, 14);
    all.extend(batch.inspected(
        exe_ticket,
        InspectionReceipt::Rejected(InspectionRejection::ExecutableContent),
    ));
    let malformed = inspect_tickets(&all)
        .into_iter()
        .find(|(_, token)| *token == 15)
        .unwrap();
    all.extend(batch.inspected(
        malformed.0,
        InspectionReceipt::Rejected(InspectionRejection::Malformed {
            detail: "manifest.json is not valid JSON".to_owned(),
        }),
    ));

    assert!(batch.is_finished());
    let summary = batch.summary();
    assert_eq!(summary.imported, 3);
    assert_eq!(summary.rejected, 3);
    let outcome = |i: usize| batch.items()[i].outcome().clone();
    let ItemOutcome::Imported(image) = outcome(0) else {
        panic!("image imported")
    };
    assert_eq!(image.stored_as, StoredAs::Reference);
    let ItemOutcome::Imported(archive) = outcome(2) else {
        panic!("archive imported")
    };
    assert_eq!(archive.stored_as, StoredAs::ImmutablePackage);
    assert_eq!(archive.trust, Some(OriginTrust::Unverified));
    assert!(archive.static_preview);
    assert_eq!(archive.optional_unavailable, ["pointer-ripple"]);
    let ApplyReadiness::Blocked { reason } = &archive.readiness else {
        panic!("required features block Apply")
    };
    assert!(reason.contains("window-observer"));
    let message = outcome(2).message();
    assert!(message.contains("unverified origin") && message.contains("static preview"));
    assert_eq!(
        outcome(3),
        ItemOutcome::Rejected(RejectReason::Inspection(
            InspectionRejection::ExecutableContent
        ))
    );
    assert!(outcome(3).message().contains("executable"));
    assert!(matches!(
        outcome(4),
        ItemOutcome::Rejected(RejectReason::Inspection(
            InspectionRejection::Malformed { .. }
        ))
    ));
    // Every message is distinct and none contains the dropped folder.
    let messages: Vec<String> = batch
        .items()
        .iter()
        .map(|item| item.outcome().message())
        .collect();
    for (i, a) in messages.iter().enumerate() {
        assert!(!a.contains("alice"));
        for b in &messages[i + 1..] {
            assert_ne!(a, b);
        }
    }
    println!("UIX-004 batch receipts: {messages:#?}");

    // Opening in the editor is a draft only; nothing activates.
    let open = batch.open_in_editor(2).unwrap();
    assert!(matches!(open, LibraryCommand::OpenInEditor { .. }));
    assert!(batch.open_in_editor(3).is_none());
    all.push(open);
    assert_no_activation(&all);
}

#[test]
fn required_features_refused_by_service_reject_only_that_item() {
    let (mut batch, commands) = ImportBatch::start(
        vec![file(1, "a.asciiwall"), file(2, "b.png")],
        MediaImportMode::LocalCopy,
    )
    .unwrap();
    let tickets = inspect_tickets(&commands);
    batch.inspected(
        tickets[0].0,
        package_receipt(
            "org.example.a",
            HASH_A,
            RequiredSupport::Unavailable {
                missing: vec!["gpu-compute".to_owned()],
                storage_allowed: false,
                static_preview: false,
            },
        ),
    );
    let out = batch.inspected(
        tickets[1].0,
        InspectionReceipt::Media {
            kind: MediaKind::Image,
        },
    );
    assert!(out.iter().any(|command| matches!(
        command,
        LibraryCommand::StoreMedia {
            mode: MediaImportMode::LocalCopy,
            ..
        }
    )));
    batch.stored(
        store_ticket(&out),
        StoreReceipt::Stored {
            pin: pin("import.b", "1", HASH_B),
        },
    );
    assert!(matches!(
        batch.items()[0].outcome(),
        ItemOutcome::Rejected(RejectReason::RequiredFeaturesUnavailable { .. })
    ));
    let ItemOutcome::Imported(copy) = batch.items()[1].outcome() else {
        panic!("one bad item does not hide the other")
    };
    assert_eq!(copy.stored_as, StoredAs::LocalCopy);
}

#[test]
fn cancel_preserves_completed_imports_and_ignores_late_receipts() {
    let drop = (1..=5).map(|i| file(i, &format!("img{i}.png"))).collect();
    let (mut batch, commands) = ImportBatch::start(drop, MediaImportMode::Reference).unwrap();
    let tickets = inspect_tickets(&commands);
    // Item 1 completes; item 2 reaches the store stage; then the user cancels.
    let out = batch.inspected(
        tickets[0].0,
        InspectionReceipt::Media {
            kind: MediaKind::Image,
        },
    );
    batch.stored(
        store_ticket(&out),
        StoreReceipt::Stored {
            pin: pin("import.img1", "1", HASH_A),
        },
    );
    let out = batch.inspected(
        tickets[1].0,
        InspectionReceipt::Media {
            kind: MediaKind::Image,
        },
    );
    let storing = store_ticket(&out);
    let in_flight: Vec<u64> = inspect_tickets(&out)
        .into_iter()
        .map(|(ticket, _)| ticket)
        .collect();
    assert!(!in_flight.is_empty());

    let cancel = batch.cancel();
    assert!(batch.is_cancelled());
    for ticket in &in_flight {
        assert!(cancel.contains(&LibraryCommand::CancelInspection { ticket: *ticket }));
    }
    assert!(matches!(
        batch.items()[0].outcome(),
        ItemOutcome::Imported(_)
    ));
    // The store already sent commits atomically and reports its truthful receipt.
    assert_eq!(
        *batch.items()[1].outcome(),
        ItemOutcome::Storing { ticket: storing }
    );
    let after = batch.stored(
        storing,
        StoreReceipt::Stored {
            pin: pin("import.img2", "1", HASH_B),
        },
    );
    assert!(after.is_empty(), "no new work after cancel");
    // Late inspection receipts for cancelled items are ignored.
    let late = batch.inspected(
        in_flight[0],
        InspectionReceipt::Media {
            kind: MediaKind::Image,
        },
    );
    assert!(late.is_empty());
    let summary = batch.summary();
    assert_eq!(summary.imported, 2);
    assert_eq!(summary.cancelled, 3);
    assert!(batch.is_finished());
    assert_no_activation(&cancel);
}

#[test]
fn batch_bounds_are_enforced() {
    assert_eq!(
        ImportBatch::start(Vec::new(), MediaImportMode::Reference).unwrap_err(),
        ImportError::Empty
    );
    let too_many = (0..=MAX_BATCH_ITEMS as u64)
        .map(|i| file(i, "x.png"))
        .collect();
    assert_eq!(
        ImportBatch::start(too_many, MediaImportMode::Reference).unwrap_err(),
        ImportError::TooManyItems
    );
}

#[test]
fn dedupe_and_identity_conflict_use_service_receipts() {
    let drop = vec![
        file(1, "rain.asciiwall"),
        file(2, "rain-copy.asciiwall"),
        file(3, "rain-other.asciiwall"),
    ];
    let (mut batch, commands) = ImportBatch::start(drop, MediaImportMode::Reference).unwrap();
    let installed = pin("org.example.rain", "1.0.0", HASH_A);
    let incoming = pin("org.example.rain", "1.0.0", HASH_B);

    // Same hash: dedupe receipt, nothing new stored.
    let tickets = inspect_tickets(&commands);
    let out = batch.inspected(
        tickets[0].0,
        package_receipt("org.example.rain", HASH_A, RequiredSupport::Supported),
    );
    let mut third = inspect_tickets(&out);
    batch.stored(
        store_ticket(&out),
        StoreReceipt::Deduplicated {
            existing: installed.clone(),
        },
    );
    assert_eq!(
        *batch.items()[0].outcome(),
        ItemOutcome::AlreadyInLibrary {
            existing: installed.clone()
        }
    );

    // Same ID/version, different bytes: explicit local-variant prompt from the receipt.
    let out = batch.inspected(
        tickets[1].0,
        package_receipt("org.example.rain", HASH_B, RequiredSupport::Supported),
    );
    third.extend(inspect_tickets(&out));
    batch.stored(
        store_ticket(&out),
        StoreReceipt::IdentityConflict {
            existing: installed.clone(),
            incoming: incoming.clone(),
        },
    );
    let ItemOutcome::NeedsVariantDecision(prompt) = batch.items()[1].outcome().clone() else {
        panic!("conflict needs an explicit decision")
    };
    assert_eq!(prompt.existing, installed);
    assert_eq!(prompt.incoming, incoming);
    let text = prompt.message();
    assert!(text.contains("aaaaaaaaaaaa") && text.contains("bbbbbbbbbbbb"));
    assert!(text.contains("never overwritten"));
    assert!(!batch.is_finished());
    assert_eq!(
        batch.resolve_conflict(0, ConflictChoice::KeepAsLocalVariant),
        Err(ImportError::WrongState)
    );
    let variant = batch
        .resolve_conflict(1, ConflictChoice::KeepAsLocalVariant)
        .unwrap();
    assert_eq!(
        variant,
        vec![LibraryCommand::CreateLocalVariant {
            ticket: store_ticket(&variant),
            file_token: 2,
            conflicts_with: installed.clone(),
            incoming: incoming.clone(),
        }]
    );
    batch.stored(
        store_ticket(&variant),
        StoreReceipt::Stored {
            pin: pin("org.example.rain", "1.0.0+local.1", HASH_B),
        },
    );
    let ItemOutcome::Imported(stored) = batch.items()[1].outcome() else {
        panic!("variant stored")
    };
    assert_eq!(stored.stored_as, StoredAs::LocalVariant);

    // Second conflict: keep the installed version; nothing is stored.
    let out = batch.inspected(
        third[0].0,
        package_receipt("org.example.rain", HASH_B, RequiredSupport::Supported),
    );
    batch.stored(
        store_ticket(&out),
        StoreReceipt::IdentityConflict {
            existing: installed.clone(),
            incoming,
        },
    );
    assert_eq!(
        batch
            .resolve_conflict(2, ConflictChoice::KeepInstalled)
            .unwrap(),
        Vec::new()
    );
    assert_eq!(
        *batch.items()[2].outcome(),
        ItemOutcome::KeptInstalled {
            existing: installed
        }
    );
    assert!(batch.is_finished());
    assert_no_activation(&variant);
}

fn managed() -> LibraryItem {
    item("Rain", "org.example.rain", "1.0.0")
}

fn referenced() -> LibraryItem {
    let mut photo = item("Beach", "import.beach", "1");
    photo.kind = MediaKind::Image;
    photo.source_mode = SourceMode::Reference;
    photo
}

#[test]
fn removal_lists_assignments_first_and_cannot_dangle() {
    let deps = vec![
        DependencyFact::Assignment {
            output: "Display 1".to_owned(),
            variant: None,
        },
        DependencyFact::Assignment {
            output: "Display 2".to_owned(),
            variant: Some("rain-dark".to_owned()),
        },
    ];
    let mut flow = RemovalFlow::new(&managed(), deps.clone());
    assert_eq!(flow.blockers(), deps.as_slice());
    assert_eq!(flow.affected_outputs(), ["Display 1", "Display 2"]);
    assert!(flow.blockers()[1].message().contains("rain-dark"));
    for choice in [
        RemovalChoice::RemoveFromLibrary,
        RemovalChoice::DeleteManagedCopy,
    ] {
        assert_eq!(
            flow.request(choice),
            Err(RemovalError::Blocked(deps.clone()))
        );
    }
    assert_eq!(
        flow.stop_assignment("Display 1"),
        Some(LibraryCommand::StopAssignment {
            output: "Display 1".to_owned()
        })
    );
    assert_eq!(
        flow.replace_assignment("Display 2"),
        Some(LibraryCommand::ChooseReplacement {
            output: "Display 2".to_owned()
        })
    );
    assert_eq!(flow.stop_assignment("Display 9"), None);

    // Retain: nothing is emitted and the content stays.
    flow.retain();
    assert_eq!(*flow.stage(), RemovalStage::Retained);

    // After the references clear, removal pins the exact version (other versions stay).
    flow.dependencies_updated(Vec::new());
    let RemovalStep::Commands(commands) = flow.request(RemovalChoice::RemoveFromLibrary).unwrap()
    else {
        panic!("non-destructive removal needs no extra confirmation")
    };
    let LibraryCommand::RemoveEntry {
        ticket,
        pin: removed,
        delete_managed_copy,
    } = commands[0].clone()
    else {
        panic!("RemoveEntry expected")
    };
    assert_eq!(removed, pin("org.example.rain", "1.0.0", HASH_A));
    assert!(!delete_managed_copy);

    // A dependency that appeared meanwhile: the service refuses and the list is shown again.
    let late = vec![DependencyFact::InUse {
        reason: "applying on Display 3".to_owned(),
    }];
    flow.removal_finished(
        ticket,
        RemovalReceipt::Refused {
            dependencies: late.clone(),
        },
    );
    assert_eq!(*flow.stage(), RemovalStage::Reviewing);
    assert_eq!(
        flow.request(RemovalChoice::RemoveFromLibrary),
        Err(RemovalError::Blocked(late))
    );
    assert_no_activation(&commands);
}

#[test]
fn deleting_a_reference_never_deletes_the_original() {
    let mut flow = RemovalFlow::new(&referenced(), Vec::new());
    let options = flow.options();
    assert_eq!(options.len(), 1);
    assert_eq!(options[0].label, REMOVE_REFERENCE_LABEL);
    assert!(!options[0].destructive);
    assert_eq!(
        flow.request(RemovalChoice::DeleteManagedCopy),
        Err(RemovalError::NotManaged)
    );
    let RemovalStep::Commands(commands) = flow.request(RemovalChoice::RemoveFromLibrary).unwrap()
    else {
        panic!("reference removal")
    };
    assert!(matches!(
        commands.as_slice(),
        [LibraryCommand::RemoveEntry {
            delete_managed_copy: false,
            ..
        }]
    ));
    // No command can carry a path to the original: Debug output has only the pin.
    let debug = format!("{commands:?}");
    assert!(!debug.contains('\\') && !debug.contains("Users"));
}

#[test]
fn delete_managed_copy_is_separately_confirmed_and_single_use() {
    let mut flow = RemovalFlow::new(&managed(), Vec::new());
    let options = flow.options();
    let destructive: Vec<_> = options.iter().filter(|option| option.destructive).collect();
    assert_eq!(destructive.len(), 1);
    assert_eq!(destructive[0].label, DELETE_MANAGED_COPY_LABEL);
    assert_eq!(destructive[0].choice, RemovalChoice::DeleteManagedCopy);

    // Decline: nothing is deleted and the prompt cannot be reused.
    let RemovalStep::Confirm(prompt) = flow.request(RemovalChoice::DeleteManagedCopy).unwrap()
    else {
        panic!("managed-copy deletion must be confirmed")
    };
    assert!(prompt.message.contains("Delete the managed copy"));
    flow.decline_delete();
    assert_eq!(
        flow.confirm_delete(prompt.ticket),
        Err(RemovalError::NoPendingConfirmation)
    );

    let RemovalStep::Confirm(prompt) = flow.request(RemovalChoice::DeleteManagedCopy).unwrap()
    else {
        panic!("confirmation again")
    };
    let commands = flow.confirm_delete(prompt.ticket).unwrap();
    let [
        LibraryCommand::RemoveEntry {
            ticket,
            delete_managed_copy: true,
            ..
        },
    ] = commands.as_slice()
    else {
        panic!("confirmed deletion removes the managed copy")
    };
    assert_eq!(
        flow.confirm_delete(prompt.ticket),
        Err(RemovalError::NoPendingConfirmation)
    );
    flow.removal_finished(
        ticket + 100,
        RemovalReceipt::Removed {
            managed_copy: ManagedCopyOutcome::Deleted,
        },
    );
    assert!(matches!(flow.stage(), RemovalStage::Removing { .. }));
    flow.removal_finished(
        *ticket,
        RemovalReceipt::Removed {
            managed_copy: ManagedCopyOutcome::Deleted,
        },
    );
    assert_eq!(
        *flow.stage(),
        RemovalStage::Removed {
            managed_copy: ManagedCopyOutcome::Deleted
        }
    );
    assert_eq!(
        flow.request(RemovalChoice::RemoveFromLibrary),
        Err(RemovalError::WrongState)
    );
}

#[test]
fn cache_cleanup_preserves_sources_exports_and_versions() {
    let LibraryCommand::ClearCache { remove, preserve } = cache_cleanup() else {
        panic!("cache cleanup command")
    };
    assert_eq!(remove, [StorageClass::DerivedCache]);
    for class in [
        StorageClass::UserOriginal,
        StorageClass::ImportedSourceCopy,
        StorageClass::ManagedPackage,
        StorageClass::LocalVariant,
        StorageClass::Export,
    ] {
        assert!(preserve.contains(&class));
        assert!(!class.removed_by_cache_cleanup());
    }
}

/// Structural guard: the UIX-004 models cannot read files, hash, spawn processes or reach the
/// network; types and hashes come only from service receipts.
#[test]
fn library_models_have_no_file_hash_or_network_reach() {
    let root = env!("CARGO_MANIFEST_DIR");
    for module in ["browse", "command", "import", "remove"] {
        let source = std::fs::read_to_string(format!("{root}/src/library/{module}.rs")).unwrap();
        let code: String = source
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for forbidden in [
            "std::fs",
            "read_dir",
            "std::net",
            "std::process",
            "std::env",
            "Path",
            "sha2::",
            "Sha256",
            "Hasher",
            "http",
            "extension",
            "ends_with",
        ] {
            assert!(
                !code.contains(forbidden),
                "library/{module}.rs uses forbidden `{forbidden}`"
            );
        }
    }
}
