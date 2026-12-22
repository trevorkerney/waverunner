//! Streaming quality for music played from a server library.
//!
//! Three choices (setting `music_quality`, per device; their picks,
//! 2026-12-20): the ORIGINAL file (the default), OPUS 128 — the server
//! converts anything bigger down to Opus at 128 kbps — and AUTO, which
//! decides track by track from how the connection is doing. Like the video
//! side (quality.rs) this is a tool for a connection that can't carry the
//! original, never a compatibility fix: the player plays anything.
//!
//! The reduced quality is a ceiling, not a forced conversion: a file already
//! at or near it plays as it is, so a 128 kbps MP3 is never re-encoded into
//! something worse.
//!
//! How Auto decides (the server can't adapt mid-stream, but songs are short):
//!
//!   - Before a track is handed to the player: the original if nothing says
//!     otherwise; Opus while a stall is being held against the connection,
//!     or when the last original downloaded too slowly to stay ahead of the
//!     next one.
//!   - Mid-track rescue (music_player.rs): an original that runs its buffer
//!     dry, or won't open, is swapped for Opus at the same position.
//!   - No flip-flopping: each stall holds Opus for a while — twice as long
//!     as the stall before it — and an original that then plays through
//!     cleanly clears the count.
//!
//! This module holds the rules and the record of what was handed to the
//! player; music_player.rs watches the player and acts on them. The rules
//! are kept apart from the player on purpose — a phone build will have a
//! different player and the same rules.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use sqlx::SqlitePool;

use crate::remote;

/// The `settings` key holding the choice: "original", "auto" or "opus128".
pub const SETTING: &str = "music_quality";

/// The reduced quality, kilobits a second (Opus).
pub const REDUCED_KBPS: i64 = 128;

/// A file at or under this plays as it is under every choice: converting
/// it would save a fifth of its size at most, and cost a second encoding.
const KEEP_UNDER_KBPS: i64 = 160;

/// What a file is taken to need when its bitrate isn't known — about what
/// CD-quality lossless runs.
const ASSUMED_KBPS: i64 = 1000;

/// Auto wants the connection this many times faster than a file plays
/// before it trusts it with the original.
const HEADROOM: f64 = 1.5;

/// How long a measured speed stands in for the connection.
const SPEED_KEPT: Duration = Duration::from_secs(180);

/// Speeds seen this close together are one download: its best second
/// stands for it (a second that straddles the end of a download reads low).
const ONE_DOWNLOAD: Duration = Duration::from_secs(15);

/// How long the first stall holds Opus; each further one doubles it.
const FIRST_HOLD: Duration = Duration::from_secs(120);
const LONGEST_HOLD: Duration = Duration::from_secs(900);

// ---------------------------------------------------------------------------
// The choice and the rules — pure
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Original,
    Auto,
    Opus,
}

impl Choice {
    /// Anything unreadable — or never set — is the original.
    pub fn parse(value: Option<&str>) -> Choice {
        match value {
            Some("auto") => Choice::Auto,
            Some("opus128") => Choice::Opus,
            _ => Choice::Original,
        }
    }
}

/// What Auto has seen of the connection since the app started.
#[derive(Clone, Copy, Debug, Default)]
pub struct Auto {
    /// Opus until then, whatever the speed says.
    reduced_until: Option<Instant>,
    /// Stalls in a row with no clean original between them.
    strikes: u32,
    /// When, and how fast (bits a second), an original last downloaded.
    speed: Option<(Instant, f64)>,
}

impl Auto {
    /// An original ran dry (or wouldn't open) and was rescued.
    pub fn stalled(&mut self, now: Instant) {
        self.strikes = self.strikes.saturating_add(1);
        let doubled = FIRST_HOLD.saturating_mul(1u32 << (self.strikes - 1).min(8));
        self.reduced_until = Some(now + doubled.min(LONGEST_HOLD));
    }

    /// An original played to its end without running dry.
    pub fn played_clean(&mut self) {
        self.strikes = 0;
    }

    /// An original is downloading at this speed right now.
    pub fn measured(&mut self, now: Instant, bits_per_second: f64) {
        if !(bits_per_second > 0.0) {
            return;
        }
        let same_download = self
            .speed
            .filter(|(at, _)| now.saturating_duration_since(*at) < ONE_DOWNLOAD)
            .map(|(_, was)| was);
        self.speed = Some((now, same_download.map_or(bits_per_second, |was| was.max(bits_per_second))));
    }

