use std::env;
use std::fs;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ascii_core::{Budget, BudgetKind, CancellationToken, Error};
use ascii_media::{DecodeLimits, DecodeResources, decode_animation, decode_image};
use image::ImageEncoder;
use sha2::{Digest, Sha256};

const MUTATIONS_PER_FIXTURE: usize = 12;

#[derive(Clone, Copy)]
enum FixtureKind {
    Png,
    Jpeg,
    Apng,
    Gif,
}

fn limits(resources: DecodeResources) -> DecodeLimits {
    DecodeLimits::new(
        Budget::new(1 << 20, 1 << 20, 1 << 20),
        resources,
        8,
        8,
        1 << 20,
        1 << 20,
    )
}

fn png() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes)
        .write_image(&[10, 20, 30], 1, 1, image::ColorType::Rgb8.into())
        .unwrap();
    bytes
}

fn jpeg() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 100)
        .encode(&[255, 0, 0, 0, 255, 0], 2, 1, image::ColorType::Rgb8.into())
        .unwrap();
    bytes
}

fn apng() -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_animated(1, 0).unwrap();
        encoder.validate_sequence(true);
        let mut writer = encoder.write_header().unwrap();
        writer.set_frame_delay(1, 10).unwrap();
        writer.set_dispose_op(png::DisposeOp::None).unwrap();
        writer.set_blend_op(png::BlendOp::Source).unwrap();
        writer.write_image_data(&[10, 20, 30, 255]).unwrap();
        writer.finish().unwrap();
    }
    bytes
}

fn gif() -> Vec<u8> {
    let palette = [0, 0, 0, 255, 0, 0];
    let mut bytes = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut bytes, 1, 1, &palette).unwrap();
        let frame = gif::Frame::from_indexed_pixels(1, 1, vec![1], None);
        encoder.write_frame(&frame).unwrap();
    }
    bytes
}

fn decode(kind: FixtureKind, bytes: &[u8], limits: &DecodeLimits) -> Result<(), Error> {
    let token = CancellationToken::new();
    match kind {
        FixtureKind::Png | FixtureKind::Jpeg => {
            decode_image(&mut Cursor::new(bytes), limits, &token).map(drop)
        }
        FixtureKind::Apng | FixtureKind::Gif => {
            decode_animation(&mut Cursor::new(bytes), limits, &token).map(drop)
        }
    }
}

fn next(seed: &mut u32) -> u32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    *seed
}

fn mutation_fuzz(kind: FixtureKind, valid: &[u8], initial_seed: u32) {
    const SEEDS: [u32; 4] = [0x1357_9bdf, 0x2468_ace1, 0xdead_beef, 0x5eed_cafe];
    assert!(!valid.is_empty());
    let resources = DecodeResources::new(1, 1 << 20);
    let decode_limits = limits(resources.clone());
    let baseline = (resources.cpu_bytes_in_use(), resources.active_decodes());

    assert!(decode(kind, valid, &decode_limits).is_ok());
    let mut bad_header = valid.to_vec();
    bad_header[0] ^= 1;
    assert!(matches!(
        decode(kind, &bad_header, &decode_limits),
        Err(Error::Unsupported(
            ascii_core::UnsupportedReason::UnsupportedFormat
        ))
    ));
    assert_eq!(
        (resources.cpu_bytes_in_use(), resources.active_decodes()),
        baseline,
        "known-invalid header retained admission resources"
    );
    assert!(decode(kind, valid, &decode_limits).is_ok());
    assert_eq!(
        (resources.cpu_bytes_in_use(), resources.active_decodes()),
        baseline,
        "valid recovery after known-invalid header retained resources"
    );

    for iteration in 1..MUTATIONS_PER_FIXTURE {
        let mut seed = initial_seed ^ SEEDS[iteration % SEEDS.len()];
        let mut mutated = valid.to_vec();
        let offset = if iteration == 1 {
            mutated.len() - 1
        } else {
            (next(&mut seed) as usize) % mutated.len()
        };
        let bit = 1_u8 << (next(&mut seed) % 8);
        mutated[offset] ^= bit;

        let result = decode(kind, &mutated, &decode_limits);
        match result {
            Ok(()) => {}
            Err(Error::Malformed(_) | Error::Unsupported(_) | Error::BudgetExceeded(_)) => {}
            Err(other) => panic!("mutation returned unexpected error: {other:?}"),
        }
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            baseline,
            "mutation iteration {iteration} retained admission resources"
        );

        assert!(decode(kind, valid, &decode_limits).is_ok());
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            baseline,
            "valid recovery iteration {iteration} retained resources"
        );
    }
}

