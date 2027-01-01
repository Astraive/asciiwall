//! Controller state the settings app reads (APP-001): coalesced notifications, the scene
//! catalogue, the low-rate live-frame mirror and the playlist hook.
//!
//! Everything here is portable, bounded and owned by [`crate::commands::CommandState`]:
//!
//! * **Notifications.** Five topics (`status`, `displays`, `assignment`, `settings`,
//!   `library`). The owner records the newest payload of a topic; a topic is published at most
//!   once per [`COALESCE_WINDOW`], so a storm of changes reaches a subscriber as one message per
//!   topic per 250 ms carrying the latest payload. A subscriber passes the cursor it last saw and
//!   receives only topics published after it. The transport serves one authenticated client at a
//!   time, so a subscription is a cursor read on that connection, never a held-open stream that
//!   would lock the CLI out.
//! * **Scene catalogue.** Built-in and installed scenes with ids, titles and the interaction
//!   features they implement, served in pages of at most [`MAX_SCENES_PAGE`].
//! * **Snapshots.** The owner publishes a display's last *presented* frame, downsampled to at
//!   most [`MAX_SNAPSHOT_COLUMNS`] x [`MAX_SNAPSHOT_ROWS`] cells, and only while a client asked
//!   for one recently. Reads never render a frame. Each client session may read at most
//!   [`MAX_SNAPSHOTS_PER_SECOND`] per second.
//! * **Playlist hook.** Whether a playlist is active and whether a client asked for the next
//!   entry. The playlist runtime itself belongs to APP-006.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Minimum time between two publications of one topic.
pub const COALESCE_WINDOW: Duration = Duration::from_millis(250);
/// Most topics one subscription names.
pub const MAX_SUBSCRIBED_TOPICS: usize = 4;
/// Most scene entries in one `scenes.list` page.
pub const MAX_SCENES_PAGE: usize = 512;
/// Most scenes the catalogue holds.
pub const MAX_SCENES: usize = 4096;
/// Largest snapshot grid a client may ask for.
pub const MAX_SNAPSHOT_COLUMNS: u16 = 240;
pub const MAX_SNAPSHOT_ROWS: u16 = 80;
/// Snapshot reads one client session may make per second.
pub const MAX_SNAPSHOTS_PER_SECOND: u8 = 4;
/// How long after the last snapshot read the owner keeps mirroring presented frames.
pub const SNAPSHOT_DEMAND: Duration = Duration::from_secs(3);
/// Most client sessions the snapshot rate limiter tracks.
const MAX_RATE_CLIENTS: usize = 32;
const MAX_TITLE_BYTES: usize = 128;
const MAX_FEATURES: usize = 8;

/// A notification topic.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Topic {
    Status,
    Displays,
    Assignment,
    Settings,
    Library,
}

impl Topic {
    pub const ALL: [Self; 5] = [
        Self::Status,
        Self::Displays,
        Self::Assignment,
        Self::Settings,
        Self::Library,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Displays => "displays",
            Self::Assignment => "assignment",
            Self::Settings => "settings",
            Self::Library => "library",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|topic| topic.name() == name)
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// One scene the controller can apply.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SceneEntry {
    pub package_id: String,
    pub title: String,
    /// Interaction features the scene implements, for example `pointer:repel`.
    pub features: Vec<String>,
}

/// One display's last presented frame, already bounded to the snapshot maximum.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CellSnapshot {
    pub columns: u16,
    pub rows: u16,
    /// One character per cell, row-major.
    pub glyphs: Vec<char>,
    /// sRGB foreground and background per cell.
    pub fg: Vec<[u8; 3]>,
    pub bg: Vec<[u8; 3]>,
    pub frame_id: u64,
    /// The display was visible when the frame was presented.
    pub visible: bool,
}

