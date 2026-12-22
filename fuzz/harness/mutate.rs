//! Deterministic in-process mutation sweeps (SDK-012).
//!
//! libFuzzer needs a nightly toolchain with sanitizer support. The same oracles therefore also
//! run under `cargo test` on stable: every seed unmodified, then a fixed budget of stacked
//! mutations (bit flips, byte edits, truncation, range deletion and duplication, splicing two
//! seeds, numeric extremes, and grammar-aware insertion of tokens from a per-target dictionary,
//! including deep repetition of openers such as `calc(` or `{`). The random stream is SplitMix64
//! from a fixed seed, so a sweep is the same on every machine and a failure reproduces exactly.
//!
//! When an oracle panics, the input is minimised (chunk removal while it still panics) and the
//! sweep fails with the minimised input escaped as a Rust string literal, ready to be pasted into
//! a regression test. This file is shared by the fuzz targets and the stable sweeps via
//! `#[path]`; it depends only on `std`.

#![allow(dead_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};

/// SplitMix64: tiny, seedable and identical on every platform.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform-enough value in `0..n` (0 when `n` is 0).
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }

    pub fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }
}

/// Bytes that often matter to a parser.
const INTERESTING_BYTES: [u8; 24] = [
    0x00, 0x01, 0x7f, 0x80, 0xbf, 0xc0, 0xe2, 0xef, 0xf0, 0xff, b'{', b'}', b'(', b')', b'[', b']',
    b'"', b'\'', b'\\', b'/', b'*', b';', b':', b'\n',
];

/// Numbers at and around the edges of every numeric type the front ends parse.
const INTERESTING_NUMBERS: [&str; 22] = [
    "0",
    "-0",
    "1",
    "-1",
    "0.5",
    "65535",
    "65536",
    "32767.99999",
    "32768",
    "-32768",
    "2147483647",
    "2147483648",
    "-2147483649",
    "4294967296",
    "9007199254740993",
    "1e308",
    "1e309",
    "-1e-400",
    "1e-7",
    "0x7fffffff",
    "123456789012345678901234567890",
    "NaN",
];

/// Most bytes one mutated input may grow to.
pub const DEFAULT_MAX_LEN: usize = 64 * 1024;

/// One mutated copy of `input`: one to eight stacked mutations.
#[must_use]
pub fn mutate(
    input: &[u8],
    seeds: &[Vec<u8>],
    dict: &[&str],
    rng: &mut Rng,
    max_len: usize,
) -> Vec<u8> {
    let mut data = input.to_vec();
    let rounds = 1 + rng.below(8);
    for _ in 0..rounds {
        mutate_once(&mut data, seeds, dict, rng);
        if data.len() > max_len {
            data.truncate(max_len);
        }
    }
    data
}

