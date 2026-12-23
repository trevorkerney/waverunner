//! AcoustID fingerprints — what a track IS, by its audio rather than its
//! tags. Two stages per track, both cached forever by the track's
//! `audio_hash` (so a move, rename or retag never repeats either):
//!
//! 1. decode the first two minutes (symphonia, the waveform's path) into a
//!    Chromaprint fingerprint (pure-Rust port; the compressed base64 form
//!    fpcalc prints) → `audio_fingerprint`;
//! 2. ask AcoustID which MusicBrainz recordings carry that print, and the
//!    release groups those recordings appear on → `acoustid_lookup` (whole
//!    answer) + `acoustid_recording` / `acoustid_group` (normalized for the
//!    matcher's SQL).
//!
//! Lives under the library's online-metadata switch — off means no decode,
//! no print, nothing sent. Runs as a background job (sidebar line, Cancel,
//! resumes where it stopped): every full scan ends by starting it for the
//! files still unprinted, and the Metadata page starts it by hand. AcoustID
//! allows three requests a second; the decode of the next track overlaps the
//! wait, so a library runs at roughly the lookup clock.
//!
//! The matching pass waits for it (pass_gate.rs, their call, 2026-12-22): no
//! pass until every track has been TRIED. Tried, not answered — a file that
//! can't be read, one with no decoder and a print AcoustID turns down all
//! count, so nothing can hold matching up for good.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use rusty_chromaprint::{Configuration, FingerprintCompressor, Fingerprinter};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::probe::Hint;
use tauri::{AppHandle, Emitter, State};

use crate::AppState;

/// waverunner's AcoustID application key (acoustid.org/applications). An
/// app key only identifies the app for lookups and their rate accounting —
/// it can't submit, edit or reach an account — so it ships in the source
/// the way Picard's does. Regenerate on the site if it's ever abused.
const CLIENT_KEY: &str = "TPdFGmA3sB";
const LOOKUP_URL: &str = "https://api.acoustid.org/v2/lookup";
/// Recordings with their release groups. Not releases/tracks: MusicBrainz
/// already gives waverunner each release's track list with recording ids,
/// so placements come from joining those, and a well-known recording's
/// hundreds of releases never land in the cache.
const LOOKUP_META: &str = "recordings releasegroups";
/// "Do not make more than 3 requests per second" — a hair under.
const REQUEST_GAP: Duration = Duration::from_millis(340);
/// Seconds of audio fingerprinted — fpcalc's default; AcoustID's index was
/// built from prints of this length.
const PRINT_SECONDS: u32 = 120;
/// Bump to recompute every stored print (algorithm change, a decoder
/// gaining a codec so 'undecodable' rows deserve another try).
pub const FINGERPRINT_VERSION: i64 = 1;
/// An answer older than this is asked again by the job a scan ends with
/// (Work::Again): AcoustID and MusicBrainz move (links get added or
/// corrected, recordings and groups merge), and a stored answer is a point
/// in time.
const LOOKUP_MAX_AGE_DAYS_BULK: i64 = 180;
/// …and by the pass, for the albums it is about to decide on.
pub(crate) const LOOKUP_MAX_AGE_DAYS_DECIDE: i64 = 30;
/// The mb_derive_exhausted key the pass writes once it has heard an
/// album's prints. VERSIONED: bump it when the verdict rules change, so
/// the next pass re-examines every carded / not-found album under the new
/// rules instead of trusting a verdict reached under the old ones.
pub(crate) const HEARD_KEY: &str = "acoustid:2";

/// Which tracks a run takes. Two jobs, because only the first one matters
/// to the matching pass.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Work {
    /// Never tried — "fingerprinting", which the pass waits for.
    New,
    /// Tried before and worth another go: files that couldn't be read,
    /// lookups that failed, answers past LOOKUP_MAX_AGE_DAYS_BULK. Holds
    /// nothing up.
    Again,
}

impl Work {
    fn kind(self) -> &'static str {
        match self {
            Work::New => "acoustid-fingerprint",
            Work::Again => "acoustid-recheck",
        }
    }

    /// The sidebar line: "fingerprinting · 194/4353".
    fn label(self) -> &'static str {
        match self {
            Work::New => "fingerprinting",
            Work::Again => "re-checking fingerprints",
        }
    }

    /// The failure toast's name for the job.
    fn title(self) -> &'static str {
        match self {
            Work::New => "Fingerprinting tracks",
            Work::Again => "Re-checking fingerprints",
        }
    }

    fn job_id(self, library_id: &str) -> String {
        format!("{}:{library_id}", self.kind())
    }
}

// ── Fingerprint ───────────────────────────────────────────────────────────

/// A computed print (Chromaprint's compressed bytes — stored as such, a
/// third smaller than the text form; `base64_url` makes the text AcoustID
/// takes) and, when the container states it, the whole file's length (the
/// lookup wants the full duration, not the two minutes read).
pub(crate) struct Print {
    pub bytes: Vec<u8>,
    pub duration: Option<i64>,
}

/// Why a file gave no print. The text is for the log.
#[derive(Debug)]
pub(crate) enum PrintError {
    /// It couldn't be read: gone, locked, or on a drive or share that
    /// dropped out. Another try may do it.
    Unreadable(String),
    /// Read, and nothing to print: no decoder for the codec (OPUS), no
    /// audio, damaged beyond use.
    Undecodable(String),
}

impl PrintError {
    fn message(&self) -> &str {
        match self {
            PrintError::Unreadable(m) | PrintError::Undecodable(m) => m,
        }
    }
}

/// Decode the first `max_secs` of a file and fingerprint them.
pub(crate) fn compute_fingerprint(path: &Path, max_secs: u32) -> Result<Print, PrintError> {
    decode_print(path, max_secs).map_err(|e| {
        // The decoder only knows that reading stopped. A file that can't be
        // looked up any more is out of reach, not damaged.
        match std::fs::metadata(path) {
            Ok(m) if m.is_file() && std::fs::File::open(path).is_ok() => PrintError::Undecodable(e),
            _ => PrintError::Unreadable(e),
        }
    })
}

fn decode_print(path: &Path, max_secs: u32) -> Result<Print, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &Default::default(), &Default::default())
        .map_err(|e| e.to_string())?;
    let mut format = probed.format;
    let track = format.default_track().ok_or("no audio track")?;
    let track_id = track.id;
    let params = track.codec_params.clone();
    let container_secs = match (params.n_frames, params.sample_rate) {
        (Some(n), Some(rate)) if rate > 0 => Some((n as f64 / rate as f64).round() as i64),
        _ => None,
    };
    let mut decoder = symphonia::default::get_codecs()
        .make(&params, &Default::default())
        .map_err(|e| e.to_string())?;

    let config = Configuration::preset_test2();
    let mut printer = Fingerprinter::new(&config);
    let mut started = false;
    let mut limit_frames: u64 = 0;
    let mut fed: u64 = 0;
    let mut sample_buf: Option<SampleBuffer<i16>> = None;
    let mut buf_cap: u64 = 0;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            // The end (or a damaged tail): print what decoded. Not when the
            // file went out of reach mid-read — half a print would be kept
            // for good.
            Err(e) => {
                if std::fs::metadata(path).is_err() {
                    return Err(e.to_string());
                }
                break;
            }
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(_) => continue, // one bad packet shouldn't kill the print
        };
        let spec = *decoded.spec();
        let nch = spec.channels.count().max(1);
        if !started {
            printer
                .start(spec.rate, nch as u32)
                .map_err(|e| e.to_string())?;
            limit_frames = u64::from(max_secs) * u64::from(spec.rate);
            started = true;
        }
        let cap = decoded.capacity() as u64;
        if sample_buf.is_none() || cap > buf_cap {
            sample_buf = Some(SampleBuffer::new(cap, spec));
            buf_cap = cap;
        }
        let buf = sample_buf.as_mut().unwrap();
        buf.copy_interleaved_ref(decoded);
        let samples = buf.samples();
        let frames = (samples.len() / nch) as u64;
        let take = frames.min(limit_frames.saturating_sub(fed)) as usize;
        if take > 0 {
            printer.consume(&samples[..take * nch]);
            fed += take as u64;
        }
        if fed >= limit_frames {
            break;
        }
    }
    if !started || fed == 0 {
        return Err("no audio decoded".to_string());
    }
    printer.finish();
    let raw = printer.fingerprint();
    if raw.is_empty() {
        return Err("empty fingerprint".to_string());
    }
    let bytes = FingerprintCompressor::from(&config).compress(raw);
    Ok(Print { bytes, duration: container_secs })
}