#[test]
fn bounded_seeded_mutations_reclaim_admission_and_recover() {
    mutation_fuzz(FixtureKind::Png, &png(), 0x0040_0001);
    mutation_fuzz(FixtureKind::Jpeg, &jpeg(), 0x0040_0002);
    mutation_fuzz(FixtureKind::Gif, &gif(), 0x0040_0003);
    mutation_fuzz(FixtureKind::Apng, &apng(), 0x0040_0004);
}

#[test]
fn encoded_input_budget_failure_reclaims_admission_and_recovers() {
    let valid = png();
    let resources = DecodeResources::new(1, 1 << 20);
    let constrained_limits = DecodeLimits::new(
        Budget::new(1 << 20, 0, 1 << 20),
        resources.clone(),
        8,
        8,
        1 << 20,
        1 << 20,
    );
    let baseline = (resources.cpu_bytes_in_use(), resources.active_decodes());
    assert!(matches!(
        decode_image(
            &mut Cursor::new(&valid),
            &constrained_limits,
            &CancellationToken::new()
        ),
        Err(Error::BudgetExceeded(BudgetKind::RasterBytes))
    ));
    assert_eq!(
        (resources.cpu_bytes_in_use(), resources.active_decodes()),
        baseline
    );
    assert!(decode(FixtureKind::Png, &valid, &limits(resources.clone())).is_ok());
    assert_eq!(
        (resources.cpu_bytes_in_use(), resources.active_decodes()),
        baseline
    );
}

// A seekable local stream can report its full extent and still end early while being read.
// One-byte reads also exercise every short-read boundary in the generated corpus.
struct ShortReader<'a> {
    cursor: Cursor<&'a [u8]>,
    eof_at: Option<u64>,
    interrupt_once: bool,
    largest_request: usize,
}

impl Read for ShortReader<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.largest_request = self.largest_request.max(output.len());
        if self.interrupt_once {
            self.interrupt_once = false;
            return Err(io::ErrorKind::Interrupted.into());
        }
        if self.eof_at.is_some_and(|end| self.cursor.position() >= end) {
            return Ok(0);
        }
        let count = output.len().min(1);
        self.cursor.read(&mut output[..count])
    }
}

impl Seek for ShortReader<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(position)
    }
}

fn decode_short(
    kind: FixtureKind,
    input: &mut ShortReader<'_>,
    limits: &DecodeLimits,
) -> Result<(), Error> {
    let token = CancellationToken::new();
    match kind {
        FixtureKind::Png | FixtureKind::Jpeg => decode_image(input, limits, &token).map(drop),
        FixtureKind::Apng | FixtureKind::Gif => decode_animation(input, limits, &token).map(drop),
    }
}

