#[cfg(windows)]
#[path = "../font_geometry.rs"]
mod font_geometry;

#[cfg(windows)]
fn main() {
    if let Err(error) = run() {
        eprintln!("asciiwall: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("asciiwall is a Windows-only host application");
    std::process::exit(1);
}

#[cfg(windows)]
fn run() -> Result<(), Box<dyn std::error::Error>> {
    use std::io;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use ascii_convert::{
        GlyphConfig, GlyphRecord, GlyphRepertoire, GlyphTable, GridSizing, LinearRgb,
        NormalizedRasterResources, build_glyph_table,
    };
    use ascii_core::{AsciiFrame, Budget, CancellationToken, RasterOrientation};
    use ascii_media::{DecodeLimits, DecodeResources, DecodedFrame, decode_image};
    use ascii_platform::{HostAdapter, WindowsHost, WindowsHostConfig};
    use ascii_runtime::{
        BoundedHandoff, MemoryPermit, MemoryUsage, RasterDescriptorMetadata, RasterToAsciiConsumer,
        ResourceBudget, ResourceLimits, RuntimeError,
    };
    const MAX_FONT_BYTES: usize = 16 * 1024 * 1024;
    const MAX_ENCODED_BYTES: u64 = 64 * 1024 * 1024;
    const MAX_RASTER_BYTES: u64 = 128 * 1024 * 1024;
    const MAX_FRAME_BYTES: u64 = 64 * 1024 * 1024;
    // One slot, one descriptor/control entry, and small config metadata; payloads are charged
    // separately, as is the retained glyph table.
    const MAX_RUNTIME_METADATA_BYTES: u64 = 4 * 1024;
    const MAX_WORK_UNITS: u64 = 1_000_000_000;
    const MAX_IMAGE_DIMENSION: u32 = 4096;
    const DEFAULT_COLUMNS: u32 = 120;

    let mut args = std::env::args_os().skip(1);
    let Some(image_path) = args.next().map(PathBuf::from) else {
        return Err(usage_error().into());
    };
    let Some(font_path) = args.next().map(PathBuf::from) else {
        return Err(usage_error().into());
    };
    let columns = match args.next() {
        Some(value) => value
            .to_str()
            .and_then(|text| text.parse::<u32>().ok())
            .filter(|value| (1..=2048).contains(value))
            .ok_or_else(usage_error)?,
        None => DEFAULT_COLUMNS,
    };
    if args.next().is_some() {
        return Err(usage_error().into());
    }

    let budget = Budget::new(MAX_FRAME_BYTES, MAX_RASTER_BYTES, MAX_WORK_UNITS);
    let cancellation = CancellationToken::new();
    let repertoire = GlyphRepertoire::new(" .:-=+*#%@")?;
    // The cell width is measured from the font after it is read; charge the retained table for
    // the widest accepted cell so the ledger stays an upper bound.
    let reserved_glyph_config = GlyphConfig::new(
        font_geometry::DEFAULT_RASTER_SIZE,
        font_geometry::MAX_DERIVED_CELL_WIDTH,
        font_geometry::DEFAULT_CELL_HEIGHT,
        font_geometry::DEFAULT_BASELINE,
    )?;
    let (glyph_table_bytes, glyph_table_payload_bytes) =
        glyph_table_memory_bytes(&repertoire, &reserved_glyph_config)?;
    let glyph_table_overhead_bytes = glyph_table_bytes
        .checked_sub(glyph_table_payload_bytes)
        .ok_or(RuntimeError::SizeOverflow)?;
    let font_buffer_bytes = u64::try_from(
        MAX_FONT_BYTES
            .checked_add(1)
            .ok_or(RuntimeError::SizeOverflow)?,
    )
    .map_err(|_| RuntimeError::SizeOverflow)?;
    let glyph_build_memory_limit = budget
        .max_raster_bytes()
        .checked_add(glyph_table_overhead_bytes)
        .and_then(|bytes| bytes.checked_add(font_buffer_bytes))
        .and_then(|bytes| bytes.checked_add(MAX_RUNTIME_METADATA_BYTES))
        .ok_or(RuntimeError::SizeOverflow)?;
    let raster_pipeline_memory_limit = MAX_RASTER_BYTES
        .checked_mul(4)
        .and_then(|raster_bytes| {
            MAX_FRAME_BYTES
                .checked_mul(2)
                .and_then(|frame_bytes| raster_bytes.checked_add(frame_bytes))
        })
        .and_then(|bytes| bytes.checked_add(glyph_table_bytes))
        .and_then(|bytes| bytes.checked_add(MAX_RUNTIME_METADATA_BYTES))
        .ok_or(RuntimeError::SizeOverflow)?;
    let runtime_memory_limit = raster_pipeline_memory_limit.max(glyph_build_memory_limit);
    let runtime_resources =
        ResourceBudget::new(ResourceLimits::new(1, 1, 1, runtime_memory_limit, 0));
    // Charge both the retained table and read_bounded's full reserved font-buffer capacity before
    // allocation. The builder's core budget includes font length but not Vec capacity.
    let _glyph_table_memory =
        runtime_resources.try_reserve_memory(MemoryUsage::new(glyph_table_bytes, 0))?;
    let _font_buffer_memory =
        runtime_resources.try_reserve_memory(MemoryUsage::new(font_buffer_bytes, 0))?;
    let font_bytes = read_bounded(&font_path, MAX_FONT_BYTES)?;
    let font_input_bytes =
        u64::try_from(font_bytes.len()).map_err(|_| RuntimeError::SizeOverflow)?;
    let glyph_build_memory_bytes = budget
        .max_raster_bytes()
        .checked_sub(glyph_table_payload_bytes)
        .and_then(|bytes| bytes.checked_sub(font_input_bytes))
        .ok_or(RuntimeError::MemoryBudgetExceeded)?;
    let _glyph_build_memory =
        runtime_resources.try_reserve_memory(MemoryUsage::new(glyph_build_memory_bytes, 0))?;
    let glyph_config =
        font_geometry::default_glyph_config(&font_bytes, &repertoire, &budget, &cancellation)?;
    if glyph_config.cell_width() > reserved_glyph_config.cell_width() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "font advance is wider than the supported cell width",
        )
        .into());
    }
    let glyph_table = Arc::new(build_glyph_table(
        &font_bytes,
        &repertoire,
        &glyph_config,
        &budget,
        &cancellation,
    )?);
    drop(font_bytes);
    drop(repertoire);
    drop(_glyph_build_memory);
    drop(_font_buffer_memory);

    let decode_resources = DecodeResources::new(1, MAX_RASTER_BYTES);
    let decode_limits = DecodeLimits::new(
        budget,
        decode_resources.clone(),
        MAX_IMAGE_DIMENSION,
        MAX_IMAGE_DIMENSION,
        MAX_ENCODED_BYTES,
        MAX_RASTER_BYTES,
    );

    let mut image_file = std::fs::File::open(&image_path)?;
    // DecodeResources bounds the compressed snapshot, codec scratch/temporary source, and output
    // together. Mirror that full one-shot ceiling in the process-wide ledger while decoding.
    let _decoder_memory_ceiling =
        runtime_resources.try_reserve_memory(MemoryUsage::new(MAX_RASTER_BYTES, 0))?;
    let decode_permit = runtime_resources.try_acquire_decode()?;
    let decoded = decode_image(&mut image_file, &decode_limits, &cancellation)?;
    drop(decode_permit);
    let decoded_memory = runtime_resources
        .try_reserve_memory(MemoryUsage::new(decode_resources.cpu_bytes_in_use(), 0))?;
    drop(_decoder_memory_ceiling);
    let decoded = ChargedDecodedFrame {
        frame: decoded,
        _memory_permit: decoded_memory,
    };
    let input_bytes = decoded.frame.pixels().len();
    let handoff = BoundedHandoff::new(&runtime_resources, 1, 1, input_bytes, 1, 1)?;
    handoff.submit_frame(
        RasterDescriptorMetadata {
            width: decoded.frame.width(),
            height: decoded.frame.height(),
            row_stride: decoded.frame.row_stride(),
            format: decoded.frame.format(),
            color: decoded.frame.color(),
            orientation: RasterOrientation::TopDown,
            media_timestamp_ns: 0,
        },
        decoded.frame.pixels(),
        &budget,
        &cancellation,
    )?;
    // Submission copied source bytes into the bounded pool; release the decoded raster before
    // allocating consumer scratch or converting.
    drop(decoded);
    let mut consumer = RasterToAsciiConsumer::new(
        &runtime_resources,
        input_bytes,
        GridSizing::columns(columns),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
        NormalizedRasterResources::new(MAX_RASTER_BYTES),
    )?;
    // Conversion normalizes at most one raster; reserve that independent resource ceiling in the
    // same ledger while the single consumer runs.
    let _normalized_memory =
        runtime_resources.try_reserve_memory(MemoryUsage::new(MAX_RASTER_BYTES, 0))?;

    // The consumer holds an output-count permit, but its ASCII cell allocation is only bounded by
    // the per-frame core budget. Reserve that maximum before conversion so the original output and
    // host-owned copy both stay covered by the shared CPU-memory ledger.
    let _converted_frame_memory = reserve_frame_memory(&budget, &runtime_resources, false)?;
    let converted = consumer
        .convert_next(&handoff, &glyph_table, &budget, &cancellation)?
        .ok_or_else(|| io::Error::other("bounded handoff produced no converted frame"))?;
    drop(_normalized_memory);
    drop(consumer);
    drop(handoff);

    // WindowsHost requires Arc ownership, so copy only while retaining `converted` (and its
    // acknowledged source lease/output permit) for the full host lifetime.
    let _host_frame_memory = reserve_frame_memory(&budget, &runtime_resources, true)?;
    let glyph_count = u32::try_from(glyph_table.glyphs().len())?;
    let frame = Arc::new(copy_frame_for_host(
        converted.frame(),
        glyph_count,
        &budget,
        &cancellation,
    )?);
    // The caller supplies its own licensed font file; no font asset is bundled or redistributed.
    let mut host = pollster::block_on(WindowsHost::new(WindowsHostConfig::new(
        Arc::clone(&glyph_table),
        Arc::clone(&frame),
        budget,
        Arc::new(cancellation),
    )))?;
    let displays = host.displays()?;
    if displays.iter().next().is_none() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "Windows reported no displays").into());
    }

    let mut leases = new_lease_set()?;
    for display in displays.iter() {
        let lease = host.attach(display)?;
        leases.push(lease);
        host.present(lease, Arc::clone(&frame))?;
    }

    println!("asciiwall is presenting the selected image; press Enter to detach and exit");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_reader = Arc::clone(&stop);
    let input_thread = std::thread::Builder::new()
        .name("asciiwall-console-input".to_owned())
        .spawn(move || {
            let result = wait_for_enter();
            stop_reader.store(true, Ordering::Release);
            result
        })?;

    while !stop.load(Ordering::Acquire) {
        let events = host.poll();
        let baseline = reconcile_host_leases(&host, &mut leases, &events)?;
        for &lease in &leases {
            if !baseline.contains(lease) {
                host.present(lease, Arc::clone(&frame))?;
            }
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    input_thread
        .join()
        .map_err(|_| io::Error::other("console input thread panicked"))??;

    // Include events that arrived as the input thread stopped, then detach only active leases.
    let events = host.poll();
    reconcile_host_leases(&host, &mut leases, &events)?;
    detach_all(&mut leases, |lease| host.detach(lease))?;

    fn glyph_table_memory_bytes(
        repertoire: &GlyphRepertoire,
        config: &GlyphConfig,
    ) -> Result<(u64, u64), RuntimeError> {
        // The builder reserves the record vector and each mask from these validated sizes.
        let glyph_count =
            u64::try_from(repertoire.characters().len()).map_err(|_| RuntimeError::SizeOverflow)?;
        let mask_bytes = u64::from(config.cell_width())
            .checked_mul(u64::from(config.cell_height()))
            .and_then(|bytes| bytes.checked_mul(glyph_count))
            .ok_or(RuntimeError::SizeOverflow)?;
        let record_bytes = u64::try_from(std::mem::size_of::<GlyphRecord>())
            .map_err(|_| RuntimeError::SizeOverflow)?
            .checked_mul(glyph_count)
            .ok_or(RuntimeError::SizeOverflow)?;
        let table_payload_bytes = record_bytes
            .checked_add(mask_bytes)
            .ok_or(RuntimeError::SizeOverflow)?;
        let allocation_headers = std::mem::size_of::<GlyphTable>()
            .checked_add(std::mem::size_of::<[usize; 2]>())
            .ok_or(RuntimeError::SizeOverflow)?;
        let allocation_headers =
            u64::try_from(allocation_headers).map_err(|_| RuntimeError::SizeOverflow)?;
        let table_bytes = allocation_headers
            .checked_add(table_payload_bytes)
            .ok_or(RuntimeError::SizeOverflow)?;
        Ok((table_bytes, table_payload_bytes))
    }

    fn usage_error() -> std::io::Error {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "usage: asciiwall <image.png|jpg> <licensed-font-file> [columns: 1..2048]",
        )
    }

    fn read_bounded(path: &std::path::Path, maximum: usize) -> std::io::Result<Vec<u8>> {
        use std::io::Read as _;
        let mut file = std::fs::File::open(path)?;
        let maximum_plus_one = maximum
            .checked_add(1)
            .ok_or_else(|| std::io::Error::other("font size limit overflow"))?;
        let read_limit = u64::try_from(maximum_plus_one)
            .map_err(|_| std::io::Error::other("font size limit exceeds u64"))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(maximum_plus_one)
            .map_err(|_| std::io::Error::other("unable to reserve bounded font input"))?;
        file.by_ref().take(read_limit).read_to_end(&mut bytes)?;
        if bytes.len() > maximum {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "font exceeds the 16 MiB input limit",
            ));
        }
        Ok(bytes)
    }

    fn wait_for_enter() -> std::io::Result<()> {
        use std::io::Read as _;

        let stdin = std::io::stdin();
        let mut reader = stdin.lock();
        let mut byte = [0_u8; 1];
        loop {
            match reader.read(&mut byte) {
                Ok(0) => return Ok(()),
                Ok(_) if byte[0] == b'\n' || byte[0] == b'\r' => return Ok(()),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
    struct ChargedDecodedFrame {
        frame: DecodedFrame,
        // Keep this after `frame` so its backing pixels are freed before their runtime charge.
        _memory_permit: MemoryPermit,
    }
    fn reserve_frame_memory(
        budget: &Budget,
        resources: &ResourceBudget,
        arc_owned: bool,
    ) -> Result<ascii_runtime::MemoryPermit, RuntimeError> {
        let arc_header_bytes = if arc_owned {
            std::mem::size_of::<[usize; 2]>()
        } else {
            0
        };
        let overhead = std::mem::size_of::<AsciiFrame>()
            .checked_add(arc_header_bytes)
            .ok_or(RuntimeError::SizeOverflow)?;
        let overhead = u64::try_from(overhead).map_err(|_| RuntimeError::SizeOverflow)?;
        let bytes = budget
            .max_frame_bytes()
            .checked_add(overhead)
            .ok_or(RuntimeError::SizeOverflow)?;
        resources.try_reserve_memory(MemoryUsage::new(bytes, 0))
    }

    fn copy_frame_for_host(
        source: &AsciiFrame,
        glyph_count: u32,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Box<dyn std::error::Error>> {
        let mut cells = Vec::new();
        cells.try_reserve_exact(source.cells().len())?;
        cells.extend_from_slice(source.cells());
        Ok(AsciiFrame::try_new(
            source.size(),
            source.metadata(),
            cells,
            glyph_count,
            budget,
            cancellation,
        )?)
    }

    Ok(())
}

#[cfg(windows)]
#[derive(Clone, Copy)]
struct LeaseBaseline {
    leases: [Option<ascii_platform::SurfaceLease>; ascii_platform::MAX_WINDOWS_HOST_DISPLAYS],
    length: usize,
}

#[cfg(windows)]
impl LeaseBaseline {
    fn capture(leases: &[ascii_platform::SurfaceLease]) -> std::io::Result<Self> {
        if leases.len() > ascii_platform::MAX_WINDOWS_HOST_DISPLAYS {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "active lease set exceeds host reconciliation capacity",
            ));
        }
        let mut captured = [None; ascii_platform::MAX_WINDOWS_HOST_DISPLAYS];
        for (slot, lease) in captured.iter_mut().zip(leases) {
            *slot = Some(*lease);
        }
        Ok(Self {
            leases: captured,
            length: leases.len(),
        })
    }

    fn contains(self, lease: ascii_platform::SurfaceLease) -> bool {
        self.leases[..self.length].contains(&Some(lease))
    }
}

#[cfg(windows)]
fn new_lease_set() -> std::io::Result<Vec<ascii_platform::SurfaceLease>> {
    let mut leases = Vec::new();
    leases
        .try_reserve_exact(ascii_platform::MAX_WINDOWS_HOST_DISPLAYS)
        .map_err(|_| std::io::Error::other("unable to reserve display leases"))?;
    Ok(leases)
}

#[cfg(windows)]
fn reconcile_host_leases<H: ascii_platform::HostAdapter>(
    host: &H,
    leases: &mut Vec<ascii_platform::SurfaceLease>,
    batch: &ascii_platform::HostEventBatch,
) -> std::io::Result<LeaseBaseline> {
    if let Some(minimum_revision) = batch.reconciliation_revision() {
        let snapshot = host.reconcile(minimum_revision).map_err(|error| {
            std::io::Error::other(format!("host lease reconciliation failed: {error:?}"))
        })?;
        replace_leases_from_snapshot(leases, &snapshot, minimum_revision)
    } else {
        reduce_lease_events(leases, batch)
    }
}

#[cfg(windows)]
fn reduce_lease_events(
    leases: &mut Vec<ascii_platform::SurfaceLease>,
    batch: &ascii_platform::HostEventBatch,
) -> std::io::Result<LeaseBaseline> {
    if batch.reconciliation_revision().is_some() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "event batch requires authoritative lease reconciliation",
        ));
    }
    let baseline = LeaseBaseline::capture(leases)?;
    for event in batch.iter() {
        match event {
            ascii_platform::HostEvent::SurfaceRetired { lease, .. } => {
                if let Some(index) = leases.iter().position(|active| active == lease) {
                    leases.remove(index);
                }
            }
            ascii_platform::HostEvent::SurfaceAttached(lease) => upsert_lease(leases, *lease)?,
            ascii_platform::HostEvent::CapabilityChanged(_)
            | ascii_platform::HostEvent::HealthChanged { .. }
            | ascii_platform::HostEvent::Feed(_) => {}
        }
    }
    Ok(baseline)
}