/// The text AcoustID takes, from a stored print. Rows written before
/// 2026-10-20 hold the base64 text itself; later rows hold the compressed
/// bytes. Told apart by the first byte: a compressed print starts with
/// the algorithm id (1 for AcoustID's preset), never a base64 character.
fn print_text(stored: &[u8]) -> String {
    if stored.first() == Some(&1u8) {
        base64_url(stored)
    } else {
        String::from_utf8_lossy(stored).into_owned()
    }
}

/// Chromaprint's text form: URL-safe base64, no padding.
fn base64_url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map(u32::from).unwrap_or(0);
        let b2 = chunk.get(2).copied().map(u32::from).unwrap_or(0);
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        }
    }
    out
}

// ── Lookup ────────────────────────────────────────────────────────────────

#[derive(Deserialize, Serialize, Clone, Debug)]
pub(crate) struct LookupArtist {
    pub id: Option<String>,
    pub name: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub(crate) struct LookupGroup {
    pub id: String,
    pub title: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub(crate) struct LookupRecording {
    pub id: String,
    pub title: Option<String>,
    pub duration: Option<f64>,
    #[serde(default)]
    pub artists: Vec<LookupArtist>,
    #[serde(default)]
    pub releasegroups: Vec<LookupGroup>,
}

/// One AcoustID track: a print cluster with a score for how well ours
/// matched it, carrying the recordings it's been linked to.
#[derive(Deserialize, Serialize, Clone, Debug)]
pub(crate) struct LookupResult {
    pub id: String,
    pub score: f64,
    #[serde(default)]
    pub recordings: Vec<LookupRecording>,
}

#[derive(Deserialize, Debug)]
struct ApiError {
    code: Option<i64>,
    message: Option<String>,
}

#[derive(Deserialize, Debug)]
struct LookupResponse {
    status: String,
    error: Option<ApiError>,
    #[serde(default)]
    results: Vec<LookupResult>,
}

/// How a lookup failed, which decides what the job does next.
pub(crate) enum LookupError {
    /// This print's problem (AcoustID called it invalid): recorded, skipped.
    Item(String),
    /// The service or the network: recorded, retried next run; a streak
    /// stops the job.
    Transient(String),
    /// The app's problem (the key was rejected): the job stops at once.
    Fatal(String),
}

impl LookupError {
    fn message(&self) -> &str {
        match self {
            LookupError::Item(m) | LookupError::Transient(m) | LookupError::Fatal(m) => m,
        }
    }
}

/// Send pacing: REQUEST_GAP since the previous send, whoever sent it —
/// AcoustID's own gate, separate from MusicBrainz's.
static GATE: OnceLock<tokio::sync::Mutex<Option<Instant>>> = OnceLock::new();

fn acoustid_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(format!(
            "waverunner/{} (https://github.com/trevorkerney/waverunner)",
            env!("CARGO_PKG_VERSION")
        ))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())
}

/// One lookup: the AcoustID tracks matching the print, each with its
/// recordings and their release groups. Paced; 429/503 waited out twice.
pub(crate) async fn lookup(
    client: &reqwest::Client,
    fingerprint: &str,
    duration: i64,
) -> Result<Vec<LookupResult>, LookupError> {
    if duration <= 0 {
        return Err(LookupError::Item("no duration for the lookup".to_string()));
    }
    let gate = GATE.get_or_init(|| tokio::sync::Mutex::new(None));
    let duration_s = duration.to_string();
    let form = [
        ("client", CLIENT_KEY),
        ("format", "json"),
        ("meta", LOOKUP_META),
        ("duration", duration_s.as_str()),
        ("fingerprint", fingerprint),
    ];
    let mut delay = Duration::from_secs(2);
    for attempt in 0..3 {
        let resp = {
            let mut last = gate.lock().await;
            if let Some(prev) = *last {
                let elapsed = prev.elapsed();
                if elapsed < REQUEST_GAP {
                    tokio::time::sleep(REQUEST_GAP - elapsed).await;
                }
            }
            *last = Some(Instant::now());
            client.post(LOOKUP_URL).form(&form).send().await
        };
        let resp = match resp {
            Ok(r) => r,
            Err(e) => return Err(LookupError::Transient(e.to_string())),
        };
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| LookupError::Transient(e.to_string()))?;
        // AcoustID answers errors as JSON with a 4xx/5xx status — the body
        // says what went wrong more precisely than the status does.
        if let Ok(parsed) = serde_json::from_str::<LookupResponse>(&body) {
            if parsed.status == "ok" {
                return Ok(parsed.results);
            }
            let code = parsed.error.as_ref().and_then(|e| e.code);
            let message = parsed
                .error
                .as_ref()
                .and_then(|e| e.message.clone())
                .unwrap_or_else(|| format!("status {}", parsed.status));
            let text = match code {
                Some(c) => format!("AcoustID error {c}: {message}"),
                None => format!("AcoustID: {message}"),
            };
            return Err(match code {
                // invalid fingerprint / duration / uuid — this print's fault
                Some(3) | Some(7) | Some(8) => LookupError::Item(text),
                // invalid API key / unknown application — the app's fault
                Some(4) | Some(18) => LookupError::Fatal(format!(
                    "{text} — waverunner's AcoustID key was rejected"
                )),
                // internal error / service unavailable / too many requests
                Some(5) | Some(14) | Some(15) => {
                    if attempt < 2 {
                        tokio::time::sleep(delay).await;
                        delay *= 3;
                        continue;
                    }
                    LookupError::Transient(text)
                }
                _ => LookupError::Item(text),
            });
        }
        if (status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || status == reqwest::StatusCode::SERVICE_UNAVAILABLE
            || status.is_server_error())
            && attempt < 2
        {
            tokio::time::sleep(delay).await;
            delay *= 3;
            continue;
        }
        return Err(LookupError::Transient(format!(
            "AcoustID answered {status} with an unreadable body"
        )));
    }
    unreachable!("loop always returns by the last attempt")
}

// ── Store ─────────────────────────────────────────────────────────────────

async fn store_print(pool: &SqlitePool, audio_hash: &str, p: &Print, runtime: Option<i64>) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO audio_fingerprint (audio_hash, status, fingerprint, duration, version, computed_at)
         VALUES (?, 'ok', ?, ?, ?, datetime('now'))
         ON CONFLICT(audio_hash) DO UPDATE SET status = 'ok', fingerprint = excluded.fingerprint,
             duration = excluded.duration, version = excluded.version, computed_at = excluded.computed_at",
    )
    .bind(audio_hash)
    .bind(&p.bytes)
    .bind(p.duration.or(runtime))
    .bind(FINGERPRINT_VERSION)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Record that a track was tried and gave no print, and why: 'undecodable'