#[test]
fn short_stream_failures_preserve_live_outputs_and_recover_across_codecs() {
    let resources = DecodeResources::new(1, 1 << 20);
    let decode_limits = limits(resources.clone());
    let token = CancellationToken::new();
    let still = decode_image(&mut Cursor::new(png()), &decode_limits, &token).unwrap();
    let animation = decode_animation(&mut Cursor::new(gif()), &decode_limits, &token).unwrap();
    let still_pixels = still.pixels().to_vec();
    let animation_pixels = animation.frames()[0].image().pixels().to_vec();
    let retained = resources.cpu_bytes_in_use();
    assert!(retained > 0);
    assert_eq!(resources.active_decodes(), 0);

    for (kind, valid) in [
        (FixtureKind::Png, png()),
        (FixtureKind::Jpeg, jpeg()),
        (FixtureKind::Gif, gif()),
        (FixtureKind::Apng, apng()),
    ] {
        // Fail after sniffing, when the encoded snapshot has already been reserved.
        let mut truncated = ShortReader {
            cursor: Cursor::new(&valid),
            eof_at: Some(13),
            interrupt_once: true,
            largest_request: 0,
        };
        assert!(matches!(
            decode_short(kind, &mut truncated, &decode_limits),
            Err(Error::Malformed(
                ascii_core::MalformedReason::InvalidEncodedData
            ))
        ));
        assert!(truncated.largest_request <= 128);
        assert_eq!(resources.active_decodes(), 0);
        assert_eq!(resources.cpu_bytes_in_use(), retained);
        assert_eq!(still.pixels(), still_pixels);
        assert_eq!(animation.frames()[0].image().pixels(), animation_pixels);

        let mut complete = ShortReader {
            cursor: Cursor::new(&valid),
            eof_at: None,
            interrupt_once: true,
            largest_request: 0,
        };
        assert!(decode_short(kind, &mut complete, &decode_limits).is_ok());
        assert!(complete.largest_request <= 128);
        assert_eq!(resources.active_decodes(), 0);
        assert_eq!(resources.cpu_bytes_in_use(), retained);
    }

    drop(still);
    assert!(resources.cpu_bytes_in_use() > 0);
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
}

struct HeldReader {
    cursor: Cursor<Vec<u8>>,
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
    reads: usize,
}

impl Read for HeldReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // The first read is the format prefix; hold the next read after snapshot admission.
        if self.reads == 1 {
            let _ = self.entered.send(());
            let _ = self.release.recv();
        }
        self.reads += 1;
        self.cursor.read(buffer)
    }
}

impl Seek for HeldReader {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(position)
    }
}

const HELPER_MARKER_DIR_ENV: &str = "ASCII_MEDIA_ADMISSION_HELPER_DIR";
const HELPER_MARKER_SECRET_ENV: &str = "ASCII_MEDIA_ADMISSION_HELPER_SECRET";

struct HelperMarker {
    directory: PathBuf,
    secret: String,
    cleanup: bool,
}

impl HelperMarker {
    fn create() -> io::Result<Self> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        for attempt in 0..1024_u32 {
            let secret = format!("{}-{timestamp}-{attempt}", std::process::id());
            let directory = env::temp_dir().join(format!("ascii-media-admission-{secret}"));
            match fs::create_dir(&directory) {
                Ok(()) => {
                    if let Err(error) = fs::write(directory.join("secret"), secret.as_bytes()) {
                        let _ = fs::remove_dir_all(&directory);
                        return Err(error);
                    }
                    return Ok(Self {
                        directory,
                        secret,
                        cleanup: true,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not create a unique media-admission helper marker",
        ))
    }

    fn preserve_for_possible_child(&mut self) {
        self.cleanup = false;
    }
}

impl Drop for HelperMarker {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}

struct HelperChild<'marker> {
    child: Child,
    marker: &'marker mut HelperMarker,
    abandoned: bool,
}

impl Drop for HelperChild<'_> {
    fn drop(&mut self) {
        if self.abandoned {
            return;
        }
        match self.child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {}
            Err(error) => eprintln!("could not poll isolated helper during cleanup: {error}"),
        }
        match self.child.kill() {
            Ok(()) => {
                if let Err(error) = self.child.wait() {
                    eprintln!("could not reap terminated isolated helper: {error}");
                    self.marker.preserve_for_possible_child();
                }
            }
            Err(error) => match self.child.try_wait() {
                Ok(Some(_)) => {}
                _ => {
                    eprintln!(
                        "could not terminate isolated helper ({error}); dropping its handle \
                         without waiting and retaining its marker"
                    );
                    self.marker.preserve_for_possible_child();
                }
            },
        }
    }
}

fn is_helper_process() -> bool {
    let Some(directory) = env::var_os(HELPER_MARKER_DIR_ENV) else {
        return false;
    };
    let Ok(secret) = env::var(HELPER_MARKER_SECRET_ENV) else {
        return false;
    };
    if secret.is_empty() {
        return false;
    }
    match fs::read_to_string(PathBuf::from(directory).join("secret")) {
        Ok(expected) => expected == secret,
        Err(_) => false,
    }
}

