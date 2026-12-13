//! WPH-004 contract tests: watch only selected local sources and atomically adopt valid
//! replacements.
//!
//! Most scenarios use an instrumented in-memory [`SourceFs`] so races (replace during decode,
//! mid-write, offline network mount, symlink swap) are deterministic and every file access is
//! logged. One scenario repeats the replacement cycle on the real filesystem through
//! [`LocalSourceFs`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ascii_core::Generation;
use ascii_runtime::invalidation::SettingsFingerprint;
use ascii_runtime::source_watch::{
    CandidateError, ContentHash, DeniedChange, DiscardCause, FileStamp, FsError, IgnoreReason,
    LocalSourceFs, MAX_OUTSTANDING_JOBS, NotifyOutcome, PollOutcome, ReloadContext, ReloadJob,
    ReloadOutcome, RetainReason, SourceCondition, SourceFs, SourceId, SourceWatchLimits,
    SourceWatcher, ValidatedCandidate, WatchError,
};

const DEBOUNCE: Duration = Duration::from_millis(100);

fn base() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\fake")
    } else {
        PathBuf::from("/fake")
    }
}

fn p(relative: &str) -> PathBuf {
    let mut path = base();
    for part in relative.split('/') {
        path.push(part);
    }
    path
}

#[derive(Default)]
struct FakeState {
    files: HashMap<PathBuf, (Vec<u8>, u64)>,
    dirs: HashSet<PathBuf>,
    links: HashMap<PathBuf, PathBuf>,
    offline: Option<PathBuf>,
    clock: u64,
    reads: Vec<PathBuf>,
    write_during_read: Option<(PathBuf, Vec<u8>)>,
}

/// Instrumented filesystem: logs every read, supports file links, offline prefixes and a write
/// racing a read.
#[derive(Default)]
struct FakeFs {
    state: RefCell<FakeState>,
}

impl FakeFs {
    fn dir(&self, path: &Path) {
        self.state.borrow_mut().dirs.insert(path.to_path_buf());
    }

    fn write(&self, path: &Path, bytes: &[u8]) {
        let mut state = self.state.borrow_mut();
        state.clock += 1;
        let clock = state.clock;
        state
            .files
            .insert(path.to_path_buf(), (bytes.to_vec(), clock));
    }

    fn remove(&self, path: &Path) {
        self.state.borrow_mut().files.remove(path);
    }

    fn link(&self, path: &Path, target: &Path) {
        let mut state = self.state.borrow_mut();
        state.files.remove(path);
        state.links.insert(path.to_path_buf(), target.to_path_buf());
    }

    fn set_offline(&self, prefix: Option<&Path>) {
        self.state.borrow_mut().offline = prefix.map(Path::to_path_buf);
    }

    fn race_next_read(&self, path: &Path, bytes: &[u8]) {
        self.state.borrow_mut().write_during_read = Some((path.to_path_buf(), bytes.to_vec()));
    }

    fn reads_of(&self, path: &Path) -> usize {
        self.state
            .borrow()
            .reads
            .iter()
            .filter(|read| *read == path)
            .count()
    }

    fn check_online(&self, path: &Path) -> Result<(), FsError> {
        match &self.state.borrow().offline {
            Some(prefix) if path.starts_with(prefix) => Err(FsError::Unavailable),
            _ => Ok(()),
        }
    }

    fn resolve(&self, path: &Path) -> PathBuf {
        let state = self.state.borrow();
        let mut current = path.to_path_buf();
        for _ in 0..8 {
            match state.links.get(&current) {
                Some(target) => current = target.clone(),
                None => break,
            }
        }
        current
    }
}

impl SourceFs for FakeFs {
    fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.check_online(path)?;
        let resolved = self.resolve(path);
        self.check_online(&resolved)?;
        let state = self.state.borrow();
        if state.files.contains_key(&resolved) || state.dirs.contains(&resolved) {
            Ok(resolved)
        } else {
            Err(FsError::NotFound)
        }
    }

    fn stamp(&self, path: &Path) -> Result<FileStamp, FsError> {
        self.check_online(path)?;
        let resolved = self.resolve(path);
        let state = self.state.borrow();
        let (bytes, clock) = state.files.get(&resolved).ok_or(FsError::NotFound)?;
        Ok(FileStamp {
            len: bytes.len() as u64,
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(*clock)),
        })
    }

    fn read(&self, path: &Path, max_bytes: u64) -> Result<Vec<u8>, FsError> {
        self.check_online(path)?;
        let resolved = self.resolve(path);
        let bytes = {
            let mut state = self.state.borrow_mut();
            state.reads.push(resolved.clone());
            let (bytes, _) = state.files.get(&resolved).ok_or(FsError::NotFound)?;
            if bytes.len() as u64 > max_bytes {
                return Err(FsError::TooLarge);
            }
            bytes.clone()
        };
        let race = self.state.borrow_mut().write_during_read.take();
        if let Some((target, replacement)) = race {
            self.write(&target, &replacement);
        }
        Ok(bytes)
    }
}