impl CellSnapshot {
    /// Builds a snapshot from a full grid, sampling at most the snapshot maximum. `cell`
    /// returns `(character, fg, bg)` for a source column and row.
    pub fn sample(
        columns: u32,
        rows: u32,
        frame_id: u64,
        visible: bool,
        cell: impl Fn(u32, u32) -> (char, [u8; 3], [u8; 3]),
    ) -> Option<Self> {
        let out_columns = u16::try_from(columns.min(u32::from(MAX_SNAPSHOT_COLUMNS))).ok()?;
        let out_rows = u16::try_from(rows.min(u32::from(MAX_SNAPSHOT_ROWS))).ok()?;
        if out_columns == 0 || out_rows == 0 {
            return None;
        }
        let count = usize::from(out_columns) * usize::from(out_rows);
        let mut snapshot = Self {
            columns: out_columns,
            rows: out_rows,
            glyphs: Vec::with_capacity(count),
            fg: Vec::with_capacity(count),
            bg: Vec::with_capacity(count),
            frame_id,
            visible,
        };
        for row in 0..u32::from(out_rows) {
            let source_row = row * rows / u32::from(out_rows);
            for column in 0..u32::from(out_columns) {
                let source_column = column * columns / u32::from(out_columns);
                let (glyph, fg, bg) = cell(source_column, source_row);
                snapshot.glyphs.push(glyph);
                snapshot.fg.push(fg);
                snapshot.bg.push(bg);
            }
        }
        Some(snapshot)
    }

    /// The JSON answer for a client asking for at most `max_columns` x `max_rows` cells.
    #[must_use]
    pub fn to_json(&self, display_id: &str, max_columns: u16, max_rows: u16) -> Value {
        let columns = self.columns.min(max_columns.max(1));
        let rows = self.rows.min(max_rows.max(1));
        let mut glyphs = String::with_capacity(usize::from(columns) * usize::from(rows));
        let mut fg = String::with_capacity(usize::from(columns) * usize::from(rows) * 6);
        let mut bg = String::with_capacity(fg.capacity());
        for row in 0..rows {
            let source_row = usize::from(row) * usize::from(self.rows) / usize::from(rows);
            for column in 0..columns {
                let source_column =
                    usize::from(column) * usize::from(self.columns) / usize::from(columns);
                let index = source_row * usize::from(self.columns) + source_column;
                glyphs.push(self.glyphs[index]);
                push_hex(&mut fg, self.fg[index]);
                push_hex(&mut bg, self.bg[index]);
            }
        }
        json!({
            "display_id": display_id,
            "cols": columns,
            "rows": rows,
            "glyphs": glyphs,
            "fg": fg,
            "bg": bg,
            "frame_id": self.frame_id,
            "visible": self.visible,
        })
    }
}

fn push_hex(out: &mut String, rgb: [u8; 3]) {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    for byte in rgb {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
}

#[derive(Clone, Debug, Default)]
struct TopicSlot {
    /// Cursor value of the last publication (0: never published).
    sequence: u64,
    published: Option<Value>,
    published_at: Option<Instant>,
    /// Newer payload waiting for the coalescing window.
    pending: Option<Value>,
}

/// Why a snapshot read was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotRefusal {
    /// The client exceeded [`MAX_SNAPSHOTS_PER_SECOND`].
    RateLimited,
}

/// Owner-published state for the settings app.
#[derive(Debug, Default)]
pub struct AppFeed {
    sequence: u64,
    topics: [TopicSlot; 5],
    scenes: Vec<SceneEntry>,
    snapshots: BTreeMap<String, CellSnapshot>,
    last_snapshot_read: Option<Instant>,
    snapshot_clients: VecDeque<(String, Instant, u8)>,
    playlist_active: bool,
    next_requested: bool,
}

impl AppFeed {
    /// Records the newest payload of `topic`. It is published at once unless the topic was
    /// published less than [`COALESCE_WINDOW`] ago; then it replaces any pending payload and is
    /// published by the first [`Self::flush`] after the window.
    pub fn notify(&mut self, topic: Topic, payload: Value, now: Instant) {
        let slot = &mut self.topics[topic.index()];
        let due = slot
            .published_at
            .is_none_or(|at| now.saturating_duration_since(at) >= COALESCE_WINDOW);
        if due {
            self.sequence += 1;
            slot.sequence = self.sequence;
            slot.published = Some(payload);
            slot.published_at = Some(now);
            slot.pending = None;
        } else {
            slot.pending = Some(payload);
        }
    }