/// stands, 'unreadable' gets another go after the next scan (Work::Again).
async fn store_no_print(pool: &SqlitePool, audio_hash: &str, why: &PrintError) -> Result<(), String> {
    let status = match why {
        PrintError::Unreadable(_) => "unreadable",
        PrintError::Undecodable(_) => "undecodable",
    };
    sqlx::query(
        "INSERT INTO audio_fingerprint (audio_hash, status, fingerprint, duration, version, computed_at)
         VALUES (?, ?, NULL, NULL, ?, datetime('now'))
         ON CONFLICT(audio_hash) DO UPDATE SET status = excluded.status, fingerprint = NULL,
             version = excluded.version, computed_at = excluded.computed_at",
    )
    .bind(audio_hash)
    .bind(status)
    .bind(FINGERPRINT_VERSION)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Record AcoustID's answer: the whole thing, then one row per recording
/// (best score when it appears under several AcoustID tracks) and one per
/// release group of each.
async fn store_lookup(pool: &SqlitePool, audio_hash: &str, results: &[LookupResult]) -> Result<(), String> {
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    // The whole answer is NOT kept (their call, 2026-10-20 — it doubled
    // the store for nothing the matcher reads); the rows below are it.
    sqlx::query(
        "INSERT INTO acoustid_lookup (audio_hash, status, error, results_json, fetched_at)
         VALUES (?, 'ok', NULL, NULL, datetime('now'))
         ON CONFLICT(audio_hash) DO UPDATE SET status = 'ok', error = NULL,
             results_json = NULL, fetched_at = excluded.fetched_at",
    )
    .bind(audio_hash)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    sqlx::query("DELETE FROM acoustid_recording WHERE audio_hash = ?")
        .bind(audio_hash)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    sqlx::query("DELETE FROM acoustid_group WHERE audio_hash = ?")
        .bind(audio_hash)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    for r in results {
        for rec in &r.recordings {
            let artists = serde_json::to_string(&rec.artists).unwrap_or_else(|_| "[]".to_string());
            sqlx::query(
                "INSERT INTO acoustid_recording (audio_hash, recording_id, acoustid, score, title, duration, artists_json)
                 VALUES (?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(audio_hash, recording_id) DO UPDATE SET
                     acoustid = CASE WHEN excluded.score > score THEN excluded.acoustid ELSE acoustid END,
                     score = MAX(score, excluded.score)",
            )
            .bind(audio_hash)
            .bind(&rec.id)
            .bind(&r.id)
            .bind(r.score)
            .bind(&rec.title)
            .bind(rec.duration.map(|d| d.round() as i64))
            .bind(&artists)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
            for g in &rec.releasegroups {
                sqlx::query(
                    "INSERT OR IGNORE INTO acoustid_group (audio_hash, recording_id, release_group_id, title, kind)
                     VALUES (?, ?, ?, ?, ?)",
                )
                .bind(audio_hash)
                .bind(&rec.id)
                .bind(&g.id)
                .bind(&g.title)
                .bind(&g.kind)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
            }
        }
    }
    tx.commit().await.map_err(|e| e.to_string())
}

async fn store_lookup_error(pool: &SqlitePool, audio_hash: &str, error: &str) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO acoustid_lookup (audio_hash, status, error, results_json, fetched_at)
         VALUES (?, 'error', ?, NULL, datetime('now'))
         ON CONFLICT(audio_hash) DO UPDATE SET status = 'error', error = excluded.error,
             results_json = NULL, fetched_at = excluded.fetched_at",
    )
    .bind(audio_hash)
    .bind(error)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// AcoustID has just named a track it had never named: the albums holding it
/// are worth another look, so the pass's "heard this album's prints" marks
/// on them go. A failed file or lookup counts as done for the pass's sake;
/// this is what lets a later answer still reach the album.
async fn unhear_albums(pool: &SqlitePool, audio_hash: &str) -> Result<(), String> {
    sqlx::query(
        "DELETE FROM mb_derive_exhausted
         WHERE evidence_key = ?
           AND EXISTS (SELECT 1 FROM media_entry me JOIN track t ON t.id = me.id
                       WHERE me.parent_id = mb_derive_exhausted.entity_id AND t.audio_hash = ?)",
    )
    .bind(HEARD_KEY)
    .bind(audio_hash)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

// ── Work list ─────────────────────────────────────────────────────────────

/// SQL: never tried — no print by the current version, or a print AcoustID
/// was never asked about. Over `f` and `l`, a track's print and lookup rows,
/// both LEFT JOINed; ?1 = FINGERPRINT_VERSION.
const UNTRIED: &str = "(f.audio_hash IS NULL OR f.version < ?1
                        OR (f.status = 'ok' AND l.audio_hash IS NULL))";

/// SQL: a library's (?2) tracks that can be fingerprinted, with `f` and `l`
/// for UNTRIED. Sounds are left out: AcoustID has nothing to say about them.
const LIBRARY_TRACKS: &str = "FROM track t
         JOIN media_entry me ON me.id = t.id
         LEFT JOIN audio_fingerprint f ON f.audio_hash = t.audio_hash
         LEFT JOIN acoustid_lookup l ON l.audio_hash = t.audio_hash
         WHERE me.library_id = ?2 AND t.audio_hash IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = me.parent_id)";

/// How many of the library's tracks have never been tried — what the
/// matching pass waits for, counted the way the job counts them (one per
/// distinct audio).
pub(crate) async fn tracks_left(pool: &SqlitePool, library_id: &str) -> Result<i64, String> {
    sqlx::query_scalar(&format!("SELECT COUNT(DISTINCT t.audio_hash) {LIBRARY_TRACKS} AND {UNTRIED}"))
        .bind(FINGERPRINT_VERSION)
        .bind(library_id)
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())
}

/// One track (one audio hash) the job still owes something.
struct Item {
    track_id: i64,
    audio_hash: String,
    /// The track's length in seconds as scanned — the lookup's duration when
    /// the container doesn't state its own.
    runtime: Option<i64>,
    /// No usable print yet (none, an older version, an unreadable file).
    needs_print: bool,
    /// The stored print (bytes or legacy text — see print_text) and its
    /// duration, when only the lookup is owed.
    stored: Option<(Vec<u8>, Option<i64>)>,
    /// AcoustID has answered for it before (the answer is only old).
    answered: bool,
}

/// The tracks a run takes — one entry per hash, album order so the sidebar
/// line walks the library the way its grid does.
async fn work_list(pool: &SqlitePool, library_id: &str, work: Work) -> Result<Vec<Item>, String> {
    let which = match work {
        Work::New => UNTRIED.to_string(),
        Work::Again => format!(
            "NOT {UNTRIED}
             AND (f.status = 'unreadable'
                  OR (f.status = 'ok' AND (l.status <> 'ok'
                                           OR l.fetched_at < datetime('now', '-{LOOKUP_MAX_AGE_DAYS_BULK} days'))))"
        ),
    };
    let rows: Vec<(i64, String, Option<i64>, Option<Vec<u8>>, Option<i64>, bool, bool)> =
        sqlx::query_as(&format!(
            "SELECT t.id, t.audio_hash, t.runtime, f.fingerprint, f.duration,
                    (f.audio_hash IS NULL OR f.version < ?1 OR f.status <> 'ok'),
                    COALESCE(l.status = 'ok', 0)
             {LIBRARY_TRACKS} AND {which}
             ORDER BY me.parent_id, t.disc_number, t.track_number, t.id"
        ))
        .bind(FINGERPRINT_VERSION)
        .bind(library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(rows.len());
    for (track_id, audio_hash, runtime, fingerprint, duration, needs_print, answered) in rows {
        if !seen.insert(audio_hash.clone()) {
            continue;
        }
        let needs_print = needs_print || fingerprint.is_none();
        out.push(Item {
            track_id,
            audio_hash,
            runtime,
            needs_print,
            stored: if needs_print { None } else { fingerprint.map(|f| (f, duration)) },
            answered,
        });
    }
    Ok(out)
}

/// "Artist — Track" for the sidebar line: main credit first, track_meta's
/// display artist as the fallback, bare title when neither exists.
async fn track_byline(pool: &SqlitePool, track_id: i64) -> Option<String> {
    let row: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT t.title,
                COALESCE((SELECT tc.name FROM track_credit tc
                          WHERE tc.track_id = t.id ORDER BY tc.position LIMIT 1),
                         (SELECT tm.artist_name FROM track_meta tm
                          WHERE tm.track_id = t.id))
         FROM track t WHERE t.id = ?",
    )
    .bind(track_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    row.map(|(title, artist)| match artist {
        Some(a) if !a.trim().is_empty() => format!("{a} \u{2014} {title}"),
        _ => title,
    })
}

// ── Job ───────────────────────────────────────────────────────────────────

/// The Metadata page's "Run fingerprinting": refused when the library is
/// offline, otherwise the same job a scan ends with (a no-op reattach when
/// it's already running).
#[tauri::command]
pub async fn acoustid_start(
    app: AppHandle,
    state: State<'_, AppState>,
    library_id: String,
) -> Result<(), String> {
    if !crate::commands::library_online_metadata(&state.app_db, &library_id).await? {
        return Err("Online metadata is off for this library".to_string());
    }
    start_job(&app, state.app_db.clone(), library_id, Work::New).await?;
    Ok(())
}

/// A full scan just finished: fingerprint whatever it left untried, or,
/// when that's nothing, have another go at what failed or grew old.
/// Fire-and-forget — the scan's caller has nothing to wait for.
pub(crate) fn start_after_scan(app: &AppHandle, pool: SqlitePool, library_id: String) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let started = async {
            if !crate::commands::library_online_metadata(&pool, &library_id).await? {
                return Ok(());
            }
            if !start_job(&app, pool.clone(), library_id.clone(), Work::New).await? {
                start_job(&app, pool, library_id, Work::Again).await?;
            }
            Ok::<(), String>(())
        }
        .await;
        if let Err(e) = started {
            eprintln!("[acoustid] couldn't start after scan: {e}");
        }
    });
}