/// Scene format used by the tests: `SCENE <name> [ref=<relative path>]... END`.
fn validate(bytes: &[u8]) -> Result<ValidatedCandidate<String>, CandidateError> {
    let text = std::str::from_utf8(bytes).map_err(|_| CandidateError::Invalid("utf-8".into()))?;
    let mut words = text.split_whitespace();
    if words.next() != Some("SCENE") {
        return Err(CandidateError::Invalid("missing SCENE header".into()));
    }
    let name = words.next().ok_or(CandidateError::Incomplete)?.to_owned();
    let mut references = Vec::new();
    for word in words {
        if word == "END" {
            return Ok(ValidatedCandidate {
                references,
                payload: name,
            });
        }
        let reference = word
            .strip_prefix("ref=")
            .ok_or_else(|| CandidateError::Invalid(format!("unexpected token {word}")))?;
        references.push(if reference.starts_with("..") {
            base().join(reference)
        } else {
            p(reference)
        });
    }
    Err(CandidateError::Incomplete)
}

fn context(assignment: u64, settings: u64, apply: u64) -> ReloadContext {
    ReloadContext::new(
        Generation::from_value(assignment),
        SettingsFingerprint::new(settings, 0xfeed),
        apply,
    )
}

fn limits() -> SourceWatchLimits {
    SourceWatchLimits {
        max_sources: 4,
        max_roots: 2,
        max_packages: 2,
        max_source_bytes: 1024,
        max_references: 4,
        debounce: DEBOUNCE,
        max_wait: DEBOUNCE * 5,
        retry_interval: DEBOUNCE,
        max_retry_interval: DEBOUNCE * 4,
        max_retries: 3,
    }
}

fn watcher() -> SourceWatcher {
    SourceWatcher::new(limits(), context(1, 1, 1)).expect("valid limits")
}

/// Polls at each due time until one non-settling outcome appears.
fn drive(watcher: &mut SourceWatcher, fs: &dyn SourceFs, now: &mut Duration) -> PollOutcome {
    for _ in 0..32 {
        let Some(due) = watcher.next_due() else {
            panic!("nothing pending");
        };
        *now = (*now).max(due);
        let mut outcomes = watcher.poll(fs, *now);
        assert!(outcomes.len() <= 1, "one source, at most one outcome");
        match outcomes.pop() {
            Some(PollOutcome::Settling(_)) | None => {}
            Some(outcome) => return outcome,
        }
    }
    panic!("source never stabilized");
}

fn expect_job(outcome: PollOutcome) -> ReloadJob {
    match outcome {
        PollOutcome::Job(job) => job,
        other => panic!("expected a job, got {other:?}"),
    }
}

fn finish(watcher: &mut SourceWatcher, job: ReloadJob) -> ReloadOutcome<String> {
    let (ticket, _, bytes) = job.into_parts();
    watcher.complete(ticket, validate(&bytes))
}

fn adopted_name(outcome: ReloadOutcome<String>) -> (u64, String) {
    match outcome {
        ReloadOutcome::Adopted(adoption) => (adoption.generation, adoption.payload),
        other => panic!("expected adoption, got {other:?}"),
    }
}

/// Selects `scene.txt`, adopts `SCENE one END` and returns the source id.
fn adopted_scene(watcher: &mut SourceWatcher, fs: &FakeFs, now: &mut Duration) -> SourceId {
    fs.write(&p("scene.txt"), b"SCENE one END");
    let id = watcher
        .select_file(fs, &p("scene.txt"), Vec::new())
        .expect("select");
    assert_eq!(
        watcher.request_reload(id, *now),
        Some(NotifyOutcome::Scheduled(id))
    );
    let job = expect_job(drive(watcher, fs, now));
    assert_eq!(adopted_name(finish(watcher, job)), (1, "one".to_owned()));
    id
}