    fn holding(&self, now: Instant) -> bool {
        self.reduced_until.is_some_and(|until| now < until)
    }

    fn speed(&self, now: Instant) -> Option<f64> {
        self.speed
            .filter(|(at, _)| now.saturating_duration_since(*at) < SPEED_KEPT)
            .map(|(_, speed)| speed)
    }
}

/// Should this file be asked for at the reduced quality?
pub fn wants_reduced(choice: Choice, file_kbps: Option<i64>, auto: &Auto, now: Instant) -> bool {
    if file_kbps.is_some_and(|kbps| kbps <= KEEP_UNDER_KBPS) {
        return false;
    }
    match choice {
        Choice::Original => false,
        Choice::Opus => true,
        Choice::Auto => {
            let needs = file_kbps.unwrap_or(ASSUMED_KBPS) as f64 * 1000.0 * HEADROOM;
            auto.holding(now) || auto.speed(now).is_some_and(|speed| speed < needs)
        }
    }
}

// ---------------------------------------------------------------------------
// What the player was handed
// ---------------------------------------------------------------------------

/// One stream address handed to the music player.
#[derive(Clone, Debug)]
pub struct Handed {
    /// The queue path it stands for.
    pub locator: String,
    pub library_id: String,
    pub item_id: String,
    /// The server was asked to convert it.
    pub reduced: bool,
    /// Auto was the choice when it was handed over — Auto may rescue it.
    pub auto: bool,
    /// The server's handle on the conversion, to stop it by.
    pub play_session: Option<String>,
    at: Instant,
}

static HANDED: LazyLock<Mutex<HashMap<String, Handed>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static AUTO: LazyLock<Mutex<Auto>> = LazyLock::new(|| Mutex::new(Auto::default()));
/// Libraries whose server has already been reported as not converting.
static TOLD: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// An address is never let go this soon after it was handed over: it may
/// not have reached the player's list yet.
const JUST_HANDED: Duration = Duration::from_secs(30);

fn handed_map() -> std::sync::MutexGuard<'static, HashMap<String, Handed>> {
    HANDED.lock().unwrap_or_else(|e| e.into_inner())
}

fn auto() -> std::sync::MutexGuard<'static, Auto> {
    AUTO.lock().unwrap_or_else(|e| e.into_inner())
}

/// What is known about an address the player says it has loaded.
pub fn handed(url: &str) -> Option<Handed> {
    handed_map().get(url).cloned()
}

/// The stream last handed over for a server item: whether it is a
/// conversion, and the server's handle on it — for reporting the play.
pub fn playing(library_id: &str, item_id: &str) -> Option<(bool, Option<String>)> {
    handed_map()
        .values()
        .filter(|h| h.library_id == library_id && h.item_id == item_id)
        .max_by_key(|h| h.at)
        .map(|h| (h.reduced, h.play_session.clone()))
}

pub fn note_speed(bits_per_second: f64) {
    auto().measured(Instant::now(), bits_per_second);
}

pub fn note_stall() {
    auto().stalled(Instant::now());
}

pub fn note_clean() {
    auto().played_clean();
}

/// Say it once per library, per run of the app: the first time its server
/// doesn't convert.
fn first_time(library_id: &str) -> bool {
    TOLD.lock().unwrap_or_else(|e| e.into_inner()).insert(library_id.to_string())
}

/// The player played an original where a conversion was asked for (a
/// Subsonic server with no Opus conversion set up sends what it has).
/// Returns what to tell the listener, the first time.
pub fn sent_original(handed: &Handed) -> Option<String> {
    first_time(&handed.library_id).then(|| {
        "Playing the original. The server didn't convert this track — it may have no Opus conversion set up."
            .to_string()
    })
}

async fn saved_choice(pool: &SqlitePool) -> Choice {
    let saved: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(SETTING)
        .fetch_optional(pool)
        .await
        .unwrap_or(None);
    Choice::parse(saved.as_deref())
}

/// The bitrate the library holds for the track behind a queue path.
async fn file_kbps(pool: &SqlitePool, path: &str) -> Option<i64> {
    sqlx::query_scalar::<_, Option<i64>>(
        "SELECT tm.bitrate_kbps FROM track t JOIN track_meta tm ON tm.track_id = t.id
         WHERE t.file_path = ? LIMIT 1",
    )
    .bind(path)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .flatten()
    .filter(|kbps| *kbps > 0)
}