/// Ask AcoustID again for an album's tracks whose answer is older than
/// `max_age_days` (or failed last time), before the pass decides on it.
/// Paced like the job; a failure keeps the old answer. Returns how many
/// were re-asked.
pub(crate) async fn refresh_album_lookups(
    pool: &SqlitePool,
    album_id: i64,
    max_age_days: i64,
) -> Result<usize, String> {
    let rows: Vec<(String, Vec<u8>, Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT DISTINCT t.audio_hash, f.fingerprint, f.duration, t.runtime
         FROM track t
         JOIN media_entry me ON me.id = t.id
         JOIN audio_fingerprint f ON f.audio_hash = t.audio_hash AND f.status = 'ok'
         JOIN acoustid_lookup l ON l.audio_hash = t.audio_hash
         WHERE me.parent_id = ?
           AND (l.status <> 'ok' OR l.fetched_at < datetime('now', ?))",
    )
    .bind(album_id)
    .bind(format!("-{max_age_days} days"))
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    if rows.is_empty() {
        return Ok(0);
    }
    let client = acoustid_client()?;
    let mut asked = 0usize;
    for (hash, print, duration, runtime) in rows {
        let duration = duration.or(runtime).unwrap_or(0);
        match lookup(&client, &print_text(&print), duration).await {
            Ok(results) => {
                store_lookup(pool, &hash, &results).await?;
                asked += 1;
            }
            Err(LookupError::Fatal(m)) => return Err(m),
            Err(e) => {
                eprintln!("[acoustid] re-ask {hash}: {}", e.message());
                // Transient: the old answer stands; the next pass tries again.
            }
        }
    }
    Ok(asked)
}

/// Drop every fingerprint row no track in any library carries: a deleted
/// library's, vanished or re-encoded files'. Returns the prints removed.
pub(crate) async fn forget_unused(pool: &SqlitePool) -> Result<u64, String> {
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let mut removed = 0u64;
    for table in ["acoustid_group", "acoustid_recording", "acoustid_lookup", "audio_fingerprint"] {
        let n = sqlx::query(&format!(
            "DELETE FROM {table}
             WHERE audio_hash NOT IN (SELECT audio_hash FROM track WHERE audio_hash IS NOT NULL)"
        ))
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?
        .rows_affected();
        if table == "audio_fingerprint" {
            removed = n;
        }
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(removed)
}

/// What Settings shows: prints stored, how many no library uses, and the
/// space they take (estimated from row sizes — close enough to decide).
#[derive(Serialize)]
pub struct FingerprintStorage {
    pub stored: i64,
    pub unused: i64,
    pub bytes: i64,
}

#[tauri::command]
pub async fn acoustid_storage(state: State<'_, AppState>) -> Result<FingerprintStorage, String> {
    let pool = &state.app_db;
    let (stored, unused, print_bytes): (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*),
                SUM(audio_hash NOT IN (SELECT audio_hash FROM track WHERE audio_hash IS NOT NULL)),
                COALESCE(SUM(LENGTH(fingerprint)), 0)
         FROM audio_fingerprint",
    )
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    let (lookups, json_bytes): (i64, i64) =
        sqlx::query_as("SELECT COUNT(*), COALESCE(SUM(LENGTH(results_json)), 0) FROM acoustid_lookup")
            .fetch_one(pool)
            .await
            .map_err(|e| e.to_string())?;
    let (recordings,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM acoustid_recording")
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())?;
    let (groups,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM acoustid_group")
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())?;
    // Per-row overheads measured on the dev DB (2026-10-20).
    let bytes = print_bytes + stored * 64 + json_bytes + lookups * 64 + recordings * 200 + groups * 120;
    Ok(FingerprintStorage { stored, unused, bytes })
}

#[tauri::command]
pub async fn acoustid_forget_unused(state: State<'_, AppState>) -> Result<u64, String> {
    forget_unused(&state.app_db).await
}

/// Is the library being fingerprinted right now? Work::New only — the
/// re-check holds nothing up.
pub(crate) fn is_running(library_id: &str) -> bool {
    crate::jobs::is_running(&Work::New.job_id(library_id))
}

/// Register and spawn the job for everything `work` covers.
/// Ok(false) = nothing to do; Ok(true) = running (started now or already).
pub(crate) async fn start_job(
    app: &AppHandle,
    pool: SqlitePool,
    library_id: String,
    work: Work,
) -> Result<bool, String> {
    let mut items = work_list(&pool, &library_id, work).await?;
    if items.is_empty() {
        return Ok(false);
    }
    let Some(job) = crate::jobs::start(
        app,
        work.job_id(&library_id),
        work.kind(),
        work.label(),
        Some(library_id.clone()),
        items.len(),
    ) else {
        return Ok(true); // already running — reattach
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // Rows written before 2026-10-20 kept AcoustID's whole answer; the
        // column is unused now. Nulled here, once, idempotently — no
        // migration, and nothing a job run has to wait on.
        let _ = sqlx::query("UPDATE acoustid_lookup SET results_json = NULL WHERE results_json IS NOT NULL")
            .execute(&pool)
            .await;
        let outcome = async {
            // A scan that lands during the run brings files its own start
            // found this job already running for — so the list is read again
            // until it holds nothing this run hasn't been through.
            let mut been: HashSet<String> = HashSet::new();
            while !items.is_empty() {
                been.extend(items.iter().map(|i| i.audio_hash.clone()));
                run(&pool, &library_id, std::mem::take(&mut items), &job).await?;
                if job.cancelled() {
                    break;
                }
                // The prints just landed can answer open "which album is
                // this?" cards without a request — unless a pass is on,
                // which does the same as it reaches them.
                if !crate::music_mb::pass_running() {
                    if let Err(e) =
                        crate::music_mb::settle_cards_by_fingerprints(&app, &pool, &library_id).await
                    {
                        eprintln!("[acoustid] settling cards: {e}");
                    }
                }
                items = work_list(&pool, &library_id, work).await?;
                items.retain(|i| !been.contains(&i.audio_hash));
            }
            Ok::<(), String>(())
        }
        .await;
        if let Err(error) = outcome {
            let _ = app.emit(
                "music-job-failed",
                serde_json::json!({
                    "libraryId": library_id,
                    "jobId": work.job_id(&library_id),
                    "label": work.title(),
                    "error": error,
                }),
            );
        }
        // Cancelled: a pass queued behind it is dropped with it — they chose
        // to decide when. A job that failed leaves the pass queued; it's
        // still waiting for the rest.
        if work == Work::New && job.cancelled() {
            if let Err(e) = crate::pass_gate::set_queued(&pool, &library_id, false).await {
                eprintln!("[acoustid] {e}");
            }
        }
        // Off the registry first, so whoever asks next sees it finished.
        job.finish();
        let _ = app.emit("acoustid-done", serde_json::json!({ "libraryId": library_id }));
        crate::pass_gate::check_queued();
    });
    Ok(true)
}

/// An item's first stage, under way.
enum Decode {
    /// Nothing to decode: the print is stored and only the lookup is owed.
    Stored,
    Running(tauri::async_runtime::JoinHandle<Result<Print, PrintError>>),
    /// The file is in none of the library's folders.
    Missing,
}

async fn prepare(pool: &SqlitePool, item: Item) -> (Item, Decode) {
    if !item.needs_print {
        return (item, Decode::Stored);
    }
    let decode = match crate::music_player::fresh_track_path(pool, item.track_id).await {
        // (A server library's track has no file here to decode.)
        Some(abs) if !crate::remote::is_locator(&abs) => {
            Decode::Running(tauri::async_runtime::spawn_blocking(move || {
                compute_fingerprint(Path::new(&abs), PRINT_SECONDS)
            }))
        }
        _ => Decode::Missing,
    };
    (item, decode)
}