fn active_hash(watcher: &SourceWatcher, id: SourceId) -> ContentHash {
    watcher.source(id).unwrap().active.unwrap().hash
}

#[test]
fn initial_load_waits_for_a_stable_probe_before_reading() {
    let fs = FakeFs::default();
    let mut watcher = watcher();
    fs.write(&p("scene.txt"), b"SCENE one END");
    let id = watcher
        .select_file(&fs, &p("scene.txt"), Vec::new())
        .unwrap();
    watcher.request_reload(id, Duration::ZERO);
    assert!(watcher.poll(&fs, DEBOUNCE / 2).is_empty(), "debounced");
    assert!(matches!(
        watcher.poll(&fs, DEBOUNCE).as_slice(),
        [PollOutcome::Settling(_)]
    ));
    assert_eq!(
        fs.reads_of(&p("scene.txt")),
        0,
        "no read before stable stamp"
    );
    let job = match watcher.poll(&fs, DEBOUNCE * 2).pop() {
        Some(PollOutcome::Job(job)) => job,
        other => panic!("expected job, got {other:?}"),
    };
    assert_eq!(job.bytes(), b"SCENE one END");
    assert_eq!(job.ticket().hash(), ContentHash::of(b"SCENE one END"));
    assert_eq!(job.ticket().context(), context(1, 1, 1));
    let (generation, name) = adopted_name(finish(&mut watcher, job));
    assert_eq!((generation, name.as_str()), (1, "one"));
    assert_eq!(
        watcher.source(id).unwrap().condition,
        SourceCondition::Current
    );
}

#[test]
fn partial_writes_never_replace_the_current_source() {
    let fs = FakeFs::default();
    let mut watcher = watcher();
    let mut now = Duration::ZERO;
    let id = adopted_scene(&mut watcher, &fs, &mut now);
    let original = active_hash(&watcher, id);

    // A writer appends in bursts: every probe sees a different stamp, so nothing is read.
    for chunk in ["SCENE", "SCENE tw", "SCENE two ref="] {
        fs.write(&p("scene.txt"), chunk.as_bytes());
        watcher.notify(&p("scene.txt"), now);
        now += DEBOUNCE;
        let outcomes = watcher.poll(&fs, now);
        assert!(
            outcomes
                .iter()
                .all(|o| matches!(o, PollOutcome::Settling(_))),
            "{outcomes:?}"
        );
    }
    // The writer stalls mid-write: bytes are stable but incomplete.
    fs.write(&p("scene.txt"), b"SCENE two");
    watcher.notify(&p("scene.txt"), now);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(
        finish(&mut watcher, job),
        ReloadOutcome::Retained(id, RetainReason::Incomplete)
    );
    assert_eq!(
        active_hash(&watcher, id),
        original,
        "last valid source kept"
    );

    // A write racing the read changes the stamp: the read is discarded and re-probed.
    fs.write(&p("scene.txt"), b"SCENE two EN");
    watcher.notify(&p("scene.txt"), now);
    now += DEBOUNCE;
    assert!(matches!(
        watcher.poll(&fs, now).as_slice(),
        [PollOutcome::Settling(_)]
    ));
    fs.race_next_read(&p("scene.txt"), b"SCENE two END");
    now += DEBOUNCE;
    assert!(matches!(
        watcher.poll(&fs, now).as_slice(),
        [PollOutcome::Settling(_)]
    ));
    assert_eq!(active_hash(&watcher, id), original);

    // Completed bytes are adopted exactly once.
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(job.bytes(), b"SCENE two END");
    assert_eq!(
        adopted_name(finish(&mut watcher, job)),
        (2, "two".to_owned())
    );
}