    /// Publishes pending payloads whose coalescing window has passed. Returns whether any was.
    pub fn flush(&mut self, now: Instant) -> bool {
        let mut published = false;
        for slot in &mut self.topics {
            if slot.pending.is_some()
                && slot
                    .published_at
                    .is_none_or(|at| now.saturating_duration_since(at) >= COALESCE_WINDOW)
            {
                self.sequence += 1;
                slot.sequence = self.sequence;
                slot.published = slot.pending.take();
                slot.published_at = Some(now);
                published = true;
            }
        }
        published
    }

    /// Whether a payload waits for its coalescing window.
    #[must_use]
    pub fn has_pending(&self) -> bool {
        self.topics.iter().any(|slot| slot.pending.is_some())
    }

    /// The subscription answer: every named topic published after `since`, newest payload only.
    #[must_use]
    pub fn subscription(&self, topics: &[Topic], since: u64) -> Value {
        let notifications: Vec<Value> = topics
            .iter()
            .filter_map(|topic| {
                let slot = &self.topics[topic.index()];
                (slot.sequence > since).then(|| {
                    json!({
                        "topic": topic.name(),
                        "sequence": slot.sequence,
                        "payload": slot.published.clone().unwrap_or(Value::Null),
                    })
                })
            })
            .collect();
        json!({ "cursor": self.sequence, "notifications": notifications })
    }

    /// Replaces the scene catalogue; entries beyond [`MAX_SCENES`] are dropped and titles and
    /// feature lists are bounded.
    pub fn publish_scenes(&mut self, mut scenes: Vec<SceneEntry>) {
        scenes.truncate(MAX_SCENES);
        for scene in &mut scenes {
            truncate_utf8(&mut scene.title, MAX_TITLE_BYTES);
            scene.features.truncate(MAX_FEATURES);
            for feature in &mut scene.features {
                truncate_utf8(feature, MAX_TITLE_BYTES);
            }
        }
        self.scenes = scenes;
    }

    /// One page of the catalogue starting at `offset`.
    #[must_use]
    pub fn scenes_page(&self, offset: u32) -> Value {
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.scenes.len());
        let end = start.saturating_add(MAX_SCENES_PAGE).min(self.scenes.len());
        let entries: Vec<Value> = self.scenes[start..end]
            .iter()
            .map(|scene| {
                json!({
                    "package_id": scene.package_id,
                    "title": scene.title,
                    "features": scene.features,
                })
            })
            .collect();
        json!({
            "total": self.scenes.len(),
            "offset": start,
            "next_offset": (end < self.scenes.len()).then_some(end),
            "scenes": entries,
        })
    }

    /// Whether a client read a snapshot recently enough that the owner should mirror frames.
    #[must_use]
    pub fn snapshot_wanted(&self, now: Instant) -> bool {
        self.last_snapshot_read
            .is_some_and(|at| now.saturating_duration_since(at) < SNAPSHOT_DEMAND)
    }

    /// Records the last presented frame of `display_id`.
    pub fn publish_snapshot(&mut self, display_id: &str, snapshot: CellSnapshot) {
        self.snapshots.insert(display_id.to_owned(), snapshot);
    }

    /// Whether a snapshot exists for `display_id`.
    #[must_use]
    pub fn has_snapshot(&self, display_id: &str) -> bool {
        self.snapshots.contains_key(display_id)
    }

    /// Drops every mirrored frame once no client wants them (APP-001 idle cost).
    pub fn release_snapshots(&mut self, now: Instant) {
        if !self.snapshot_wanted(now) {
            self.snapshots.clear();
        }
    }

    /// Answers a snapshot read for one client session, applying the per-client rate bound.
    /// `Ok(None)` means no frame was presented on that display yet.
    pub fn read_snapshot(
        &mut self,
        session: &str,
        display_id: &str,
        max_columns: u16,
        max_rows: u16,
        now: Instant,
    ) -> Result<Option<Value>, SnapshotRefusal> {
        let window = Duration::from_secs(1);
        match self
            .snapshot_clients
            .iter_mut()
            .find(|(client, _, _)| client == session)
        {
            Some((_, started, count)) => {
                if now.saturating_duration_since(*started) >= window {
                    *started = now;
                    *count = 0;
                }
                if *count >= MAX_SNAPSHOTS_PER_SECOND {
                    return Err(SnapshotRefusal::RateLimited);
                }
                *count += 1;
            }
            None => {
                if self.snapshot_clients.len() >= MAX_RATE_CLIENTS {
                    self.snapshot_clients.pop_front();
                }
                self.snapshot_clients
                    .push_back((session.to_owned(), now, 1));
            }
        }
        self.last_snapshot_read = Some(now);
        Ok(self
            .snapshots
            .get(display_id)
            .map(|snapshot| snapshot.to_json(display_id, max_columns, max_rows)))
    }

    /// Sets whether a playlist is active (the playlist runtime, APP-006, owns this).
    pub fn set_playlist_active(&mut self, active: bool) {
        self.playlist_active = active;
        if !active {
            self.next_requested = false;
        }
    }

    #[must_use]
    pub const fn playlist_active(&self) -> bool {
        self.playlist_active
    }

    /// A client asked for the next playlist entry. Refused while no playlist is active.
    pub fn request_next(&mut self) -> bool {
        if self.playlist_active {
            self.next_requested = true;
        }
        self.playlist_active
    }

    /// Takes a pending next request for the playlist runtime.
    pub fn take_next(&mut self) -> bool {
        std::mem::take(&mut self.next_requested)
    }
}