#[cfg(windows)]
fn upsert_lease(
    leases: &mut Vec<ascii_platform::SurfaceLease>,
    lease: ascii_platform::SurfaceLease,
) -> std::io::Result<()> {
    if let Some(index) = leases
        .iter()
        .position(|active| active.display() == lease.display())
    {
        if leases[index] == lease {
            return Ok(());
        }
        leases.remove(index);
    }
    if leases.len() == ascii_platform::MAX_WINDOWS_HOST_DISPLAYS
        || leases.len() == leases.capacity()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "host attached more leases than the bounded active set can own",
        ));
    }
    leases.push(lease);
    Ok(())
}

#[cfg(windows)]
fn replace_leases_from_snapshot(
    leases: &mut Vec<ascii_platform::SurfaceLease>,
    snapshot: &ascii_platform::HostStateSnapshot,
    minimum_revision: u64,
) -> std::io::Result<LeaseBaseline> {
    if snapshot.revision() < minimum_revision {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "host reconciliation snapshot is behind the requested revision",
        ));
    }
    if !snapshot.is_complete() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "host reconciliation snapshot is truncated",
        ));
    }
    if snapshot.lease_count() > ascii_platform::MAX_WINDOWS_HOST_DISPLAYS
        || snapshot.lease_count() > leases.capacity()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "host reconciliation snapshot exceeds active lease capacity",
        ));
    }
    let baseline = LeaseBaseline::capture(leases)?;
    let mut authoritative = [None; ascii_platform::MAX_WINDOWS_HOST_DISPLAYS];
    let mut length = 0;
    for lease in snapshot.leases() {
        if lease.owner() != snapshot.host()
            || authoritative[..length]
                .iter()
                .flatten()
                .any(|current: &ascii_platform::SurfaceLease| current.display() == lease.display())
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "host reconciliation snapshot contains invalid lease ownership",
            ));
        }
        authoritative[length] = Some(*lease);
        length += 1;
    }
    leases.clear();
    for lease in authoritative[..length].iter().flatten() {
        leases.push(*lease);
    }
    Ok(baseline)
}