#[test]
fn replacement_during_decode_adopts_only_the_newest_bytes() {
    for old_returns_first in [false, true] {
        let fs = FakeFs::default();
        let mut watcher = watcher();
        let mut now = Duration::ZERO;
        let id = adopted_scene(&mut watcher, &fs, &mut now);

        fs.write(&p("scene.txt"), b"SCENE two END");
        watcher.notify(&p("scene.txt"), now);
        let old = expect_job(drive(&mut watcher, &fs, &mut now));

        // The source is replaced while `old` is still decoding (delayed old validation).
        fs.write(&p("scene.txt"), b"SCENE three END");
        watcher.notify(&p("scene.txt"), now);
        let new = expect_job(drive(&mut watcher, &fs, &mut now));
        assert_eq!(watcher.source(id).unwrap().outstanding_jobs, 2);

        let (old_outcome, new_outcome) = if old_returns_first {
            let old_outcome = finish(&mut watcher, old);
            (old_outcome, finish(&mut watcher, new))
        } else {
            let new_outcome = finish(&mut watcher, new);
            (finish(&mut watcher, old), new_outcome)
        };
        assert_eq!(
            old_outcome,
            ReloadOutcome::Discarded(id, DiscardCause::Superseded)
        );
        assert_eq!(adopted_name(new_outcome), (2, "three".to_owned()));
        assert_eq!(
            active_hash(&watcher, id),
            ContentHash::of(b"SCENE three END")
        );
        assert_eq!(watcher.source(id).unwrap().outstanding_jobs, 0);
        assert_eq!(watcher.stats().adopted, 2);
    }
}

#[test]
fn truncate_then_restore_keeps_and_then_reuses_the_last_valid_source() {
    let fs = FakeFs::default();
    let mut watcher = watcher();
    let mut now = Duration::ZERO;
    let id = adopted_scene(&mut watcher, &fs, &mut now);
    let original = active_hash(&watcher, id);

    fs.write(&p("scene.txt"), b"");
    watcher.notify(&p("scene.txt"), now);
    assert!(matches!(
        drive(&mut watcher, &fs, &mut now),
        PollOutcome::Retained(_, RetainReason::Truncated)
    ));
    assert_eq!(active_hash(&watcher, id), original);

    // Restoring the same bytes needs no validation and no adoption.
    fs.write(&p("scene.txt"), b"SCENE one END");
    watcher.notify(&p("scene.txt"), now);
    assert!(matches!(
        drive(&mut watcher, &fs, &mut now),
        PollOutcome::Unchanged(_)
    ));
    assert_eq!(watcher.stats().jobs, 1);

    // Restoring new valid bytes adopts them.
    fs.write(&p("scene.txt"), b"SCENE two END");
    watcher.notify(&p("scene.txt"), now);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(
        adopted_name(finish(&mut watcher, job)),
        (2, "two".to_owned())
    );
}

#[test]
fn removal_retries_with_bounded_backoff_and_recreation_is_adopted() {
    let fs = FakeFs::default();
    let mut watcher = watcher();
    let mut now = Duration::ZERO;
    let id = adopted_scene(&mut watcher, &fs, &mut now);
    let original = active_hash(&watcher, id);

    fs.remove(&p("scene.txt"));
    watcher.notify(&p("scene.txt"), now);
    let mut delays = Vec::new();
    for _ in 0..limits().max_retries + 1 {
        assert!(matches!(
            drive(&mut watcher, &fs, &mut now),
            PollOutcome::Retained(_, RetainReason::Missing)
        ));
        if let Some(due) = watcher.next_due() {
            delays.push(due - now);
        }
    }
    assert_eq!(delays, vec![DEBOUNCE, DEBOUNCE * 2, DEBOUNCE * 4]);
    assert_eq!(
        watcher.next_due(),
        None,
        "retries exhausted; wait for an event"
    );
    assert_eq!(active_hash(&watcher, id), original);
    assert_eq!(
        watcher.source(id).unwrap().condition,
        SourceCondition::Retaining(RetainReason::Missing)
    );

    fs.write(&p("scene.txt"), b"SCENE back END");
    watcher.notify(&p("scene.txt"), now);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(
        adopted_name(finish(&mut watcher, job)),
        (2, "back".to_owned())
    );
}

#[test]
fn offline_network_mount_keeps_last_valid_source_and_recovers_by_retry() {
    let fs = FakeFs::default();
    let mut watcher = watcher();
    let mut now = Duration::ZERO;
    let id = adopted_scene(&mut watcher, &fs, &mut now);

    fs.set_offline(Some(&base()));
    watcher.notify(&p("scene.txt"), now);
    assert!(matches!(
        drive(&mut watcher, &fs, &mut now),
        PollOutcome::Retained(_, RetainReason::Unavailable)
    ));
    assert_eq!(watcher.source(id).unwrap().active.unwrap().generation, 1);

    // The mount returns with new bytes; the scheduled retry adopts them without a new event.
    fs.set_offline(None);
    fs.write(&p("scene.txt"), b"SCENE remote END");
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(
        adopted_name(finish(&mut watcher, job)),
        (2, "remote".to_owned())
    );
}