fn mutate_once(data: &mut Vec<u8>, seeds: &[Vec<u8>], dict: &[&str], rng: &mut Rng) {
    let len = data.len();
    match rng.below(13) {
        // Bit flip.
        0 if len > 0 => {
            let at = rng.below(len);
            data[at] ^= 1 << rng.below(8);
        }
        // Interesting byte.
        1 if len > 0 => {
            let at = rng.below(len);
            data[at] = INTERESTING_BYTES[rng.below(INTERESTING_BYTES.len())];
        }
        // Random byte inserted.
        2 => {
            let at = rng.below(len + 1);
            data.insert(at, rng.next_u64() as u8);
        }
        // Truncation.
        3 if len > 0 => data.truncate(rng.below(len)),
        // Range deletion.
        4 if len > 1 => {
            let start = rng.below(len);
            let end = (start + 1 + rng.below(len - start).min(64)).min(len);
            data.drain(start..end);
        }
        // Range duplication (grows nesting and repeated declarations).
        5 if len > 1 => {
            let start = rng.below(len);
            let end = (start + 1 + rng.below(len - start).min(256)).min(len);
            let chunk = data[start..end].to_vec();
            let at = rng.below(len + 1);
            data.splice(at..at, chunk);
        }
        // Splice: a prefix of this input and a suffix of another seed.
        6 if !seeds.is_empty() => {
            let other = &seeds[rng.below(seeds.len())];
            let cut = rng.below(len + 1);
            let from = rng.below(other.len() + 1);
            data.truncate(cut);
            data.extend_from_slice(&other[from..]);
        }
        // Dictionary token inserted.
        7 | 8 if !dict.is_empty() => {
            let token = dict[rng.below(dict.len())].as_bytes();
            let at = boundary(data, rng);
            data.splice(at..at, token.iter().copied());
        }
        // Dictionary token repeated (deep nesting, long lists).
        9 if !dict.is_empty() => {
            let token = dict[rng.below(dict.len())].as_bytes();
            let times = [2, 8, 33, 65, 257, 1025][rng.below(6)];
            let at = boundary(data, rng);
            let repeated: Vec<u8> = token
                .iter()
                .copied()
                .cycle()
                .take(token.len() * times)
                .collect();
            data.splice(at..at, repeated);
        }
        // Number replaced by an extreme.
        10 => replace_number(data, rng),
        // Dictionary token overwrites an existing token.
        11 if !dict.is_empty() && len > 0 => {
            let token = dict[rng.below(dict.len())].as_bytes();
            let at = boundary(data, rng);
            let end = token_end(data, at);
            data.splice(at..end, token.iter().copied());
        }
        // Swap two ranges.
        12 if len > 3 => {
            let a = rng.below(len / 2);
            let b = len / 2 + rng.below(len - len / 2);
            let width = (1 + rng.below(32)).min(b - a).min(len - b);
            for i in 0..width {
                data.swap(a + i, b + i);
            }
        }
        _ => {
            let at = rng.below(len + 1);
            data.insert(at, INTERESTING_BYTES[rng.below(INTERESTING_BYTES.len())]);
        }
    }
}

/// A position at a token boundary (after whitespace or punctuation) when one exists, so
/// inserted tokens land where the grammar expects a new token.
fn boundary(data: &[u8], rng: &mut Rng) -> usize {
    if data.is_empty() {
        return 0;
    }
    let start = rng.below(data.len() + 1);
    (start..data.len())
        .find(|&i| !data[i].is_ascii_alphanumeric() && data[i] != b'_' && data[i] != b'-')
        .map_or(data.len(), |i| i + 1)
}

fn token_end(data: &[u8], at: usize) -> usize {
    (at..data.len())
        .find(|&i| !data[i].is_ascii_alphanumeric() && data[i] != b'_' && data[i] != b'-')
        .unwrap_or(data.len())
}

fn replace_number(data: &mut Vec<u8>, rng: &mut Rng) {
    let starts: Vec<usize> = (0..data.len())
        .filter(|&i| data[i].is_ascii_digit() && (i == 0 || !data[i - 1].is_ascii_digit()))
        .collect();
    let number = INTERESTING_NUMBERS[rng.below(INTERESTING_NUMBERS.len())].as_bytes();
    if starts.is_empty() {
        let at = boundary(data, rng);
        data.splice(at..at, number.iter().copied());
        return;
    }
    let start = starts[rng.below(starts.len())];
    let end = (start..data.len())
        .find(|&i| !(data[i].is_ascii_digit() || data[i] == b'.'))
        .unwrap_or(data.len());
    data.splice(start..end, number.iter().copied());
}

/// A structure-aware mutator: a new input derived from `input`, or `None` when it does not
/// apply (the byte mutator is used instead).
pub type Structural<'a> = &'a dyn Fn(&[u8], &[Vec<u8>], &mut Rng) -> Option<Vec<u8>>;

/// Pool admission predicate (see [`Sweep::keep`]).
pub type Keep<'a> = &'a dyn Fn(&[u8]) -> bool;

/// Configuration of one sweep.
pub struct Sweep<'a> {
    pub name: &'a str,
    pub seeds: Vec<Vec<u8>>,
    pub dict: &'a [&'a str],
    /// Mutated inputs run after the unmodified seeds.
    pub iterations: usize,
    pub rng_seed: u64,
    pub max_len: usize,
    /// Optional structure-aware mutator, used for half of the mutations.
    pub structural: Option<Structural<'a>>,
    /// Which inputs join the mutation pool. Admitting only inputs that get past the parser
    /// (for example, documents the validator accepts) keeps later mutations deep in the
    /// pipeline instead of drifting into inputs the first stage rejects. `None` admits all.
    pub keep: Option<Keep<'a>>,
}