/// What the music player should load for a queue path.
pub struct Stream {
    pub url: String,
    /// A server library's track (a stream address, not a file).
    pub remote: bool,
    /// Something the listener should be told (a refused conversion).
    pub note: Option<String>,
}

enum Ask {
    /// Whatever the saved choice calls for.
    Choice,
    /// The reduced quality, whatever the choice (a rescue).
    Reduced,
}

async fn open(pool: &SqlitePool, path: &str, ask: Ask) -> Result<Stream, String> {
    let Some((library_id, item_id)) = remote::parse_locator(path) else {
        return Ok(Stream { url: path.to_string(), remote: false, note: None });
    };
    let (server, video) = remote::client_for(pool, &library_id).await?;
    if video {
        // Not a song: nothing here applies.
        return Ok(Stream { url: remote::playable(pool, path).await?, remote: true, note: None });
    }
    let choice = saved_choice(pool).await;
    let reduce = match ask {
        Ask::Reduced => true,
        Ask::Choice => {
            let kbps = file_kbps(pool, path).await;
            let auto = *auto();
            wants_reduced(choice, kbps, &auto, Instant::now())
        }
    };
    let mut note = None;
    let mut made = None;
    if reduce {
        // A conversion that can't be had plays the original and says so —
        // a song that won't start is worse than one at full size.
        match server.reduced_stream(&item_id, REDUCED_KBPS).await {
            Ok(stream) => made = Some(stream),
            Err(e) => {
                if first_time(&library_id) {
                    note = Some(format!("Playing the original. {e}"));
                }
            }
        }
    }
    let reduced = made.is_some();
    let (url, play_session) = made.unwrap_or_else(|| (server.stream_url(&item_id, false), None));
    remote::remember_playing(&url, path);
    let mut map = handed_map();
    if map.len() > 4096 {
        map.clear();
    }
    map.insert(
        url.clone(),
        Handed {
            locator: path.to_string(),
            library_id,
            item_id,
            reduced,
            auto: choice == Choice::Auto,
            play_session,
            at: Instant::now(),
        },
    );
    Ok(Stream { url, remote: true, note })
}

/// Turn a queue path into what the music player should load, at the saved
/// quality. A file path comes back as it went in.
pub async fn stream(pool: &SqlitePool, path: &str) -> Result<Stream, String> {
    open(pool, path, Ask::Choice).await
}

/// The same, at the reduced quality whatever the choice — what a stalled
/// original is swapped for.
pub async fn reduced(pool: &SqlitePool, path: &str) -> Result<Stream, String> {
    open(pool, path, Ask::Reduced).await
}