#[test]
fn hundred_duplicate_events_create_one_job_and_one_adoption() {
    let fs = FakeFs::default();
    let mut watcher = watcher();
    let mut now = Duration::ZERO;
    let id = adopted_scene(&mut watcher, &fs, &mut now);

    fs.write(&p("scene.txt"), b"SCENE two END");
    let before = watcher.stats();
    for _ in 0..100 {
        watcher.notify(&p("scene.txt"), now);
    }
    assert_eq!(watcher.stats().coalesced - before.coalesced, 99);
    assert_eq!(watcher.pending_count(), 1);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(
        adopted_name(finish(&mut watcher, job)),
        (2, "two".to_owned())
    );
    assert_eq!(watcher.stats().jobs - before.jobs, 1);
    assert_eq!(watcher.pending_count(), 0);
    assert_eq!(active_hash(&watcher, id), ContentHash::of(b"SCENE two END"));
}

#[test]
fn event_storm_during_decode_keeps_jobs_bounded_and_adopts_the_newest_once() {
    let fs = FakeFs::default();
    let mut watcher = watcher();
    let mut now = Duration::ZERO;
    let id = adopted_scene(&mut watcher, &fs, &mut now);

    let mut held = Vec::new();
    for index in 0..100 {
        fs.write(&p("scene.txt"), format!("SCENE v{index} END").as_bytes());
        watcher.notify(&p("scene.txt"), now);
        // Two probes per event: bytes are stable long enough for a job whenever a slot is free.
        for _ in 0..2 {
            now += DEBOUNCE;
            for outcome in watcher.poll(&fs, now) {
                if let PollOutcome::Job(job) = outcome {
                    held.push(job);
                }
            }
        }
        let view = watcher.source(id).unwrap();
        assert!(view.outstanding_jobs <= MAX_OUTSTANDING_JOBS);
        assert!(watcher.pending_count() <= 1);
    }
    assert_eq!(
        held.len(),
        usize::from(MAX_OUTSTANDING_JOBS),
        "bounded outstanding work"
    );
    // Every held job read bytes that a later event superseded.
    for job in held {
        assert!(matches!(
            finish(&mut watcher, job),
            ReloadOutcome::Discarded(_, DiscardCause::Superseded)
        ));
    }
    assert_eq!(watcher.source(id).unwrap().active.unwrap().generation, 1);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(
        adopted_name(finish(&mut watcher, job)),
        (2, "v99".to_owned())
    );
    assert_eq!(watcher.stats().adopted, 2);
}