/// The library folder that can't be reached right now, if one can't — asked
/// when a file couldn't be read, to tell a lost file from a lost drive.
async fn folder_out_of_reach(pool: &SqlitePool, library_id: &str) -> Result<Option<String>, String> {
    let bases = crate::music_edit::library_bases(pool, library_id).await?;
    tauri::async_runtime::spawn_blocking(move || {
        crate::music::unreachable_folder(&bases).map(|p| p.display().to_string())
    })
    .await
    .map_err(|e| e.to_string())
}

/// How many lookups in a row may fail on the service before the job gives
/// up. Those it asked count as tried; the pass re-asks them for the albums
/// it decides on, and so does the next scan's re-check.
const MAX_TRANSIENT_STREAK: u32 = 5;

/// The walk: decode → store → look up → store, with the next decode started
/// before the lookup so the disk works while the request clock runs. Every
/// item it gets to ends up tried, whatever came of it.
async fn run(
    pool: &SqlitePool,
    library_id: &str,
    items: Vec<Item>,
    job: &crate::jobs::JobHandle,
) -> Result<(), String> {
    let client = acoustid_client()?;
    let total = items.len();
    let mut done = 0usize;
    let mut transient_streak = 0u32;
    let mut iter = items.into_iter();
    let mut next = match iter.next() {
        Some(item) => Some(prepare(pool, item).await),
        None => None,
    };
    while let Some((item, decode)) = next.take() {
        if job.cancelled() {
            break;
        }
        let byline = track_byline(pool, item.track_id).await;
        job.progress(done, total, byline.clone());
        // The print to look up, once this item's stage 1 is settled.
        let decoded: Option<Result<Print, PrintError>> = match decode {
            Decode::Stored => None,
            Decode::Missing => Some(Err(PrintError::Unreadable("the file is gone".to_string()))),
            Decode::Running(handle) => Some(match handle.await {
                Ok(result) => result,
                // A file the decoder can't survive is that file's problem.
                Err(tauri::Error::JoinError(e)) if e.is_panic() => {
                    Err(PrintError::Undecodable("the decoder crashed on it".to_string()))
                }
                Err(e) => return Err(format!("fingerprint task failed: {e}")),
            }),
        };
        let print: Option<(String, i64)> = match decoded {
            Some(Ok(p)) => {
                let duration = p.duration.or(item.runtime).unwrap_or(0);
                store_print(pool, &item.audio_hash, &p, item.runtime).await?;
                Some((base64_url(&p.bytes), duration))
            }
            Some(Err(e)) => {
                if matches!(e, PrintError::Unreadable(_)) {
                    // One file gone is one file. The whole folder gone is a
                    // drive that isn't there: stop, with the rest untried.
                    if let Some(folder) = folder_out_of_reach(pool, library_id).await? {
                        return Err(format!(
                            "Can't reach {folder}. Check that the drive or network share is connected, then run fingerprinting again."
                        ));
                    }
                }
                eprintln!("[acoustid] {}: {}", item.audio_hash, e.message());
                store_no_print(pool, &item.audio_hash, &e).await?;
                None
            }
            None => item
                .stored
                .as_ref()
                .map(|(f, d)| (print_text(f), d.or(item.runtime).unwrap_or(0))),
        };
        // Stage 1 of the next item overlaps this item's lookup.
        next = match iter.next() {
            Some(it) => Some(prepare(pool, it).await),
            None => None,
        };
        if let Some((fingerprint, duration)) = print {
            match lookup(&client, &fingerprint, duration).await {
                Ok(results) => {
                    store_lookup(pool, &item.audio_hash, &results).await?;
                    if !item.answered && results.iter().any(|r| !r.recordings.is_empty()) {
                        unhear_albums(pool, &item.audio_hash).await?;
                    }
                    transient_streak = 0;
                }
                Err(e) => {
                    // An old answer outlives a failed re-ask.
                    if !item.answered {
                        store_lookup_error(pool, &item.audio_hash, e.message()).await?;
                    }
                    match e {
                        LookupError::Item(_) => {}
                        LookupError::Transient(m) => {
                            transient_streak += 1;
                            if transient_streak >= MAX_TRANSIENT_STREAK {
                                return Err(format!("AcoustID isn't answering: {m}"));
                            }
                        }
                        LookupError::Fatal(m) => return Err(m),
                    }
                }
            }
        }
        done += 1;
        job.progress(done, total, byline);
    }
    Ok(())
}

// ── Evidence ──────────────────────────────────────────────────────────────
// What the prints say about an album, for the matcher. A track votes with
// the recordings AcoustID returned for it; a release group is supported by
// every track with a recording on it. The verdict below is deliberately
// strict — a fingerprint majority settles a question, a plurality asks it.

/// A result this far below the track's best is a weaker print cluster (a
/// remix, a radio edit linked to the same print) and doesn't vote.
const SCORE_FLOOR: f64 = 0.5;
const SCORE_BELOW_BEST: f64 = 0.1;

#[derive(Default, Debug, Clone)]
pub(crate) struct GroupSupport {
    pub title: Option<String>,
    pub kind: Option<String>,
    /// The album's tracks with a recording on this group.
    pub tracks: HashSet<i64>,
}

/// The fingerprints' account of one album.
#[derive(Default, Debug, Clone)]
pub(crate) struct AlbumEvidence {
    /// Tracks the job can print (they carry an audio hash).
    pub printable: usize,
    /// Of those, tracks the job hasn't tried yet.
    pub waiting: usize,
    /// Tracks AcoustID returned at least one recording for.
    pub identified: usize,
    /// Voting recording ids per track.
    pub recordings: HashMap<i64, Vec<String>>,
    /// Release group → its support.
    pub groups: HashMap<String, GroupSupport>,
}

impl AlbumEvidence {
    /// Support for one group, in tracks.
    pub fn support(&self, group_id: &str) -> usize {
        self.groups.get(group_id).map(|g| g.tracks.len()).unwrap_or(0)
    }

    /// Groups by support, strongest first (ties by id, for a stable order).
    pub fn ranked(&self) -> Vec<(&str, usize)> {
        let mut v: Vec<(&str, usize)> =
            self.groups.iter().map(|(id, g)| (id.as_str(), g.tracks.len())).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        v
    }
}

/// What the vote reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// No identified track, or too few of the album's tracks identified to
    /// speak for it — nothing to say.
    Silent,
    /// One group carries the album.
    Decided(String),
    /// Several groups fit, or none convincingly.
    Open,
}

/// A group is decided when at least three quarters of the identified
/// tracks sit on it, no other group holds half as many, and the identified
/// tracks are at least half the album — the rest is a question.
pub(crate) fn decide(ev: &AlbumEvidence) -> Verdict {
    if ev.identified == 0 || ev.identified * 2 < ev.printable {
        return Verdict::Silent;
    }
    let ranked = ev.ranked();
    let Some(&(top, s1)) = ranked.first() else { return Verdict::Silent };
    let s2 = ranked.get(1).map(|r| r.1).unwrap_or(0);
    if s1 * 4 >= ev.identified * 3 && s2 * 2 <= s1 {
        Verdict::Decided(top.to_string())
    } else {
        Verdict::Open
    }
}

/// The same vote restricted to a candidate set — the title search's
/// credible groups. A group that was never a candidate (a greatest-hits
/// compilation carrying the same recordings) can't block the match: the
/// title already ruled it out. With no candidates the whole field votes
/// (`decide`), since nothing narrowed it.
///
/// `fitting` = the candidates whose title is the album's (the caller's
/// title rule), for the tie-breakers below: a box set or compilation
/// carrying every recording of the album ties it exactly, and the title
/// is what tells them apart.
pub(crate) fn decide_among(ev: &AlbumEvidence, candidates: &[&str], fitting: &[&str]) -> Verdict {
    if candidates.is_empty() {
        return decide(ev);
    }
    if ev.identified == 0 || ev.identified * 2 < ev.printable {
        return Verdict::Silent;
    }
    let mut ranked: Vec<(&str, usize)> = candidates.iter().map(|c| (*c, ev.support(c))).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let (top, s1) = ranked[0];
    let s2 = ranked.get(1).map(|r| r.1).unwrap_or(0);
    let strong = s1 > 0 && s1 * 4 >= ev.identified * 3;
    if !strong {
        return Verdict::Open;
    }
    if s2 * 2 <= s1 {
        return Verdict::Decided(top.to_string());
    }
    // Tie-breaker 1: several candidates share the top support (the album
    // and the box holding it); exactly one of them has the album's title.
    let tied: Vec<&str> = ranked.iter().filter(|r| r.1 == s1).map(|r| r.0).collect();
    if tied.len() > 1 {
        let named: Vec<&str> = tied.iter().copied().filter(|c| fitting.contains(c)).collect();
        if let [one] = named.as_slice() {
            return Verdict::Decided(one.to_string());
        }
        return Verdict::Open;
    }
    // Tie-breaker 2: the top candidate holds EVERY identified track and the
    // runner-up holds fewer ("Ace of Spades" 15 of 15 over a 13) — unless
    // some other candidate is the one carrying the album's title.
    if s1 == ev.identified && ev.identified >= 3 && s2 < s1 && (fitting.is_empty() || fitting.contains(&top))
    {
        return Verdict::Decided(top.to_string());
    }
    Verdict::Open
}