#[cfg(windows)]
fn detach_all<L, E>(
    leases: &mut Vec<L>,
    mut detach: impl FnMut(L) -> Result<(), E>,
) -> Result<(), E> {
    let mut first_error = None;
    for lease in leases.drain(..) {
        match detach(lease) {
            Err(error) if first_error.is_none() => first_error = Some(error),
            _ => {}
        }
    }
    first_error.map_or(Ok(()), Err)
}

#[cfg(all(test, windows))]
mod lease_lifecycle_tests {
    use super::{detach_all, new_lease_set, reconcile_host_leases};
    use ascii_core::{MonitorFallbackMatch, MonitorId, MonitorIdentity};
    use ascii_platform::{
        AdapterVersion, CapabilitySnapshot, HostAdapter, HostEvent, HostEventQueue, HostHealth,
        HostIdentity, HostRestrictions, HostStateSnapshot, MAX_WINDOWS_HOST_DISPLAYS,
        SurfaceLeaseRegistry, SurfaceRetirementReason,
    };

    struct FixtureHost {
        capabilities: CapabilitySnapshot,
        snapshot: HostStateSnapshot,
        events: HostEventQueue,
    }

    impl HostAdapter for FixtureHost {
        fn capabilities(&self) -> CapabilitySnapshot {
            self.capabilities
        }