fn run_isolated_admission_scenario() {
    const WORKER_TIMEOUT: Duration = Duration::from_secs(30);
    const TEST_FILTER: &str = "overlapping_admissions_reclaim_cancelled_and_failed_reservations";

    let mut marker = HelperMarker::create().expect("create unique helper marker");
    let executable = env::current_exe().expect("locate current test executable");
    let child = Command::new(executable)
        .arg("--exact")
        .arg(TEST_FILTER)
        .arg("--nocapture")
        .env(HELPER_MARKER_DIR_ENV, &marker.directory)
        .env(HELPER_MARKER_SECRET_ENV, &marker.secret)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start isolated media-admission helper");
    let mut child = HelperChild {
        child,
        marker: &mut marker,
        abandoned: false,
    };
    let started = Instant::now();
    loop {
        match child.child.try_wait().expect("poll isolated helper") {
            Some(status) => {
                assert!(status.success(), "isolated helper failed with {status}");
                break;
            }
            None if started.elapsed() >= WORKER_TIMEOUT => match child.child.kill() {
                Ok(()) => match child.child.wait() {
                    Ok(status) => panic!(
                        "isolated media-admission helper timed out after {WORKER_TIMEOUT:?}: \
                         {status}"
                    ),
                    Err(error) => {
                        child.marker.preserve_for_possible_child();
                        child.abandoned = true;
                        panic!(
                            "isolated media-admission helper timed out after {WORKER_TIMEOUT:?}; \
                             kill succeeded but wait failed: {error}"
                        );
                    }
                },
                Err(kill_error) => match child.child.try_wait() {
                    Ok(Some(status)) => panic!(
                        "isolated media-admission helper timed out after {WORKER_TIMEOUT:?}; \
                         kill failed ({kill_error}) but child exited with {status}"
                    ),
                    _ => {
                        child.marker.preserve_for_possible_child();
                        child.abandoned = true;
                        panic!(
                            "isolated media-admission helper timed out after {WORKER_TIMEOUT:?}; \
                             kill failed ({kill_error}), dropping its handle without waiting"
                        );
                    }
                },
            },
            None => thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn run_concurrent_admission_scenario() {
    const ENTRY_TIMEOUT: Duration = Duration::from_secs(5);

    let valid = png();
    let encoded_len = u64::try_from(valid.len()).unwrap();
    let resources = DecodeResources::new(2, 1 << 20);
    let decode_limits = limits(resources.clone());
    let baseline = (resources.cpu_bytes_in_use(), resources.active_decodes());

    thread::scope(|scope| {
        let (first_entered_tx, first_entered_rx) = mpsc::channel();
        let (first_release_tx, first_release_rx) = mpsc::channel();
        let first_cancel = Arc::new(CancellationToken::new());
        let first_thread_cancel = Arc::clone(&first_cancel);
        let first_thread_limits = decode_limits.clone();
        let first_bytes = valid.clone();
        let first = scope.spawn(move || {
            let mut input = HeldReader {
                cursor: Cursor::new(first_bytes),
                entered: first_entered_tx,
                release: first_release_rx,
                reads: 0,
            };
            decode_image(&mut input, &first_thread_limits, &first_thread_cancel).map(drop)
        });
        // Five seconds only bounds a stalled test; ordering is established by these channels.
        first_entered_rx
            .recv_timeout(ENTRY_TIMEOUT)
            .expect("first decode reaches held snapshot read");
        assert_eq!(resources.active_decodes(), 1);
        assert_eq!(resources.cpu_bytes_in_use(), encoded_len);

        let (second_entered_tx, second_entered_rx) = mpsc::channel();
        let (second_release_tx, second_release_rx) = mpsc::channel();
        let second_thread_limits = decode_limits.clone();
        let second_bytes = valid.clone();
        let second = scope.spawn(move || {
            let mut input = HeldReader {
                cursor: Cursor::new(second_bytes),
                entered: second_entered_tx,
                release: second_release_rx,
                reads: 0,
            };
            decode_image(&mut input, &second_thread_limits, &CancellationToken::new()).map(drop)
        });
        second_entered_rx
            .recv_timeout(ENTRY_TIMEOUT)
            .expect("second decode reaches held snapshot read");
        assert_eq!(resources.active_decodes(), 2);
        assert_eq!(resources.cpu_bytes_in_use(), encoded_len * 2);

        assert!(matches!(
            decode_image(
                &mut Cursor::new(&valid),
                &decode_limits,
                &CancellationToken::new()
            ),
            Err(Error::BudgetExceeded(BudgetKind::DecodeConcurrency))
        ));
        assert_eq!(resources.active_decodes(), 2);
        assert_eq!(resources.cpu_bytes_in_use(), encoded_len * 2);

        first_cancel.cancel();
        first_release_tx
            .send(())
            .expect("first decode is still held");
        assert!(matches!(first.join().unwrap(), Err(Error::Cancelled)));
        assert_eq!(resources.active_decodes(), 1);
        assert_eq!(resources.cpu_bytes_in_use(), encoded_len);

        let mut invalid = valid.clone();
        *invalid.last_mut().unwrap() ^= 1;
        assert!(matches!(
            decode_image(
                &mut Cursor::new(invalid),
                &decode_limits,
                &CancellationToken::new()
            ),
            Err(Error::Malformed(_))
        ));
        assert_eq!(resources.active_decodes(), 1);
        assert_eq!(resources.cpu_bytes_in_use(), encoded_len);

        second_release_tx
            .send(())
            .expect("second decode is still held");
        assert!(second.join().unwrap().is_ok());
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            baseline
        );

        assert!(decode(FixtureKind::Png, &valid, &decode_limits).is_ok());
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            baseline
        );
    });
}

fn run_retained_output_pressure_scenario() {
    const ENTRY_TIMEOUT: Duration = Duration::from_secs(5);

    // Three legal JPEG COM segments enlarge the encoded snapshot without enlarging
    // the 2x1 raster; all bytes and samples are generated locally.
    let original_jpeg = jpeg();
    assert_eq!(&original_jpeg[..2], &[0xff, 0xd8]);
    let mut padded_jpeg = vec![0xff, 0xd8];
    for _ in 0..3 {
        padded_jpeg.extend_from_slice(&[0xff, 0xfe, 0xff, 0xff]);
        padded_jpeg.extend_from_slice(&[0; 65_533]);
    }
    padded_jpeg.extend_from_slice(&original_jpeg[2..]);
    let encoded_len = u64::try_from(padded_jpeg.len()).unwrap();
    println!(
        "retained-pressure jpeg_sha256={:x} settings=jpeg-2x1-quality100;three-com-65533-zero-bytes",
        Sha256::digest(&padded_jpeg)
    );

    // Two snapshots fit without the seven retained raster bytes, but not with them.
    // Three segments make the snapshot larger than JPEG's two 64 KiB fixed
    // scratch allowances and row scratch, so one complete decode can recover
    // under the same shared and per-operation limits.
    let resources = DecodeResources::new(2, encoded_len * 2 + 6);
    let decode_limits = limits(resources.clone());
    let token = CancellationToken::new();
    let still = decode_image(&mut Cursor::new(png()), &decode_limits, &token).unwrap();
    let animation = decode_animation(&mut Cursor::new(gif()), &decode_limits, &token).unwrap();
    let still_pixels = still.pixels().to_vec();
    let animation_pixels = animation.frames()[0].image().pixels().to_vec();
    let retained = resources.cpu_bytes_in_use();
    assert_eq!(retained, 7);
    assert_eq!(resources.active_decodes(), 0);
    let expected_jpeg = decode_image(&mut Cursor::new(&original_jpeg), &decode_limits, &token)
        .unwrap()
        .pixels()
        .to_vec();
    assert_eq!(resources.cpu_bytes_in_use(), retained);

    thread::scope(|scope| {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let cancel = Arc::new(CancellationToken::new());
        let worker_cancel = Arc::clone(&cancel);
        let worker_limits = decode_limits.clone();
        let worker_bytes = padded_jpeg.clone();
        let worker = scope.spawn(move || {
            let mut input = HeldReader {
                cursor: Cursor::new(worker_bytes),
                entered: entered_tx,
                release: release_rx,
                reads: 0,
            };
            decode_image(&mut input, &worker_limits, &worker_cancel).map(drop)
        });
        entered_rx
            .recv_timeout(ENTRY_TIMEOUT)
            .expect("JPEG reaches held snapshot read");
        assert_eq!(resources.active_decodes(), 1);
        assert_eq!(resources.cpu_bytes_in_use(), retained + encoded_len);

        assert!(matches!(
            decode_image(&mut Cursor::new(&padded_jpeg), &decode_limits, &token),
            Err(Error::BudgetExceeded(BudgetKind::RasterBytes))
        ));
        assert_eq!(resources.active_decodes(), 1);
        assert_eq!(resources.cpu_bytes_in_use(), retained + encoded_len);
        assert_eq!(still.pixels(), still_pixels);
        assert_eq!(animation.frames()[0].image().pixels(), animation_pixels);

        cancel.cancel();
        release_tx.send(()).expect("JPEG is still held");
        assert!(matches!(worker.join().unwrap(), Err(Error::Cancelled)));
        assert_eq!(resources.active_decodes(), 0);
        assert_eq!(resources.cpu_bytes_in_use(), retained);

        let recovered =
            decode_image(&mut Cursor::new(&padded_jpeg), &decode_limits, &token).unwrap();
        assert_eq!(recovered.pixels(), expected_jpeg);
        drop(recovered);
        assert_eq!(resources.active_decodes(), 0);
        assert_eq!(resources.cpu_bytes_in_use(), retained);
    });
    drop(still);
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
}

fn run_cross_format_admission_scenario() {
    const ENTRY_TIMEOUT: Duration = Duration::from_secs(5);
    let png = include_bytes!("../../../fuzz/corpus/image_decode/repo-png-1x1");
    let jpeg = include_bytes!("../../../fuzz/corpus/image_decode/repo-jpeg-2x1");
    let apng = include_bytes!("../../../fuzz/corpus/image_decode/repo-apng-1x1");
    let gif = include_bytes!("../../../fuzz/corpus/image_decode/repo-gif-1x1");
    let resources = DecodeResources::new(2, 1 << 20);
    let decode_limits = limits(resources.clone());
    let token = CancellationToken::new();
    let baseline = (resources.cpu_bytes_in_use(), resources.active_decodes());
    let still = decode_image(&mut Cursor::new(png), &decode_limits, &token).unwrap();
    let animation = decode_animation(&mut Cursor::new(gif), &decode_limits, &token).unwrap();
    let still_pixels = still.pixels().to_vec();
    let animation_pixels = animation.frames()[0].image().pixels().to_vec();
    let retained = resources.cpu_bytes_in_use();
    assert_eq!(still_pixels, [10, 20, 30]);
    assert_eq!(animation_pixels, [255, 0, 0, 255]);
    assert!(retained > 0);
    assert_eq!(resources.active_decodes(), 0);
    let apng_len = u64::try_from(apng.len()).unwrap();
    let jpeg_len = u64::try_from(jpeg.len()).unwrap();

    thread::scope(|scope| {
        let (animation_entered_tx, animation_entered_rx) = mpsc::channel();
        let (animation_release_tx, animation_release_rx) = mpsc::channel();
        let cancel = Arc::new(CancellationToken::new());
        let worker_cancel = Arc::clone(&cancel);
        let worker_limits = decode_limits.clone();
        let animation_worker = scope.spawn(move || {
            let mut input = HeldReader {
                cursor: Cursor::new(apng.to_vec()),
                entered: animation_entered_tx,
                release: animation_release_rx,
                reads: 0,
            };
            decode_animation(&mut input, &worker_limits, &worker_cancel)
        });
        animation_entered_rx
            .recv_timeout(ENTRY_TIMEOUT)
            .expect("APNG snapshot admitted");
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            (retained + apng_len, 1)
        );

        let (still_entered_tx, still_entered_rx) = mpsc::channel();
        let (still_release_tx, still_release_rx) = mpsc::channel();
        let worker_limits = decode_limits.clone();
        let still_worker = scope.spawn(move || {
            let mut input = HeldReader {
                cursor: Cursor::new(jpeg.to_vec()),
                entered: still_entered_tx,
                release: still_release_rx,
                reads: 0,
            };
            decode_image(&mut input, &worker_limits, &CancellationToken::new())
        });
        still_entered_rx
            .recv_timeout(ENTRY_TIMEOUT)
            .expect("JPEG snapshot admitted");
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            (retained + apng_len + jpeg_len, 2)
        );
        assert!(matches!(
            decode_animation(&mut Cursor::new(gif), &decode_limits, &token),
            Err(Error::BudgetExceeded(BudgetKind::DecodeConcurrency))
        ));
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            (retained + apng_len + jpeg_len, 2)
        );

        cancel.cancel();
        animation_release_tx.send(()).expect("APNG reader held");
        assert!(matches!(
            animation_worker.join().unwrap(),
            Err(Error::Cancelled)
        ));
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            (retained + jpeg_len, 1)
        );

        let mut malformed = png.to_vec();
        *malformed.last_mut().unwrap() ^= 1;
        assert!(matches!(
            decode_image(&mut Cursor::new(malformed), &decode_limits, &token),
            Err(Error::Malformed(_))
        ));
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            (retained + jpeg_len, 1)
        );
        assert_eq!(still.pixels(), still_pixels);
        assert_eq!(animation.frames()[0].image().pixels(), animation_pixels);

        still_release_tx.send(()).expect("JPEG reader held");
        let decoded_jpeg = still_worker.join().unwrap().expect("JPEG decode succeeds");
        assert_eq!((decoded_jpeg.width(), decoded_jpeg.height()), (2, 1));
        let jpeg_pixels = decoded_jpeg.pixels().to_vec();
        assert_eq!(resources.active_decodes(), 0);
        assert!(resources.cpu_bytes_in_use() > retained);
        drop(decoded_jpeg);
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            (retained, 0)
        );

        let recovered = decode_animation(&mut Cursor::new(apng), &decode_limits, &token).unwrap();
        assert_eq!(recovered.frames().len(), 1);
        assert_eq!(recovered.frames()[0].image().pixels(), [10, 20, 30, 255]);
        assert!(resources.cpu_bytes_in_use() > retained);
        drop(recovered);
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            (retained, 0)
        );
        let retried_jpeg = decode_image(&mut Cursor::new(jpeg), &decode_limits, &token).unwrap();
        assert_eq!(retried_jpeg.pixels(), jpeg_pixels);
        drop(retried_jpeg);
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            (retained, 0)
        );
        let retried_png = decode_image(&mut Cursor::new(png), &decode_limits, &token).unwrap();
        assert_eq!(retried_png.pixels(), still_pixels);
        drop(retried_png);
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            (retained, 0)
        );
        let retried_gif = decode_animation(&mut Cursor::new(gif), &decode_limits, &token).unwrap();
        assert_eq!(retried_gif.frames()[0].image().pixels(), animation_pixels);
        drop(retried_gif);
        assert_eq!(
            (resources.cpu_bytes_in_use(), resources.active_decodes()),
            (retained, 0)
        );
        assert_eq!(still.pixels(), still_pixels);
        assert_eq!(animation.frames()[0].image().pixels(), animation_pixels);
    });
    drop(still);
    assert_eq!(
        (resources.cpu_bytes_in_use(), resources.active_decodes()),
        (retained - still_pixels.len() as u64, 0)
    );
    drop(animation);
    assert_eq!(
        (resources.cpu_bytes_in_use(), resources.active_decodes()),
        baseline
    );
}

#[test]
fn overlapping_admissions_reclaim_cancelled_and_failed_reservations() {
    if is_helper_process() {
        run_concurrent_admission_scenario();
        run_retained_output_pressure_scenario();
        run_cross_format_admission_scenario();
    } else {
        run_isolated_admission_scenario();
    }
}