/// The voting recording ids of some tracks (the score rule applied), for
/// the pairing witness: ours → MB's track recording id.
pub(crate) async fn track_recordings(
    pool: &SqlitePool,
    track_ids: &[i64],
) -> Result<HashMap<i64, Vec<String>>, String> {
    let mut out = HashMap::new();
    for &id in track_ids {
        let Some((hash,)) = sqlx::query_as::<_, (Option<String>,)>("SELECT audio_hash FROM track WHERE id = ?")
            .bind(id)
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?
        else {
            continue;
        };
        let Some(hash) = hash else { continue };
        let recs = voting_recordings(pool, &hash).await?;
        if !recs.is_empty() {
            out.insert(id, recs.into_iter().map(|(r, _)| r).collect());
        }
    }
    Ok(out)
}

/// A print's recordings that get a vote: score at the floor and within a
/// step of the print's best result.
async fn voting_recordings(pool: &SqlitePool, audio_hash: &str) -> Result<Vec<(String, f64)>, String> {
    let rows: Vec<(String, f64)> = sqlx::query_as(
        "SELECT recording_id, score FROM acoustid_recording WHERE audio_hash = ? ORDER BY score DESC",
    )
    .bind(audio_hash)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let best = rows.first().map(|(_, s)| *s).unwrap_or(0.0);
    Ok(rows
        .into_iter()
        .filter(|(_, s)| *s >= SCORE_FLOOR && *s >= best - SCORE_BELOW_BEST)
        .collect())
}

