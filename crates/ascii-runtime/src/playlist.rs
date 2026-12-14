//! Deterministic, bounded playlist selection over local entries.
//!
//! Shuffle is seeded (SplitMix64 + Fisher-Yates), so a seed reproduces the exact order. A new
//! shuffle cycle never starts with the entry that just played when more than one *valid* entry
//! exists. Missing or incompatible entries are skipped; each selection examines at most
//! `max_attempts` entries. When every entry is invalid the selector reports the retained scene
//! (or static fallback) and makes no further attempts until [`Playlist::library_changed`]: it
//! never loops and never imports or downloads anything, because it only asks a local
//! [`EntryResolver`] about already-validated entry ids.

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
    /// Creates a playlist. `max_attempts` bounds entries examined per selection (minimum 1).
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

    /// Returns whether the playlist stopped attempting because every examined entry was invalid.
    #[must_use]
    pub const fn is_exhausted(&self) -> bool {
        self.exhausted
    }

    /// Signals that the local library changed so selection may be attempted again.
    pub fn library_changed(&mut self) {
        self.exhausted = false;
    }

    fn reshuffle(&mut self, avoid_first: Option<usize>) {
        self.order = (0..self.entries.len()).collect();
        for i in (1..self.order.len()).rev() {
            let j = self.rng.below(i + 1);
            self.order.swap(i, j);
        }
        self.cursor = 0;
        if let Some(avoid) = avoid_first
            && self.order.len() > 1
            && self.order[0] == avoid
        {
            self.order.swap(0, 1);
        }
    }

    /// Selects the next entry, examining at most `max_attempts` entries.
    pub fn next(&mut self, resolver: &dyn EntryResolver) -> Selection {
        if self.entries.is_empty() || self.exhausted {
            return self.fallback();
        }
        let last_index = self
            .last_valid
            .as_ref()
            .and_then(|name| self.entries.iter().position(|entry| entry == name));
        let valid_count = self
            .entries
            .iter()
            .filter(|entry| resolver.status(entry) == EntryStatus::Valid)
            .count();
        for _ in 0..self.max_attempts {
            if self.cursor >= self.order.len() {
                self.reshuffle(last_index);
            }
            let index = self.order[self.cursor];
            self.cursor += 1;
            if resolver.status(&self.entries[index]) != EntryStatus::Valid {
                continue;
            }
            // Never repeat the entry that just played when another valid one exists.
            if valid_count > 1 && Some(index) == last_index {
                continue;
            }
            let name = self.entries[index].clone();
            self.last_valid = Some(name.clone());
            return Selection::Entry(name);
        }
        // Bound reached. If a single valid entry exists it may only be the current one.
        if valid_count == 1
            && let Some(name) = self.last_valid.clone()
            && resolver.status(&name) == EntryStatus::Valid
        {
            return Selection::Entry(name);
        }
        if valid_count == 0 {
            self.exhausted = true;
        }
        self.fallback()
    }

    fn fallback(&self) -> Selection {
        self.last_valid
            .clone()
            .map_or(Selection::StaticFallback, Selection::RetainLast)
    }
}