impl<'a> Sweep<'a> {
    /// A byte-level sweep with no structural mutator that admits every input to the pool.
    #[must_use]
    pub fn new(name: &'a str, seeds: Vec<Vec<u8>>, dict: &'a [&'a str], iterations: usize) -> Self {
        let mut rng_seed = 0xcbf2_9ce4_8422_2325_u64;
        for &byte in name.as_bytes() {
            rng_seed = (rng_seed ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
        rng_seed ^= campaign_seed();
        Self {
            name,
            seeds,
            dict,
            iterations,
            rng_seed,
            max_len: DEFAULT_MAX_LEN,
            structural: None,
            keep: None,
        }
    }
}

/// What a sweep executed.
#[derive(Clone, Copy, Debug, Default)]
pub struct SweepStats {
    pub executions: usize,
    pub seeds: usize,
    /// Mutated inputs admitted to the pool by `keep` (all of them when `keep` is `None`).
    pub kept: usize,
    /// Longest single execution of the oracle, and the length of that input: the evidence
    /// that no input drives a front end into super-linear work.
    pub slowest: std::time::Duration,
    pub slowest_len: usize,
    /// FNV-1a hash of the slowest input; with `ASCIIWALL_FUZZ_SHOW_SLOWEST` set the input
    /// itself is printed.
    pub slowest_hash: u64,
}

/// Generous wall-clock bound on one oracle execution in a sweep (debug builds included). A
/// front end that goes super-linear on some input blows through it long before a real hang.
pub const SLOWEST_EXECUTION_BOUND: std::time::Duration = std::time::Duration::from_secs(10);

impl SweepStats {
    /// Prints the statistics and fails a sweep whose slowest execution exceeds
    /// [`SLOWEST_EXECUTION_BOUND`].
    pub fn report(&self, name: &str) {
        println!(
            "{name} executions={} seeds={} kept={} slowest={:?} ({} bytes, fnv1a {:016x})",
            self.executions,
            self.seeds,
            self.kept,
            self.slowest,
            self.slowest_len,
            self.slowest_hash
        );
        assert!(
            self.slowest <= SLOWEST_EXECUTION_BOUND,
            "{name}: one execution took {:?} (set ASCIIWALL_FUZZ_SHOW_SLOWEST to print the input)",
            self.slowest
        );
    }

    fn time(&mut self, input: &[u8], check: &dyn Fn(&[u8]), name: &str) {
        let start = std::time::Instant::now();
        guarded(name, input, check);
        let elapsed = start.elapsed();
        if elapsed > self.slowest {
            self.slowest = elapsed;
            self.slowest_len = input.len();
            let mut hash = 0xcbf2_9ce4_8422_2325_u64;
            for &byte in input {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
            self.slowest_hash = hash;
            if std::env::var_os("ASCIIWALL_FUZZ_SHOW_SLOWEST").is_some() {
                eprintln!("{name}: slowest so far {elapsed:?}: {}", escape(input));
            }
        }
        self.executions += 1;
    }
}

/// Runs `check` on every seed and on `iterations` mutated inputs. Mutations stack on inputs
/// from a small evolving pool, so later inputs drift further from the seeds.
///
/// # Panics
/// When `check` panics: the input is minimised and reported as an escaped literal.
pub fn run(sweep: &Sweep<'_>, check: &dyn Fn(&[u8])) -> SweepStats {
    let mut stats = SweepStats {
        seeds: sweep.seeds.len(),
        ..SweepStats::default()
    };
    // Warm-up: the first execution pays one-time initialisation (schema compilation, lazy
    // tables), which would otherwise mask the slowest real input.
    if let Some(first) = sweep.seeds.first() {
        guarded(sweep.name, first, check);
    }
    for seed in &sweep.seeds {
        stats.time(seed, check, sweep.name);
    }
    let mut rng = Rng::new(sweep.rng_seed);
    let mut pool: Vec<Vec<u8>> = sweep.seeds.clone();
    if pool.is_empty() {
        pool.push(Vec::new());
    }
    for _ in 0..sweep.iterations {
        let base = if !sweep.seeds.is_empty() && rng.chance(4) {
            sweep.seeds[rng.below(sweep.seeds.len())].clone()
        } else {
            pool[rng.below(pool.len())].clone()
        };
        let structural = match sweep.structural {
            Some(structural) if rng.chance(2) => structural(&base, &sweep.seeds, &mut rng),
            _ => None,
        };
        let mut input = structural
            .unwrap_or_else(|| mutate(&base, &sweep.seeds, sweep.dict, &mut rng, sweep.max_len));
        input.truncate(sweep.max_len);
        stats.time(&input, check, sweep.name);
        if sweep.keep.is_none_or(|keep| keep(&input)) {
            stats.kept += 1;
            // Keep a bounded pool: replace a random member so the pool keeps evolving.
            if pool.len() < 64 {
                pool.push(input);
            } else {
                let slot = rng.below(pool.len());
                pool[slot] = input;
            }
        }
    }
    stats
}

/// Runs `check(input)`, and on a panic minimises the input and fails with a reproducer.
pub fn guarded(name: &str, input: &[u8], check: &dyn Fn(&[u8])) {
    if panics(input, check) {
        let minimal = minimize(input, check);
        panic!(
            "{name}: oracle failed; minimised reproducer ({} of {} bytes):\n{}",
            minimal.len(),
            input.len(),
            escape(&minimal)
        );
    }
}

fn panics(input: &[u8], check: &dyn Fn(&[u8])) -> bool {
    catch_unwind(AssertUnwindSafe(|| check(input))).is_err()
}

/// Greedy chunk removal (a bounded ddmin): the smallest input found that still panics.
#[must_use]
pub fn minimize(input: &[u8], check: &dyn Fn(&[u8])) -> Vec<u8> {
    // Silence the panic hook while probing so the log shows one report, not hundreds.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let mut current = input.to_vec();
    let mut chunk = current.len().div_ceil(2).max(1);
    let mut attempts = 0usize;
    while chunk >= 1 && attempts < 4_000 {
        let mut removed = false;
        let mut start = 0;
        while start < current.len() && attempts < 4_000 {
            let end = (start + chunk).min(current.len());
            let mut candidate = current[..start].to_vec();
            candidate.extend_from_slice(&current[end..]);
            attempts += 1;
            if panics(&candidate, check) {
                current = candidate;
                removed = true;
            } else {
                start += chunk;
            }
        }
        if !removed {
            if chunk == 1 {
                break;
            }
            chunk = chunk.div_ceil(2);
        }
    }
    std::panic::set_hook(hook);
    current
}

/// `input` as a Rust byte-string literal.
#[must_use]
pub fn escape(input: &[u8]) -> String {
    let mut out = String::from("b\"");
    for &byte in input {
        match byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(byte as char),
            _ => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
    out.push('"');
    out
}

/// Iterations of a sweep: `default`, or `ASCIIWALL_FUZZ_ITERATIONS` for a longer local run.
#[must_use]
pub fn iterations(default: usize) -> usize {
    std::env::var("ASCIIWALL_FUZZ_ITERATIONS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// `ASCIIWALL_FUZZ_SEED`, mixed into every sweep's RNG seed for a different local campaign
/// (0, the committed stream, when unset).
#[must_use]
pub fn campaign_seed() -> u64 {
    std::env::var("ASCIIWALL_FUZZ_SEED")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

/// Splits a pipeline input into the script and the optional stylesheet at the first NUL byte.
#[must_use]
pub fn split_pipeline(input: &[u8]) -> (&[u8], Option<&[u8]>) {
    match input.iter().position(|&byte| byte == 0) {
        Some(at) => (&input[..at], Some(&input[at + 1..])),
        None => (input, None),
    }
}

/// Joins a script and stylesheet into one pipeline input (see [`split_pipeline`]).
#[must_use]
pub fn join_pipeline(script: &[u8], stylesheet: Option<&[u8]>) -> Vec<u8> {
    let mut out = script.to_vec();
    if let Some(css) = stylesheet {
        out.push(0);
        out.extend_from_slice(css);
    }
    out
}