/// The player now holds only `live` (its current entry and any queued
/// behind it): forget every other address, and tell their servers to stop
/// converting.
pub async fn release_except(pool: &SqlitePool, live: &[String]) {
    let gone: Vec<Handed> = {
        let mut map = handed_map();
        let now = Instant::now();
        let drop: Vec<String> = map
            .iter()
            .filter(|(url, h)| !live.contains(url) && now.saturating_duration_since(h.at) >= JUST_HANDED)
            .map(|(url, _)| url.clone())
            .collect();
        drop.into_iter().filter_map(|url| map.remove(&url)).collect()
    };
    for handed in gone {
        let Some(play_session) = handed.play_session else { continue };
        if let Ok((server, _)) = remote::client_for(pool, &handed.library_id).await {
            server.stop_reduced(&play_session).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_choice_reads_leniently() {
        assert_eq!(Choice::parse(None), Choice::Original);
        assert_eq!(Choice::parse(Some("original")), Choice::Original);
        assert_eq!(Choice::parse(Some("auto")), Choice::Auto);
        assert_eq!(Choice::parse(Some("opus128")), Choice::Opus);
        assert_eq!(Choice::parse(Some("opus96")), Choice::Original);
    }

    #[test]
    fn a_small_file_is_never_converted() {
        let now = Instant::now();
        let mut auto = Auto::default();
        auto.stalled(now);
        for choice in [Choice::Original, Choice::Auto, Choice::Opus] {
            assert!(!wants_reduced(choice, Some(128), &auto, now));
            assert!(!wants_reduced(choice, Some(160), &auto, now));
        }
        assert!(wants_reduced(Choice::Opus, Some(161), &auto, now));
    }

    #[test]
    fn the_fixed_choices_ignore_the_connection() {
        let now = Instant::now();
        let mut auto = Auto::default();
        auto.stalled(now);
        auto.measured(now, 50_000.0);
        assert!(!wants_reduced(Choice::Original, Some(1000), &auto, now));
        assert!(!wants_reduced(Choice::Original, None, &auto, now));
        let fine = Auto::default();
        assert!(wants_reduced(Choice::Opus, Some(1000), &fine, now));
        // A bitrate nobody recorded can't be called small.
        assert!(wants_reduced(Choice::Opus, None, &fine, now));
    }

    #[test]
    fn auto_starts_on_the_original() {
        let now = Instant::now();
        assert!(!wants_reduced(Choice::Auto, Some(1000), &Auto::default(), now));
        assert!(!wants_reduced(Choice::Auto, None, &Auto::default(), now));
    }

    #[test]
    fn auto_wants_headroom_over_the_file() {
        let now = Instant::now();
        let mut auto = Auto::default();
        // 1.2 Mbps carries a 1000 kbps file with nothing to spare.
        auto.measured(now, 1_200_000.0);
        assert!(wants_reduced(Choice::Auto, Some(1000), &auto, now));
        // The same connection is plenty for a 320 kbps one.
        assert!(!wants_reduced(Choice::Auto, Some(320), &auto, now));
        // An unknown bitrate is taken for lossless.
        assert!(wants_reduced(Choice::Auto, None, &auto, now));
        let mut fast = Auto::default();
        fast.measured(now, 20_000_000.0);
        assert!(!wants_reduced(Choice::Auto, Some(2800), &fast, now));
    }

    #[test]
    fn a_speed_goes_stale() {
        let then = Instant::now();
        let mut auto = Auto::default();
        auto.measured(then, 300_000.0);
        assert!(wants_reduced(Choice::Auto, Some(1000), &auto, then + Duration::from_secs(60)));
        assert!(!wants_reduced(Choice::Auto, Some(1000), &auto, then + SPEED_KEPT));
    }

    #[test]
    fn one_download_is_judged_by_its_best_second() {
        let then = Instant::now();
        let mut auto = Auto::default();
        auto.measured(then, 8_000_000.0);
        // The second that straddles the end of the download reads low.
        auto.measured(then + Duration::from_secs(1), 900_000.0);
        assert!(!wants_reduced(Choice::Auto, Some(1000), &auto, then + Duration::from_secs(2)));
        // A later download is judged on its own.
        auto.measured(then + Duration::from_secs(60), 900_000.0);
        assert!(wants_reduced(Choice::Auto, Some(1000), &auto, then + Duration::from_secs(61)));
        // Nonsense is ignored.
        auto.measured(then + Duration::from_secs(62), 0.0);
        auto.measured(then + Duration::from_secs(62), f64::NAN);
        assert!(wants_reduced(Choice::Auto, Some(1000), &auto, then + Duration::from_secs(63)));
    }

    #[test]
    fn a_stall_holds_opus_and_each_one_longer() {
        let then = Instant::now();
        let mut auto = Auto::default();
        auto.stalled(then);
        assert!(wants_reduced(Choice::Auto, Some(1000), &auto, then + Duration::from_secs(119)));
        assert!(!wants_reduced(Choice::Auto, Some(1000), &auto, then + FIRST_HOLD));

        // Back on the original, and it stalls again: twice as long.
        let again = then + FIRST_HOLD;
        auto.stalled(again);
        assert!(wants_reduced(Choice::Auto, Some(1000), &auto, again + Duration::from_secs(239)));
        assert!(!wants_reduced(Choice::Auto, Some(1000), &auto, again + Duration::from_secs(240)));

        // It never holds longer than the longest hold.
        let mut worst = Auto::default();
        for _ in 0..40 {
            worst.stalled(then);
        }
        assert!(wants_reduced(Choice::Auto, Some(1000), &worst, then + LONGEST_HOLD - Duration::from_secs(1)));
        assert!(!wants_reduced(Choice::Auto, Some(1000), &worst, then + LONGEST_HOLD));
    }

    #[test]
    fn a_clean_original_clears_the_count() {
        let then = Instant::now();
        let mut auto = Auto::default();
        auto.stalled(then);
        auto.stalled(then);
        auto.played_clean();
        let later = then + Duration::from_secs(3600);
        auto.stalled(later);
        // Back to the first hold, not the third.
        assert!(!wants_reduced(Choice::Auto, Some(1000), &auto, later + FIRST_HOLD));
    }
}