        fn reconciliation_snapshot(&self) -> HostStateSnapshot {
            self.snapshot
        }

        fn poll(&mut self) -> ascii_platform::HostEventBatch {
            self.events.drain()
        }
    }

    fn fixture_host() -> HostIdentity {
        HostIdentity::new(
            "asciiwall.one-shot-test",
            AdapterVersion {
                major: 1,
                minor: 0,
                patch: 0,
            },
            1,
        )
        .unwrap()
    }

    fn fixture_display(id: u8) -> MonitorIdentity {
        MonitorIdentity::new(
            MonitorId::new([id; 16]).unwrap(),
            MonitorFallbackMatch::new(0, 0, 1920, 1080).unwrap(),
        )
    }

    #[test]
    fn retire_replace_and_reconcile_teardown_use_only_current_leases() {
        let mut registry = SurfaceLeaseRegistry::<MAX_WINDOWS_HOST_DISPLAYS>::new(
            fixture_host(),
            HostRestrictions::empty(),
        )
        .unwrap();
        registry.update_host_health(HostHealth::Healthy).unwrap();
        let retired = registry.attach(fixture_display(1)).unwrap();
        let mut active = new_lease_set().unwrap();
        active.push(retired);

        registry.retire(retired).unwrap();
        let retired_revision = registry.advance_revision().unwrap();
        let replacement = registry.attach(fixture_display(1)).unwrap();
        let replacement_revision = registry.advance_revision().unwrap();
        let capabilities = *registry.capabilities();
        let mut snapshot = HostStateSnapshot::new(capabilities);
        snapshot.set_lease(replacement).unwrap();
        let mut events = HostEventQueue::new();
        assert!(events.push(
            HostEvent::SurfaceRetired {
                lease: retired,
                reason: SurfaceRetirementReason::SurfaceRecreated,
            },
            retired_revision,
        ));
        assert!(events.push(
            HostEvent::SurfaceAttached(replacement),
            replacement_revision,
        ));
        let mut host = FixtureHost {
            capabilities,
            snapshot,
            events,
        };

        let batch = host.poll();
        let baseline = reconcile_host_leases(&host, &mut active, &batch).unwrap();
        assert!(baseline.contains(retired));
        assert!(!baseline.contains(replacement));
        assert_eq!(active.as_slice(), &[replacement]);

        let stale_snapshot = host.snapshot;
        let (_, retirement) = registry
            .update_host_health(HostHealth::Unavailable)
            .unwrap();
        let retired_after_loss = *retirement
            .iter()
            .next()
            .expect("unavailable host retires its current lease");
        assert_eq!(retired_after_loss, replacement);
        let (_, recovered) = registry.update_host_health(HostHealth::Healthy).unwrap();
        assert!(recovered.is_empty());
        let current = registry.attach(fixture_display(1)).unwrap();
        let current_revision = registry.advance_revision().unwrap();
        assert!(current_revision > stale_snapshot.revision());

        let mut overflow = HostEventQueue::new();
        for _ in 0..ascii_platform::MAX_HOST_EVENTS {
            assert!(overflow.push(
                HostEvent::SurfaceRetired {
                    lease: retired_after_loss,
                    reason: SurfaceRetirementReason::HostLost,
                },
                current_revision,
            ));
        }
        assert!(!overflow.push(HostEvent::SurfaceAttached(current), current_revision,));
        let mut host = FixtureHost {
            capabilities: *registry.capabilities(),
            snapshot: stale_snapshot,
            events: overflow,
        };

        let batch = host.poll();
        assert_eq!(batch.reconciliation_revision(), Some(current_revision));
        let unchanged = active.clone();
        assert!(
            reconcile_host_leases(&host, &mut active, &batch).is_err(),
            "the pre-recovery snapshot must not cover the dropped attach revision"
        );
        assert_eq!(
            active, unchanged,
            "a behind snapshot must not mutate the active leases"
        );

        let capabilities = *registry.capabilities();
        let mut current_snapshot = HostStateSnapshot::new(capabilities);
        current_snapshot.set_lease(current).unwrap();
        host.snapshot = current_snapshot;
        let baseline = reconcile_host_leases(&host, &mut active, &batch).unwrap();
        assert!(baseline.contains(replacement));
        assert!(!baseline.contains(current));
        assert_eq!(active.as_slice(), &[current]);

        let mut detached = Vec::new();
        detach_all(&mut active, |lease| {
            detached.push(lease);
            registry.retire(lease).map(|_| ())
        })
        .unwrap();
        assert!(active.is_empty());
        assert_eq!(detached, [current]);
        assert_eq!(registry.active_count(), 0);
    }
}