/// Everything the fingerprints say about an album (every release of it).
pub(crate) async fn album_evidence(pool: &SqlitePool, album_id: i64) -> Result<AlbumEvidence, String> {
    let tracks: Vec<(i64, String, bool)> = sqlx::query_as(&format!(
        "SELECT t.id, t.audio_hash, {UNTRIED}
         FROM track t
         JOIN media_entry me ON me.id = t.id
         LEFT JOIN audio_fingerprint f ON f.audio_hash = t.audio_hash
         LEFT JOIN acoustid_lookup l ON l.audio_hash = t.audio_hash
         WHERE me.parent_id = ?2 AND t.audio_hash IS NOT NULL"
    ))
    .bind(FINGERPRINT_VERSION)
    .bind(album_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut ev = AlbumEvidence { printable: tracks.len(), ..Default::default() };
    for (track_id, hash, waiting) in tracks {
        if waiting {
            ev.waiting += 1;
            continue;
        }
        let recs = voting_recordings(pool, &hash).await?;
        if recs.is_empty() {
            continue;
        }
        ev.identified += 1;
        for (recording_id, _) in &recs {
            let groups: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT release_group_id, title, kind FROM acoustid_group
                 WHERE audio_hash = ? AND recording_id = ?",
            )
            .bind(&hash)
            .bind(recording_id)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
            for (group_id, title, kind) in groups {
                let g = ev.groups.entry(group_id).or_default();
                if g.title.is_none() {
                    g.title = title;
                    g.kind = kind;
                }
                g.tracks.insert(track_id);
            }
        }
        ev.recordings.insert(track_id, recs.into_iter().map(|(r, _)| r).collect());
    }
    Ok(ev)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::music::tests::names_library;

    /// An album of the test library 'lib1' with one track per audio hash.
    pub(crate) async fn album_of(pool: &SqlitePool, title: &str, hashes: &[&str]) -> i64 {
        async fn entry(pool: &SqlitePool, parent: Option<i64>, kind: &str) -> i64 {
            sqlx::query(
                "INSERT INTO media_entry (library_id, parent_id, entry_type_id)
                 VALUES ('lib1', ?, (SELECT id FROM media_entry_type WHERE name = ?))",
            )
            .bind(parent)
            .bind(kind)
            .execute(pool)
            .await
            .unwrap()
            .last_insert_rowid()
        }
        let album = entry(pool, None, "album").await;
        sqlx::query("INSERT INTO album (id, title, folder_path) VALUES (?, ?, ?)")
            .bind(album)
            .bind(title)
            .bind(title)
            .execute(pool)
            .await
            .unwrap();
        for (i, hash) in hashes.iter().enumerate() {
            let track = entry(pool, Some(album), "track").await;
            sqlx::query("INSERT INTO track (id, title, file_path, track_number, audio_hash) VALUES (?, ?, ?, ?, ?)")
                .bind(track)
                .bind(format!("Track {}", i + 1))
                .bind(format!("{title}/{}.flac", i + 1))
                .bind(i as i64 + 1)
                .bind(hash)
                .execute(pool)
                .await
                .unwrap();
        }
        album
    }

    /// AcoustID's answer naming one recording.
    fn named(recording: &str) -> Vec<LookupResult> {
        vec![LookupResult {
            id: "ac".to_string(),
            score: 0.9,
            recordings: vec![LookupRecording {
                id: recording.to_string(),
                title: None,
                duration: None,
                artists: Vec::new(),
                releasegroups: Vec::new(),
            }],
        }]
    }

    async fn hashes(pool: &SqlitePool, work: Work) -> Vec<String> {
        work_list(pool, "lib1", work).await.unwrap().into_iter().map(|i| i.audio_hash).collect()
    }

    /// Every track counts as done once it has been tried, whatever came of
    /// it — a file that can't be printed must not hold the matching pass up.
    #[tokio::test]
    async fn a_track_is_left_until_it_has_been_tried() {
        let (dir, pool) = names_library("tried").await;
        let all = ["answered", "refused", "old", "silent", "lost", "print-only", "outdated", "new", "new"];
        let album = album_of(&pool, "A", &all).await;
        // A sound and another library's track are nobody's to fingerprint here.
        let sounds = album_of(&pool, "Sounds", &["rain"]).await;
        sqlx::query("INSERT INTO sound_album (album_id) VALUES (?)").bind(sounds).execute(&pool).await.unwrap();

        // Nothing tried: one per distinct audio.
        assert_eq!(tracks_left(&pool, "lib1").await.unwrap(), 8);
        assert_eq!(hashes(&pool, Work::New).await.len(), 8);
        assert!(hashes(&pool, Work::Again).await.is_empty());
        assert_eq!(album_evidence(&pool, album).await.unwrap().waiting, 9);

        let print = Print { bytes: vec![1, 2, 3], duration: Some(100) };
        for h in ["answered", "refused", "old", "print-only", "outdated"] {
            store_print(&pool, h, &print, None).await.unwrap();
        }
        store_lookup(&pool, "answered", &named("r1")).await.unwrap();
        store_lookup_error(&pool, "refused", "AcoustID error 3").await.unwrap();
        store_lookup(&pool, "old", &named("r2")).await.unwrap();
        store_lookup(&pool, "outdated", &named("r3")).await.unwrap();
        store_no_print(&pool, "silent", &PrintError::Undecodable(String::new())).await.unwrap();
        store_no_print(&pool, "lost", &PrintError::Unreadable(String::new())).await.unwrap();
        sqlx::query("UPDATE acoustid_lookup SET fetched_at = datetime('now', '-200 days') WHERE audio_hash = 'old'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE audio_fingerprint SET version = version - 1 WHERE audio_hash = 'outdated'")
            .execute(&pool)
            .await
            .unwrap();

        // Left: a print AcoustID was never asked about, one by an older
        // version, and the file never touched.
        assert_eq!(hashes(&pool, Work::New).await, ["print-only", "outdated", "new"]);
        assert_eq!(tracks_left(&pool, "lib1").await.unwrap(), 3);
        assert_eq!(album_evidence(&pool, album).await.unwrap().waiting, 4, "both copies of the new one");
        // Worth another go, but nothing waits for them. The file that holds
        // no audio is settled.
        assert_eq!(hashes(&pool, Work::Again).await, ["refused", "old", "lost"]);

        let again = work_list(&pool, "lib1", Work::Again).await.unwrap();
        let of = |h: &str| again.iter().find(|i| i.audio_hash == h).unwrap();
        assert!(of("lost").needs_print && of("lost").stored.is_none(), "read again from the file");
        assert!(!of("refused").needs_print && of("refused").stored.is_some(), "only asked again");
        assert!(of("old").answered && !of("refused").answered);

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The pass marks an album once it has heard its prints. A track named
    /// only later takes the mark off its albums, and off no others.
    #[tokio::test]
    async fn a_first_answer_reopens_the_album() {
        let (dir, pool) = names_library("reopen").await;
        let a = album_of(&pool, "A", &["x", "y"]).await;
        let b = album_of(&pool, "B", &["z"]).await;
        let copy = album_of(&pool, "Copy", &["x"]).await;
        for id in [a, b, copy] {
            sqlx::query("INSERT INTO mb_derive_exhausted (entity_id, evidence_key) VALUES (?, ?), (?, 'other')")
                .bind(id)
                .bind(HEARD_KEY)
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
        }
        unhear_albums(&pool, "x").await.unwrap();
        let left: Vec<(i64, String)> =
            sqlx::query_as("SELECT entity_id, evidence_key FROM mb_derive_exhausted ORDER BY entity_id, evidence_key")
                .fetch_all(&pool)
                .await
                .unwrap();
        let other = |id: i64| (id, "other".to_string());
        assert_eq!(left, [other(a), (b, HEARD_KEY.to_string()), other(b), other(copy)]);

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_file_is_told_from_one_without_audio() {
        let dir = std::env::temp_dir().join(format!("wr-print-errors-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let gone = compute_fingerprint(&dir.join("gone.flac"), PRINT_SECONDS);
        assert!(matches!(gone, Err(PrintError::Unreadable(_))));
        let text = dir.join("text.flac");
        std::fs::write(&text, "not a song").unwrap();
        assert!(matches!(compute_fingerprint(&text, PRINT_SECONDS), Err(PrintError::Undecodable(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// fpcalc as Picard installs it — the reference implementation. The
    /// test skips without it or without the dev library.
    const FPCALC: &str = r"C:\Program Files\MusicBrainz Picard\fpcalc.exe";

    fn find_audio(dir: &Path, ext: &str, depth: usize) -> Option<std::path::PathBuf> {
        let mut dirs = Vec::new();
        for e in std::fs::read_dir(dir).ok()?.flatten() {
            let p = e.path();
            if p.is_dir() {
                dirs.push(p);
            } else if p
                .extension()
                .and_then(|x| x.to_str())
                .map(|x| x.eq_ignore_ascii_case(ext))
                .unwrap_or(false)
            {
                return Some(p);
            }
        }
        if depth == 0 {
            return None;
        }
        dirs.into_iter().find_map(|d| find_audio(&d, ext, depth - 1))
    }

    #[derive(Deserialize)]
    struct FpcalcRaw {
        duration: f64,
        fingerprint: Vec<i64>,
    }

    #[derive(Deserialize)]
    struct FpcalcText {
        fingerprint: String,
    }

    fn fpcalc(file: &Path, raw: bool) -> Option<String> {
        let mut cmd = std::process::Command::new(FPCALC);
        if raw {
            cmd.arg("-raw");
        }
        let out = cmd.arg("-json").arg(file).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).to_string())
    }

    /// The compressor + base64 must reproduce fpcalc's text form exactly
    /// from fpcalc's own raw print — that's the string AcoustID receives.
    /// Our raw print, from our decode + resampler, must agree with fpcalc's
    /// to within a few percent of bits (AcoustID's index tolerates far
    /// more; the resamplers differ in their filters).
    fn check(file: &Path) {
        let raw: FpcalcRaw = serde_json::from_str(&fpcalc(file, true).expect("fpcalc -raw")).unwrap();
        let text: FpcalcText = serde_json::from_str(&fpcalc(file, false).expect("fpcalc")).unwrap();
        let reference: Vec<u32> = raw.fingerprint.iter().map(|v| *v as u32).collect();

        let config = Configuration::preset_test2();
        let encoded = base64_url(&FingerprintCompressor::from(&config).compress(&reference));
        assert_eq!(encoded, text.fingerprint, "compressed form differs from fpcalc for {}", file.display());

        let ours = compute_fingerprint(file, PRINT_SECONDS).expect("decode");
        // The raw print isn't kept by compute_fingerprint; a second decode
        // through the same steps measures the agreement.
        let ours_raw = raw_fingerprint(file);
        let len = ours_raw.len().min(reference.len());
        assert!(len > 0, "no print");
        assert!(
            (ours_raw.len() as i64 - reference.len() as i64).abs() <= 2,
            "print length {} vs fpcalc {}",
            ours_raw.len(),
            reference.len()
        );
        let differing: u32 = ours_raw[..len]
            .iter()
            .zip(&reference[..len])
            .map(|(a, b)| (a ^ b).count_ones())
            .sum();
        let rate = differing as f64 / (len as f64 * 32.0);
        eprintln!(
            "{}: {} items, bit error rate {:.3}%, duration ours {:?} fpcalc {}",
            file.display(),
            len,
            rate * 100.0,
            ours.duration,
            raw.duration
        );
        assert!(rate < 0.05, "bit error rate {:.2}% vs fpcalc", rate * 100.0);
        if let Some(d) = ours.duration {
            assert!((d as f64 - raw.duration).abs() <= 1.5, "duration {d} vs fpcalc {}", raw.duration);
        }
    }

    /// The raw (uncompressed) print by the same decode as compute_fingerprint.
    fn raw_fingerprint(path: &Path) -> Vec<u32> {
        let file = std::fs::File::open(path).unwrap();
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &Default::default(), &Default::default())
            .unwrap();
        let mut format = probed.format;
        let track = format.default_track().unwrap();
        let track_id = track.id;
        let mut decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &Default::default())
            .unwrap();
        let config = Configuration::preset_test2();
        let mut printer = Fingerprinter::new(&config);
        let mut started = false;
        let mut limit: u64 = 0;
        let mut fed: u64 = 0;
        let mut buf: Option<SampleBuffer<i16>> = None;
        let mut cap_seen = 0u64;
        while let Ok(packet) = format.next_packet() {
            if packet.track_id() != track_id {
                continue;
            }
            let Ok(decoded) = decoder.decode(&packet) else { continue };
            let spec = *decoded.spec();
            let nch = spec.channels.count().max(1);
            if !started {
                printer.start(spec.rate, nch as u32).unwrap();
                limit = u64::from(PRINT_SECONDS) * u64::from(spec.rate);
                started = true;
            }
            let cap = decoded.capacity() as u64;
            if buf.is_none() || cap > cap_seen {
                buf = Some(SampleBuffer::new(cap, spec));
                cap_seen = cap;
            }
            let b = buf.as_mut().unwrap();
            b.copy_interleaved_ref(decoded);
            let s = b.samples();
            let frames = (s.len() / nch) as u64;
            let take = frames.min(limit.saturating_sub(fed)) as usize;
            if take > 0 {
                printer.consume(&s[..take * nch]);
                fed += take as u64;
            }
            if fed >= limit {
                break;
            }
        }
        printer.finish();
        printer.fingerprint().to_vec()
    }

    #[test]
    fn fingerprints_agree_with_fpcalc() {
        let base = Path::new(r"A:\public\media\music");
        if !base.exists() || !Path::new(FPCALC).exists() {
            eprintln!("skipping: dev library or fpcalc not present");
            return;
        }
        let mut any = false;
        for ext in ["flac", "mp3"] {
            if let Some(file) = find_audio(base, ext, 3) {
                check(&file);
                any = true;
            }
        }
        assert!(any, "no audio file found to check");
    }

    fn evidence(printable: usize, votes: &[(&str, &[i64])]) -> AlbumEvidence {
        let mut ev = AlbumEvidence { printable, ..Default::default() };
        let mut identified: HashSet<i64> = HashSet::new();
        for (group, tracks) in votes {
            let g = ev.groups.entry((*group).to_string()).or_default();
            for t in *tracks {
                g.tracks.insert(*t);
                identified.insert(*t);
            }
        }
        ev.identified = identified.len();
        ev
    }

    #[test]
    fn a_majority_on_one_group_decides_and_a_split_asks() {
        // 12 tracks, all on A, half of them on a compilation B too.
        let ev = evidence(12, &[("A", &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]), ("B", &[1, 2, 3, 4, 5, 6])]);
        assert_eq!(decide(&ev), Verdict::Decided("A".to_string()));
        // Two groups carrying the same recordings (a box holding the album).
        let ev = evidence(12, &[("A", &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]), ("B", &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])]);
        assert_eq!(decide(&ev), Verdict::Open);
        // A single: its one track is on the single's group and the album's.
        let ev = evidence(1, &[("S", &[1]), ("A", &[1])]);
        assert_eq!(decide(&ev), Verdict::Open);
        // Only 3 of 12 tracks identified: not enough of the album speaks.
        let ev = evidence(12, &[("A", &[1, 2, 3])]);
        assert_eq!(decide(&ev), Verdict::Silent);
        // 9 of 12 on A and 4 on B: B is under half of A — decided.
        let ev = evidence(12, &[("A", &[1, 2, 3, 4, 5, 6, 7, 8, 9]), ("B", &[10, 11, 12, 1])]);
        assert_eq!(decide(&ev), Verdict::Decided("A".to_string()));
        assert_eq!(decide(&AlbumEvidence::default()), Verdict::Silent);
    }

    /// Per-file decode+print timings over a dozen files spread through the
    /// dev library (cold reads, mixed codecs) — the job's stage-1 cost on
    /// this build. Diagnostic: run with `-- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn time_fingerprints_across_the_library() {
        let base = Path::new(r"A:\public\media\music");
        if !base.exists() {
            eprintln!("skipping: dev library not mounted");
            return;
        }
        let mut files: Vec<std::path::PathBuf> = Vec::new();
        let Ok(artists) = std::fs::read_dir(base) else { return };
        for (i, a) in artists.flatten().enumerate() {
            if i % 40 != 7 {
                continue; // a stride through the library, not its head
            }
            for ext in ["flac", "mp3", "m4a"] {
                if let Some(f) = find_audio(&a.path(), ext, 3) {
                    files.push(f);
                }
            }
            if files.len() >= 12 {
                break;
            }
        }
        for f in &files {
            let size = std::fs::metadata(f).map(|m| m.len() / 1024).unwrap_or(0);
            let t = std::time::Instant::now();
            let r = compute_fingerprint(f, PRINT_SECONDS);
            eprintln!(
                "{:>5} ms  {:>7} KB  {}  {}",
                t.elapsed().as_millis(),
                size,
                if r.is_ok() { "ok " } else { "ERR" },
                f.display()
            );
        }
    }

    #[test]
    fn a_compilation_outside_the_candidates_cannot_block() {
        // "Me Against the World": every track on A, 12 of 15 on a
        // compilation C the title search never offered, 2 on a single S.
        let all: &[i64] = &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let ev = evidence(15, &[("A", all), ("C", &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]), ("S", &[1, 2])]);
        // The whole field: C rivals A.
        assert_eq!(decide(&ev), Verdict::Open);
        // Among the search's candidates (two same-named groups), A wins.
        assert_eq!(decide_among(&ev, &["A", "B"], &[]), Verdict::Decided("A".to_string()));
        // Two candidates carrying the same recordings, neither titled as
        // the album (or both): a question.
        let ev = evidence(15, &[("A", all), ("B", all)]);
        assert_eq!(decide_among(&ev, &["A", "B"], &[]), Verdict::Open);
        assert_eq!(decide_among(&ev, &["A", "B"], &["A", "B"]), Verdict::Open);
        // A candidate with no support at all decides nothing.
        let ev = evidence(15, &[("C", all)]);
        assert_eq!(decide_among(&ev, &["A", "B"], &[]), Verdict::Open);
        // No candidates: the whole-field rule.
        assert_eq!(decide_among(&ev, &[], &[]), Verdict::Decided("C".to_string()));
    }

    #[test]
    fn ties_break_on_the_title_and_on_holding_every_track() {
        let all: &[i64] = &[1, 2, 3, 4, 5, 6, 7, 8, 9];
        // "Abandoned Luncheonette" 9/9 against "The Atlantic Albums" 9/9:
        // the one titled as the album wins.
        let ev = evidence(9, &[("album", all), ("box", all), ("comp", &[1, 2, 3, 4, 5, 6, 7])]);
        assert_eq!(
            decide_among(&ev, &["album", "box", "comp"], &["album"]),
            Verdict::Decided("album".to_string())
        );
        // "Ace of Spades" ×4, all so titled: 15/15 over 13, 8, 2.
        let fifteen: &[i64] = &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let ev = evidence(
            15,
            &[("g15", fifteen), ("g13", &fifteen[..13]), ("g8", &fifteen[..8]), ("g2", &fifteen[..2])],
        );
        let c = ["g15", "g13", "g8", "g2"];
        assert_eq!(decide_among(&ev, &c, &c), Verdict::Decided("g15".to_string()));
        // ...but not when a DIFFERENT candidate carries the album's title.
        assert_eq!(decide_among(&ev, &c, &["g13"]), Verdict::Open);
        // Full support on the top with a close runner-up and no titles to
        // go on: the every-track rule still decides.
        assert_eq!(decide_among(&ev, &["g15", "g13"], &[]), Verdict::Decided("g15".to_string()));
        // A tie among three with two fitting titles stays open.
        let ev = evidence(9, &[("a", all), ("b", all), ("c", all)]);
        assert_eq!(decide_among(&ev, &["a", "b", "c"], &["a", "b"]), Verdict::Open);
    }

    #[test]
    fn stored_prints_read_back_in_either_form() {
        // Bytes (the algorithm id leads) → encoded; legacy text → as is.
        let bytes = vec![1u8, 0, 0, 3, 0xfb, 0xff, 0xbf];
        assert_eq!(print_text(&bytes), base64_url(&bytes));
        assert_eq!(print_text(b"AQADZkqSSEm2"), "AQADZkqSSEm2");
    }

    #[test]
    fn base64_is_url_safe_and_unpadded() {
        assert_eq!(base64_url(b""), "");
        assert_eq!(base64_url(b"f"), "Zg");
        assert_eq!(base64_url(b"fo"), "Zm8");
        assert_eq!(base64_url(b"foo"), "Zm9v");
        assert_eq!(base64_url(&[0xfb, 0xff, 0xbf]), "-_-_");
    }

    #[test]
    fn lookup_errors_parse() {
        let body = r#"{"status":"error","error":{"code":4,"message":"invalid API key"}}"#;
        let parsed: LookupResponse = serde_json::from_str(body).unwrap();
        assert_eq!(parsed.status, "error");
        assert_eq!(parsed.error.as_ref().and_then(|e| e.code), Some(4));
        let ok = r#"{"status":"ok","results":[{"id":"9ff43b6a-4f16-427c-93c2-92307ca505e0","score":0.97,
            "recordings":[{"id":"cd2e7c47-16f5-46c6-a37c-a1eb7bf599ff","title":"Lower Your Eyelids","duration":639,
                "artists":[{"id":"6d7b7cd4-254b-4c25-83f6-dd20f98ceacd","name":"M83"}],
                "releasegroups":[{"type":"Album","id":"ddaa2d4d-314e-3e7c-906d-0fb934e2c8d8","title":"Before the Dawn Heals Us"}]}]}]}"#;
        let parsed: LookupResponse = serde_json::from_str(ok).unwrap();
        assert_eq!(parsed.results.len(), 1);
        let rec = &parsed.results[0].recordings[0];
        assert_eq!(rec.releasegroups[0].kind.as_deref(), Some("Album"));
        assert_eq!(rec.artists[0].name.as_deref(), Some("M83"));
    }
}