fn truncate_utf8(text: &mut String, max: usize) {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_storm_coalesces_to_one_message_per_topic_per_window() {
        let mut feed = AppFeed::default();
        let start = Instant::now();
        // 1,000 assignment changes within 100 ms, plus one settings change.
        for index in 0..1000_u64 {
            feed.notify(
                Topic::Assignment,
                json!({ "revision": index }),
                start + Duration::from_micros(index * 100),
            );
        }
        feed.notify(Topic::Settings, json!({ "revision": 7 }), start);
        let first = feed.subscription(&[Topic::Assignment, Topic::Settings], 0);
        let notifications = first["notifications"].as_array().unwrap();
        assert_eq!(notifications.len(), 2, "{first}");
        assert_eq!(notifications[0]["payload"]["revision"], 0);
        assert!(feed.has_pending());
        // Inside the window nothing more is published.
        assert!(!feed.flush(start + Duration::from_millis(200)));
        let cursor = first["cursor"].as_u64().unwrap();
        let quiet = feed.subscription(&[Topic::Assignment], cursor);
        assert!(quiet["notifications"].as_array().unwrap().is_empty());
        // After the window the newest payload is published, once.
        assert!(feed.flush(start + COALESCE_WINDOW));
        let second = feed.subscription(&[Topic::Assignment], cursor);
        let notifications = second["notifications"].as_array().unwrap();
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0]["payload"]["revision"], 999);
        assert!(!feed.has_pending());
        // A subscriber that is up to date sees nothing for the other topics.
        let cursor = second["cursor"].as_u64().unwrap();
        let none = feed.subscription(&Topic::ALL[..4], cursor);
        assert!(none["notifications"].as_array().unwrap().is_empty());
    }

    #[test]
    fn topics_parse_by_name_only() {
        for topic in Topic::ALL {
            assert_eq!(Topic::parse(topic.name()), Some(topic));
        }
        assert_eq!(Topic::parse("Status"), None);
        assert_eq!(Topic::parse("frames"), None);
    }

    #[test]
    fn scenes_are_paged_and_bounded() {
        let mut feed = AppFeed::default();
        feed.publish_scenes(
            (0..1300)
                .map(|index| SceneEntry {
                    package_id: format!("scene.s{index}"),
                    title: "x".repeat(400),
                    features: vec!["pointer:repel".into(); 20],
                })
                .collect(),
        );
        let first = feed.scenes_page(0);
        assert_eq!(first["total"], 1300);
        assert_eq!(first["scenes"].as_array().unwrap().len(), MAX_SCENES_PAGE);
        assert_eq!(first["next_offset"], 512);
        assert_eq!(
            first["scenes"][0]["title"].as_str().unwrap().len(),
            MAX_TITLE_BYTES
        );
        assert_eq!(
            first["scenes"][0]["features"].as_array().unwrap().len(),
            MAX_FEATURES
        );
        let last = feed.scenes_page(1024);
        assert_eq!(last["scenes"].as_array().unwrap().len(), 276);
        assert!(last["next_offset"].is_null());
        let past = feed.scenes_page(u32::MAX);
        assert!(past["scenes"].as_array().unwrap().is_empty());
    }

    fn grid(columns: u32, rows: u32) -> CellSnapshot {
        CellSnapshot::sample(columns, rows, 9, true, |column, row| {
            (
                if (column + row) % 2 == 0 { '#' } else { '.' },
                [255, 181, 71],
                [12, 12, 12],
            )
        })
        .unwrap()
    }

    #[test]
    fn snapshots_are_bounded_downsampled_and_rate_limited_per_client() {
        let big = grid(480, 270);
        assert_eq!(
            (big.columns, big.rows),
            (MAX_SNAPSHOT_COLUMNS, MAX_SNAPSHOT_ROWS)
        );
        assert!(CellSnapshot::sample(0, 10, 1, true, |_, _| (' ', [0; 3], [0; 3])).is_none());
        let mut feed = AppFeed::default();
        let now = Instant::now();
        assert!(!feed.snapshot_wanted(now));
        // No frame yet: an empty answer, and the owner is told to start mirroring.
        assert_eq!(feed.read_snapshot("a", "display-1", 80, 24, now), Ok(None));
        assert!(feed.snapshot_wanted(now));
        feed.publish_snapshot("display-1", big);
        let answer = feed
            .read_snapshot("a", "display-1", 80, 24, now)
            .unwrap()
            .unwrap();
        assert_eq!(
            (answer["cols"].as_u64(), answer["rows"].as_u64()),
            (Some(80), Some(24))
        );
        assert_eq!(answer["glyphs"].as_str().unwrap().chars().count(), 80 * 24);
        assert_eq!(answer["fg"].as_str().unwrap().len(), 80 * 24 * 6);
        assert!(answer["fg"].as_str().unwrap().starts_with("ffb547"));
        assert!(answer["bg"].as_str().unwrap().starts_with("0c0c0c"));
        // Four reads per second per client, independent clients are independent.
        assert!(feed.read_snapshot("a", "display-1", 10, 10, now).is_ok());
        assert!(feed.read_snapshot("a", "display-1", 10, 10, now).is_ok());
        assert_eq!(
            feed.read_snapshot("a", "display-1", 10, 10, now),
            Err(SnapshotRefusal::RateLimited)
        );
        assert!(feed.read_snapshot("b", "display-1", 10, 10, now).is_ok());
        assert!(
            feed.read_snapshot("a", "display-1", 10, 10, now + Duration::from_secs(1))
                .is_ok()
        );
        // The mirror is released once nobody asks any more.
        feed.release_snapshots(now + SNAPSHOT_DEMAND + Duration::from_secs(1));
        assert!(!feed.has_snapshot("display-1"));
        // The largest answer fits the snapshot result bound with room to spare.
        feed.publish_snapshot("display-1", grid(480, 270));
        let largest = feed
            .read_snapshot(
                "c",
                "display-1",
                MAX_SNAPSHOT_COLUMNS,
                MAX_SNAPSHOT_ROWS,
                now,
            )
            .unwrap()
            .unwrap();
        assert!(largest.to_string().len() < 320 << 10);
    }

    #[test]
    fn next_is_unsupported_without_a_playlist() {
        let mut feed = AppFeed::default();
        assert!(!feed.request_next());
        assert!(!feed.take_next());
        feed.set_playlist_active(true);
        assert!(feed.request_next());
        assert!(feed.take_next());
        assert!(!feed.take_next());
        feed.request_next();
        feed.set_playlist_active(false);
        assert!(!feed.take_next());
    }
}