#[test]
fn old_file_events_cannot_replace_a_newer_assignment() {
    let fs = FakeFs::default();
    let mut watcher = watcher();
    let mut now = Duration::ZERO;
    let id = adopted_scene(&mut watcher, &fs, &mut now);

    fs.write(&p("scene.txt"), b"SCENE two END");
    watcher.notify(&p("scene.txt"), now);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));

    // A newer Apply lands while the old reload is validating.
    watcher.rebind(context(1, 1, 2)).unwrap();
    assert_eq!(
        finish(&mut watcher, job),
        ReloadOutcome::Discarded(id, DiscardCause::StaleContext)
    );
    assert_eq!(watcher.source(id).unwrap().active.unwrap().generation, 1);

    // A pending event from before a new assignment is dropped.
    fs.write(&p("scene.txt"), b"SCENE three END");
    watcher.notify(&p("scene.txt"), now);
    watcher.rebind(context(2, 1, 1)).unwrap();
    assert_eq!(watcher.next_due(), None);
    assert!(watcher.poll(&fs, now + DEBOUNCE * 10).is_empty());

    // Older or equal contexts are rejected without side effects.
    assert_eq!(
        watcher.rebind(context(1, 9, 9)),
        Err(WatchError::StaleContext)
    );
    assert_eq!(
        watcher.rebind(context(2, 1, 1)),
        Err(WatchError::StaleContext)
    );
    assert_eq!(
        watcher.rebind(context(2, 2, 0)),
        Err(WatchError::StaleContext)
    );
    assert_eq!(watcher.context(), context(2, 1, 1));

    // A reload under the new assignment carries the new context.
    watcher.request_reload(id, now);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(job.ticket().context(), context(2, 1, 1));
    match finish(&mut watcher, job) {
        ReloadOutcome::Adopted(adoption) => assert_eq!(adoption.context, context(2, 1, 1)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn new_reference_outside_the_selected_root_is_denied_and_never_read() {
    let fs = FakeFs::default();
    let mut watcher = watcher();
    let mut now = Duration::ZERO;
    fs.dir(&p("lib"));
    fs.write(&p("lib/scene.txt"), b"SCENE one ref=lib/tex.png END");
    fs.write(&p("lib/tex.png"), b"png");
    fs.write(&p("secret/keys.txt"), b"secret");
    let root = watcher.add_library_root(&fs, &p("lib")).unwrap();
    let id = watcher
        .track_library_file(&fs, root, &p("lib/scene.txt"), Vec::new())
        .unwrap();
    watcher.request_reload(id, now);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(
        adopted_name(finish(&mut watcher, job)).0,
        1,
        "same-root reference ok"
    );

    for edit in [
        "SCENE two ref=secret/keys.txt END",
        "SCENE two ref=../fake/secret/keys.txt END",
    ] {
        fs.write(&p("lib/scene.txt"), edit.as_bytes());
        watcher.notify(&p("lib/scene.txt"), now);
        let job = expect_job(drive(&mut watcher, &fs, &mut now));
        match finish(&mut watcher, job) {
            ReloadOutcome::Denied(source, change @ DeniedChange::NewReference(_)) => {
                assert_eq!(source, id);
                assert!(change.explain().contains("select it explicitly"));
            }
            other => panic!("expected denial, got {other:?}"),
        }
        assert_eq!(watcher.source(id).unwrap().active.unwrap().generation, 1);
    }
    assert_eq!(fs.reads_of(&p("secret/keys.txt")), 0, "no follow-on access");
    assert_eq!(
        fs.reads_of(&p("lib/tex.png")),
        0,
        "references are never opened"
    );

    // Re-notifying the same denied bytes repeats the explanation without new work.
    let jobs = watcher.stats().jobs;
    watcher.notify(&p("lib/scene.txt"), now);
    assert!(matches!(
        drive(&mut watcher, &fs, &mut now),
        PollOutcome::Denied(_, DeniedChange::NewReference(_))
    ));
    assert_eq!(watcher.stats().jobs, jobs);
}

#[test]
fn selected_file_may_only_reference_approved_paths() {
    let fs = FakeFs::default();
    let mut watcher = watcher();
    let mut now = Duration::ZERO;
    fs.write(&p("scene.txt"), b"SCENE one ref=font.ttf END");
    let id = watcher
        .select_file(&fs, &p("scene.txt"), vec![p("font.ttf")])
        .unwrap();
    watcher.request_reload(id, now);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(adopted_name(finish(&mut watcher, job)).0, 1);

    fs.write(&p("scene.txt"), b"SCENE two ref=font.ttf ref=other.ttf END");
    watcher.notify(&p("scene.txt"), now);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(
        finish(&mut watcher, job),
        ReloadOutcome::Denied(id, DeniedChange::NewReference(p("other.ttf")))
    );

    let refs = "SCENE many ref=a ref=b ref=c ref=d ref=e END";
    fs.write(&p("scene.txt"), refs.as_bytes());
    watcher.notify(&p("scene.txt"), now);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(
        finish(&mut watcher, job),
        ReloadOutcome::Denied(id, DeniedChange::TooManyReferences)
    );
}

#[test]
fn symlink_swap_into_an_unselected_file_is_denied_without_reading_it() {
    let fs = FakeFs::default();
    let mut watcher = watcher();
    let mut now = Duration::ZERO;
    let id = adopted_scene(&mut watcher, &fs, &mut now);
    fs.write(&p("private/diary.txt"), b"SCENE leaked END");

    fs.link(&p("scene.txt"), &p("private/diary.txt"));
    watcher.notify(&p("scene.txt"), now);
    match drive(&mut watcher, &fs, &mut now) {
        PollOutcome::Denied(source, DeniedChange::PathSwapped) => assert_eq!(source, id),
        other => panic!("expected path swap denial, got {other:?}"),
    }
    assert_eq!(fs.reads_of(&p("private/diary.txt")), 0);
    assert!(
        DeniedChange::PathSwapped
            .explain()
            .contains("select the new file")
    );
    assert_eq!(watcher.source(id).unwrap().active.unwrap().generation, 1);
    assert_eq!(watcher.next_due(), None, "denials are not retried");

    // Events naming the unselected file are outside the scope.
    assert_eq!(
        watcher.notify(&p("private/diary.txt"), now),
        NotifyOutcome::Ignored(IgnoreReason::OutsideScope)
    );
}

#[test]
fn imported_packages_are_immutable_and_scope_never_expands_silently() {
    let fs = FakeFs::default();
    let mut watcher = watcher();
    let mut now = Duration::ZERO;
    let package_hash = ContentHash::of(b"package");
    fs.dir(&p("lib"));
    fs.dir(&p("lib/packages/rain"));
    fs.write(&p("lib/packages/rain/recipe.toml"), b"SCENE rain END");
    fs.write(&p("lib/scene.txt"), b"SCENE one END");
    fs.write(&p("lib/other.txt"), b"SCENE other END");
    fs.write(&p("outside.txt"), b"SCENE out END");
    let root = watcher.add_library_root(&fs, &p("lib")).unwrap();
    watcher
        .protect_package(&fs, &p("lib/packages/rain"), package_hash)
        .unwrap();

    // Packaged files cannot be selected or tracked, and their events are ignored.
    assert_eq!(
        watcher.select_file(&fs, &p("lib/packages/rain/recipe.toml"), Vec::new()),
        Err(WatchError::ImmutablePackage(package_hash))
    );
    assert_eq!(
        watcher.track_library_file(&fs, root, &p("lib/packages/rain/recipe.toml"), Vec::new()),
        Err(WatchError::ImmutablePackage(package_hash))
    );
    assert_eq!(
        watcher.notify(&p("lib/packages/rain/recipe.toml"), now),
        NotifyOutcome::Ignored(IgnoreReason::ImmutablePackage(package_hash))
    );

    // A tracked recipe cannot newly reference packaged assets: rebuild the package instead.
    let id = watcher
        .track_library_file(&fs, root, &p("lib/scene.txt"), Vec::new())
        .unwrap();
    watcher.request_reload(id, now);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(adopted_name(finish(&mut watcher, job)).0, 1);
    fs.write(
        &p("lib/scene.txt"),
        b"SCENE two ref=lib/packages/rain/recipe.toml END",
    );
    watcher.notify(&p("lib/scene.txt"), now);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    match finish(&mut watcher, job) {
        ReloadOutcome::Denied(_, change @ DeniedChange::PackagedReference(hash)) => {
            assert_eq!(hash, package_hash);
            assert!(change.explain().contains("rebuild the package"));
        }
        other => panic!("expected packaged-reference denial, got {other:?}"),
    }
    assert_eq!(fs.reads_of(&p("lib/packages/rain/recipe.toml")), 0);

    // Untracked library changes only raise a coalesced rescan flag; nothing is read.
    assert_eq!(
        watcher.notify(&p("lib/other.txt"), now),
        NotifyOutcome::LibraryChanged(root)
    );
    assert_eq!(
        watcher.notify(&p("lib/new.txt"), now),
        NotifyOutcome::LibraryChanged(root)
    );
    assert_eq!(watcher.take_library_changes(), vec![root]);
    assert!(watcher.take_library_changes().is_empty());
    assert_eq!(fs.reads_of(&p("lib/other.txt")), 0);
    assert_eq!(
        watcher.notify(&p("outside.txt"), now),
        NotifyOutcome::Ignored(IgnoreReason::OutsideScope)
    );

    // Explicit scope growth is checked and bounded.
    assert_eq!(
        watcher.track_library_file(&fs, root, &p("outside.txt"), Vec::new()),
        Err(WatchError::OutsideRoot)
    );
    assert!(matches!(
        watcher.select_file(&fs, Path::new("relative.txt"), Vec::new()),
        Err(WatchError::NotNormalized(_))
    ));
    assert!(matches!(
        watcher.select_file(
            &fs,
            &base().join("lib").join("..").join("outside.txt"),
            Vec::new()
        ),
        Err(WatchError::NotNormalized(_))
    ));
    assert_eq!(
        watcher.select_file(&fs, &p("lib/scene.txt"), Vec::new()),
        Err(WatchError::Duplicate)
    );
    for index in 0..3 {
        let path = p(&format!("extra{index}.txt"));
        fs.write(&path, b"SCENE x END");
        watcher.select_file(&fs, &path, Vec::new()).unwrap();
    }
    fs.write(&p("extra9.txt"), b"SCENE x END");
    assert_eq!(
        watcher.select_file(&fs, &p("extra9.txt"), Vec::new()),
        Err(WatchError::Limit)
    );
    fs.dir(&p("lib2"));
    fs.dir(&p("lib3"));
    watcher.add_library_root(&fs, &p("lib2")).unwrap();
    assert_eq!(
        watcher.add_library_root(&fs, &p("lib3")),
        Err(WatchError::Limit)
    );
    // An already-watched root cannot become a package after the fact.
    assert_eq!(
        watcher.protect_package(&fs, &p("lib2"), package_hash),
        Err(WatchError::ImmutablePackage(package_hash))
    );
}

#[test]
fn oversized_sources_are_retained_without_reading() {
    let fs = FakeFs::default();
    let mut watcher = watcher();
    let mut now = Duration::ZERO;
    let id = adopted_scene(&mut watcher, &fs, &mut now);
    fs.write(&p("scene.txt"), &vec![b'x'; 2048]);
    let reads = fs.reads_of(&p("scene.txt"));
    watcher.notify(&p("scene.txt"), now);
    assert!(matches!(
        drive(&mut watcher, &fs, &mut now),
        PollOutcome::Retained(_, RetainReason::TooLarge)
    ));
    assert_eq!(fs.reads_of(&p("scene.txt")), reads);
    assert_eq!(watcher.source(id).unwrap().active.unwrap().generation, 1);
}

#[test]
fn invalid_limits_are_rejected() {
    let mut bad = limits();
    bad.max_wait = DEBOUNCE / 2;
    assert!(matches!(
        SourceWatcher::new(bad, context(0, 0, 0)),
        Err(WatchError::InvalidConfig)
    ));
    let mut bad = limits();
    bad.max_sources = 0;
    assert!(matches!(
        SourceWatcher::new(bad, context(0, 0, 0)),
        Err(WatchError::InvalidConfig)
    ));
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "asciiwall-wph004-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn real_filesystem_atomic_replace_truncate_and_recreate() {
    let dir = TempDir::new("local");
    let scene = dir.0.join("scene.txt");
    let staging = dir.0.join("scene.tmp");
    let fs = LocalSourceFs;
    let mut watcher = watcher();
    let mut now = Duration::ZERO;
    std::fs::write(&scene, b"SCENE one END").unwrap();
    let id = watcher.select_file(&fs, &scene, Vec::new()).unwrap();
    watcher.request_reload(id, now);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(
        adopted_name(finish(&mut watcher, job)),
        (1, "one".to_owned())
    );

    // Atomic replace through rename.
    std::fs::write(&staging, b"SCENE two END").unwrap();
    std::fs::rename(&staging, &scene).unwrap();
    watcher.notify(&scene, now);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(
        adopted_name(finish(&mut watcher, job)),
        (2, "two".to_owned())
    );

    // Truncation keeps the last valid source.
    std::fs::write(&scene, b"").unwrap();
    watcher.notify(&scene, now);
    assert!(matches!(
        drive(&mut watcher, &fs, &mut now),
        PollOutcome::Retained(_, RetainReason::Truncated)
    ));

    // Removal keeps it too; recreation is adopted.
    std::fs::remove_file(&scene).unwrap();
    watcher.notify(&scene, now);
    assert!(matches!(
        drive(&mut watcher, &fs, &mut now),
        PollOutcome::Retained(_, RetainReason::Missing)
    ));
    assert_eq!(watcher.source(id).unwrap().active.unwrap().generation, 2);
    std::fs::write(&scene, b"SCENE three END").unwrap();
    watcher.notify(&scene, now);
    let job = expect_job(drive(&mut watcher, &fs, &mut now));
    assert_eq!(
        adopted_name(finish(&mut watcher, job)),
        (3, "three".to_owned())
    );

    // A real symlink swap, where the platform permits creating one.
    let unselected = dir.0.join("unselected.txt");
    std::fs::write(&unselected, b"SCENE leaked END").unwrap();
    std::fs::remove_file(&scene).unwrap();
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&unselected, &scene).is_ok();
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&unselected, &scene).is_ok();
    #[cfg(not(any(windows, unix)))]
    let linked = false;
    if linked {
        watcher.notify(&scene, now);
        assert!(matches!(
            drive(&mut watcher, &fs, &mut now),
            PollOutcome::Denied(_, DeniedChange::PathSwapped)
        ));
        assert_eq!(watcher.source(id).unwrap().active.unwrap().generation, 3);
    }
}
