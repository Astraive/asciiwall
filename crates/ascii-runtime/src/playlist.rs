//! Deterministic, bounded playlist selection over local entries.
//!
//! Shuffle is seeded (SplitMix64 + Fisher-Yates), so a seed reproduces the exact order. A new
//! shuffle cycle never starts with the entry that just played when more than one *valid* entry
//! exists. Missing or incompatible entries are skipped; each selection examines at most
//! `max_attempts` shuffled candidates. If none can replace the current scene, one local scan
//! distinguishes a single playable scene from exhaustion. When every entry is invalid the
//! selector retains the last scene (or uses static fallback) and makes no further attempts until
//! [`Playlist::library_changed`]. The resolver never imports or downloads anything.

/// Local availability of one playlist entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryStatus {
    /// The entry exists locally and is compatible.
    Valid,
    /// The entry is missing.
    Missing,
    /// The entry exists but is incompatible with this host.
    Incompatible,
}

/// Checks local entries; implementations must not import, download, or authorize network use.
pub trait EntryResolver {
    /// Returns the current local status of `entry`.
    fn status(&self, entry: &str) -> EntryStatus;
}

/// Result of asking a playlist for the next scene.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Selection {
    /// Play this entry.
    Entry(String),
    /// No valid entry; keep showing the last valid scene.
    RetainLast(String),
    /// No valid entry and nothing was shown before; use the static fallback.
    StaticFallback,
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        // Modulo bias is negligible for playlist-sized bounds and keeps results portable.
        (self.next() % bound as u64) as usize
    }
}

/// A seeded shuffling playlist with a bounded skip count.
pub struct Playlist {
    entries: Vec<String>,
    order: Vec<usize>,
    cursor: usize,
    rng: SplitMix64,
    max_attempts: usize,
    last_valid: Option<String>,
    exhausted: bool,
}

impl Playlist {
    /// Creates a playlist. `max_attempts` bounds the shuffled candidate attempts (minimum 1).
    #[must_use]
    pub fn new(entries: Vec<String>, seed: u64, max_attempts: usize) -> Self {
        Self {
            order: Vec::new(),
            cursor: 0,
            rng: SplitMix64(seed),
            max_attempts: max_attempts.max(1),
            last_valid: None,
            exhausted: false,
            entries,
        }
    }

    /// Returns the last entry successfully selected.
    #[must_use]
    pub fn last_valid(&self) -> Option<&str> {
        self.last_valid.as_deref()
    }

    /// Returns whether all entries were unavailable at the last failed selection.
    #[must_use]
    pub const fn is_exhausted(&self) -> bool {
        self.exhausted
    }

    /// Signals that the local library changed so selection may be attempted again.
    pub fn library_changed(&mut self) {
        self.exhausted = false;
    }

    fn reshuffle(&mut self) {
        self.order.clear();
        self.order.extend(0..self.entries.len());
        for i in (1..self.order.len()).rev() {
            let j = self.rng.below(i + 1);
            self.order.swap(i, j);
        }
        self.cursor = 0;
        if let Some(last) = self.last_valid.as_deref()
            && self.entries[self.order[0]] == last
            && let Some(other) = self
                .order
                .iter()
                .position(|&index| self.entries[index] != last)
        {
            self.order.swap(0, other);
        }
    }

    /// Tries at most `max_attempts` shuffled candidates, then checks local availability
    /// if necessary to distinguish retaining, repeating the only playable scene, and exhaustion.
    pub fn next(&mut self, resolver: &dyn EntryResolver) -> Selection {
        if self.entries.is_empty() || self.exhausted {
            return self.fallback();
        }
        for _ in 0..self.max_attempts {
            if self.cursor >= self.order.len() {
                self.reshuffle();
            }
            let name = &self.entries[self.order[self.cursor]];
            self.cursor += 1;
            if Some(name.as_str()) == self.last_valid.as_deref()
                || resolver.status(name) != EntryStatus::Valid
            {
                continue;
            }
            self.last_valid = Some(name.clone());
            return Selection::Entry(name.clone());
        }
        // Only inspect the rest of the library on a miss. Repeating the current
        // scene is valid only if there is no *different* playable scene.
        if self.entries.iter().any(|name| {
            Some(name.as_str()) != self.last_valid.as_deref()
                && resolver.status(name) == EntryStatus::Valid
        }) {
            return self.fallback();
        }
        if let Some(current) = &self.last_valid
            && resolver.status(current) == EntryStatus::Valid
        {
            return Selection::Entry(current.clone());
        }
        self.exhausted = true;
        self.fallback()
    }

    fn fallback(&self) -> Selection {
        self.last_valid
            .clone()
            .map_or(Selection::StaticFallback, Selection::RetainLast)
    }
}
