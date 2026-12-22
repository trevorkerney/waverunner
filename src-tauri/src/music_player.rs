//! Second, audio-only mpv instance for music playback.
//!
//! Lives behind the persistent now-playing bar: no wid, no video decoding, its
//! own event loop emitting `music-*` events so the video player's `mpv-*`
//! stream is untouched. The queue lives in the frontend — this side plays one
//! file at a time and reports progress/EOF.
//!
//! Play history: one `music_play` row per playback START (however brief),
//! written by `music_play_track`; the event loop keeps `played_secs` fresh and
//! flips `scrobbled` once the Last.fm rule trips (≥50% of the track or ≥4
//! minutes of ACCUMULATED listening, whichever comes first). Listening is
//! accumulated from small forward time-pos deltas — a seek is one large jump
//! and credits nothing, so skipping into a song doesn't count as having
//! listened up to that point. No resume for music — by design.
//!
//! Exclusivity with the video player is symmetric: starting either pauses the
//! other, nothing auto-resumes.

use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Emitter, Manager, State};

use crate::mpv::{self, MpvFormat, MpvHandle};
use crate::AppState;

// Real mpv_event_id values — the shared `mpv::event_id` module has several
// incorrect constants (see the note in player.rs).
const EV_START_FILE: u32 = 6;
const EV_END_FILE: u32 = 7;
const EV_FILE_LOADED: u32 = 8;

/// Auto quality (music_quality.rs): an original from a server that has sat
/// with an empty buffer this long is swapped for the reduced quality…
const STALL_WAIT: std::time::Duration = std::time::Duration::from_millis(3000);
/// …and so is one that hasn't opened after this long.
const LOAD_WAIT: std::time::Duration = std::time::Duration::from_secs(8);
/// How often the download speed of an original is read.
const SPEED_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// Scrobble once listened_secs ≥ min(duration * RATIO, CAP).
const SCROBBLE_RATIO: f64 = 0.5;
const SCROBBLE_CAP_SECS: f64 = 240.0;
/// How often the play-log row is refreshed during playback.
const LOG_WRITE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3);
/// A time-pos delta at or above this is a seek, not playback, and credits
/// nothing. Real ticks arrive many times a second; pauses just stop ticking.
const MAX_TICK_SECS: f64 = 2.0;

/// The music_play row being written for the current track.
struct PlayLog {
    row_id: i64,
    /// Seconds actually listened (sum of small forward deltas; seeks excluded).
    listened_secs: f64,
    /// Last observed time-pos, for delta computation. None until first tick.
    last_pos: Option<f64>,
    duration: f64,
    scrobbled: bool,
}

pub struct MusicInner {
    pub mpv: MpvHandle,
    pub shutdown: Arc<AtomicBool>,
    log: Mutex<Option<PlayLog>>,
    /// Unpause when the NEXT file finishes loading, not before. Unpausing at
    /// loadfile time resumes the still-current (old, paused) track for the few
    /// tens of ms until the swap — an audible blip of the previous song.
    unpause_on_load: AtomicBool,
    /// A stalled original is being swapped for the reduced quality right
    /// now (`rescue`) — one at a time.
    rescuing: AtomicBool,
    /// The file playing is a server's conversion (what the bar shows).
    reduced: AtomicBool,
}

// ---------------------------------------------------------------------------
// Cross-player exclusivity
// ---------------------------------------------------------------------------

/// Pause the music player if it exists (video started). Best-effort.
pub fn pause_music(state: &State<'_, AppState>) {
    if let Ok(guard) = state.music_player.lock() {
        if let Some(inner) = guard.as_ref() {
            let _ = inner.mpv.set_property_string("pause", "yes");
        }
    }
}

/// Pause the video player if it exists (music started). Best-effort.
fn pause_video(state: &State<'_, AppState>) {
    if let Ok(guard) = state.player.lock() {
        if let Some(inner) = guard.as_ref() {
            let _ = inner.mpv.set_property_string("pause", "yes");
        }
    }
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

fn build_music_mpv(app: &AppHandle, initial_volume: f64) -> Result<MpvHandle, String> {
    let search_dirs = crate::player::libmpv_search_dirs(app);
    let dir_refs: Vec<&std::path::Path> = search_dirs.iter().map(|p| p.as_path()).collect();
    let mpv = MpvHandle::new(&dir_refs)?;

    let volume = format!("{initial_volume}");
    for (k, v) in [
        ("vid", "no"),            // audio only — never decode video
        ("audio-display", "no"),  // embedded cover art isn't a video track
        ("force-window", "no"),
        ("osc", "no"),
        ("osd-level", "0"),
        ("input-default-bindings", "no"),
        ("input-vo-keyboard", "no"),
        ("keep-open", "yes"),     // hold at EOF; the frontend advances the queue
        ("idle", "yes"),
        ("gapless-audio", "weak"),
        // Server libraries play from http addresses: never hand one to the
        // youtube-dl hook when it fails to open — fail like a file would.
        ("ytdl", "no"),
        // Set BEFORE initialize so the very first samples already play at the
        // configured default — setting it after the first loadfile produced a
        // split second of mpv's own default (100%).
        ("volume", volume.as_str()),
    ] {
        let _ = mpv.set_option_string(k, v);
    }
    mpv.initialize()?;

    mpv.observe_property(1, "time-pos", MpvFormat::Double)?;
    mpv.observe_property(2, "duration", MpvFormat::Double)?;
    mpv.observe_property(4, "volume", MpvFormat::Double)?;
    mpv.observe_property(5, "mute", MpvFormat::Flag)?;
    mpv.observe_property(6, "eof-reached", MpvFormat::Flag)?;
    // The buffer ran dry on a stream (Auto quality's cue, see `rescue`).
    mpv.observe_property(7, "paused-for-cache", MpvFormat::Flag)?;
    Ok(mpv)
}

/// Get the live music player, creating it on first use at `initial_volume`
/// (the Settings → Audio Player default; only creation uses it — a live
/// instance keeps whatever the user set in the bar).
fn ensure_music_player(
    app: &AppHandle,
    state: &State<'_, AppState>,
    initial_volume: f64,
) -> Result<Arc<MusicInner>, String> {
    {
        let guard = state.music_player.lock().map_err(|e| e.to_string())?;
        if let Some(inner) = guard.as_ref() {
            return Ok(inner.clone());
        }
    }
    let mpv = build_music_mpv(app, initial_volume)?;
    let inner = Arc::new(MusicInner {
        mpv,
        shutdown: Arc::new(AtomicBool::new(false)),
        log: Mutex::new(None),
        unpause_on_load: AtomicBool::new(false),
        rescuing: AtomicBool::new(false),
        reduced: AtomicBool::new(false),
    });
    let mut guard = state.music_player.lock().map_err(|e| e.to_string())?;
    if let Some(existing) = guard.as_ref() {
        return Ok(existing.clone()); // lost a race — use the winner
    }
    let loop_inner = inner.clone();
    let loop_app = app.clone();
    std::thread::spawn(move || event_loop(&loop_app, loop_inner));
    *guard = Some(inner.clone());
    Ok(inner)
}

fn current_music(state: &State<'_, AppState>) -> Result<Arc<MusicInner>, String> {
    let guard = state.music_player.lock().map_err(|e| e.to_string())?;
    guard
        .as_ref()
        .cloned()
        .ok_or_else(|| "Music player not initialised".to_string())
}

async fn run_music<F, T>(inner: Arc<MusicInner>, f: F) -> Result<T, String>
where
    F: FnOnce(&MpvHandle) -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || f(&inner.mpv))
        .await
        .map_err(|e| e.to_string())?
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// Load and play one track, logging a play-history row for it. The frontend
/// owns the queue and calls this per track.
/// The track's CURRENT absolute path, if its row still exists and the file is
/// where the row says. None → caller falls back to its snapshot path.
/// (Also the waveform module's path resolver — same identity rules.)
pub(crate) async fn fresh_track_path(pool: &sqlx::SqlitePool, track_id: i64) -> Option<String> {
    let (library_id, rel): (String, String) = sqlx::query_as(
        "SELECT me.library_id, t.file_path FROM track t
         JOIN media_entry me ON me.id = t.id WHERE t.id = ?",
    )
    .bind(track_id)
    .fetch_optional(pool)
    .await
    .ok()??;
    // A server library's track: the stored path is a locator, current by
    // definition (remote::playable turns it into a stream address).
    if crate::remote::is_locator(&rel) {
        return Some(rel);
    }
    let bases: Vec<(String,)> = sqlx::query_as(
        "SELECT path FROM library_path WHERE library_id = ? AND kind IN ('music', 'sounds')
         ORDER BY sort_order, id",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .ok()?;
    bases
        .iter()
        .map(|(base,)| std::path::Path::new(base).join(&rel))
        .find(|p| p.exists())
        .map(|p| p.to_string_lossy().to_string())
}

#[tauri::command]
pub async fn music_play_track(
    app: AppHandle,
    state: State<'_, AppState>,
    track_id: i64,
    path: String,
) -> Result<(), String> {
    pause_video(&state);
    // The queue's snapshot path can be stale after a rescan moved files — the
    // track id is the identity, so prefer the row's current location and fall
    // back to the snapshot when the row (or the file itself) is gone.
    let path = fresh_track_path(&state.app_db, track_id)
        .await
        .unwrap_or(path);
    // A server library's track plays from a stream address, at the saved
    // quality; a file path comes back as it went in.
    let stream = crate::music_quality::stream(&state.app_db, &path).await?;
    if let Some(note) = &stream.note {
        let _ = app.emit("music-quality-note", note);
    }
    let path = stream.url;
    // Startup default from Settings → Audio Player (0–100, default 50).
    let initial_volume: f64 = sqlx::query_as::<_, (String,)>(
        "SELECT value FROM settings WHERE key = 'music_default_volume'",
    )
    .fetch_optional(&state.app_db)
    .await
    .map_err(|e| e.to_string())?
    .and_then(|(v,)| v.parse::<f64>().ok())
    .map(|v| v.clamp(0.0, 100.0))
    .unwrap_or(50.0);
    let inner = ensure_music_player(&app, &state, initial_volume)?;

    // Play-event row first — every start counts, even a one-second one. A
    // track whose DB row died (deleted mid-rescan) still PLAYS from the
    // snapshot path — the FK insert just can't land, so it logs nothing.
    let log = match sqlx::query("INSERT INTO music_play (track_id) VALUES (?)")
        .bind(track_id)
        .execute(&state.app_db)
        .await
    {
        Ok(res) => Some(PlayLog {
            row_id: res.last_insert_rowid(),
            listened_secs: 0.0,
            last_pos: None,
            duration: 0.0,
            scrobbled: false,
        }),
        Err(_) => None,
    };
    *inner.log.lock().map_err(|e| e.to_string())? = log;

    let presence_pool = state.app_db.clone();
    tauri::async_runtime::spawn(crate::discord_presence::music_started(presence_pool, track_id));

    // CD pre-emphasis: a rip that kept it plays through mpv's de-emphasis
    // filter (its release's cue sheet, or the user's word, says so).
    let de_emphasize = crate::music::track_pre_emphasis(&state.app_db, track_id).await;

    // Flag BEFORE the loadfile so the event thread can't see the new file's
    // FileLoaded first. The unpause itself happens there — never here, where
    // it would resume the outgoing (possibly paused) track for a moment.
    inner.unpause_on_load.store(true, Ordering::SeqCst);
    let loaded = run_music(inner.clone(), move |mpv| {
        set_de_emphasis(mpv, de_emphasize)?;
        mpv.command(&["loadfile", &path])
    })
    .await;
    // A server library's track: its server hears that it started.
    if loaded.is_ok() {
        crate::play_sync::started(&app, track_id);
    }
    // Whatever the player held before is gone from its list.
    tauri::async_runtime::spawn(settle_streams(state.app_db.clone(), inner));
    loaded
}

/// Every address in the player's list: the entry playing and any queued
/// behind it.
fn playlist_urls(mpv: &MpvHandle) -> Vec<String> {
    let count = mpv
        .get_property_string("playlist-count")
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0);
    (0..count)
        .filter_map(|i| mpv.get_property_string(&format!("playlist/{i}/filename")))
        .collect()
}

/// The entry queued behind the one playing, if any.
fn next_in_playlist(mpv: &MpvHandle) -> Option<String> {
    let at = mpv
        .get_property_string("playlist-pos")
        .and_then(|p| p.parse::<i64>().ok())
        .filter(|p| *p >= 0)?;
    mpv.get_property_string(&format!("playlist/{}/filename", at + 1))
}

/// Let go of every server stream the player no longer holds, so a server
/// that was converting one stops (music_quality.rs).
async fn settle_streams(pool: sqlx::SqlitePool, inner: Arc<MusicInner>) {
    let live = run_music(inner, |mpv| Ok(playlist_urls(mpv))).await.unwrap_or_default();
    crate::music_quality::release_except(&pool, &live).await;
}

/// Auto quality's mid-track rescue: the original playing from a server ran
/// its buffer dry (or never opened), so the same track is loaded at the
/// reduced quality, at the same position — a short hiccup instead of a
/// long stall. The entry queued behind it is asked for again as well: the
/// connection that just failed decides what IT should be.
///
/// The frontend needs to do nothing: the queue path is the same, the load
/// ends the old file with a reason it ignores, and the queued entry is
/// back in place for the native advance it expects.
async fn rescue(app: AppHandle, inner: Arc<MusicInner>) {
    let pool = app.state::<AppState>().app_db.clone();
    let done: Result<(), String> = async {
        let (path, position, next) = run_music(inner.clone(), |mpv| {
            Ok((mpv.get_property_string("path"), mpv.get_property_double("time-pos"), next_in_playlist(mpv)))
        })
        .await?;
        let Some(path) = path else { return Ok(()) };
        let Some(handed) = crate::music_quality::handed(&path) else { return Ok(()) };
        if handed.reduced || !handed.auto {
            return Ok(());
        }
        crate::music_quality::note_stall();
        let reduced = crate::music_quality::reduced(&pool, &handed.locator).await?;
        if let Some(note) = &reduced.note {
            let _ = app.emit("music-quality-note", note);
        }
        // The server wouldn't convert it: loading the original again
        // would only repeat the stall.
        if !crate::music_quality::handed(&reduced.url).is_some_and(|h| h.reduced) {
            return Ok(());
        }
        let next = match next {
            Some(url) => Some(crate::music_quality::stream(&pool, &crate::remote::queue_path(url)).await?.url),
            None => None,
        };
        run_music(inner.clone(), move |mpv| {
            // The listener moved on while the server was being asked.
            if mpv.get_property_string("path").as_deref() != Some(path.as_str()) {
                return Ok(());
            }
            let start = format!("start={:.3}", position.unwrap_or(0.0).max(0.0));
            mpv.command(&["loadfile", &reduced.url, "replace", "-1", &start])?;
            if let Some(next) = &next {
                mpv.command(&["loadfile", next, "append"])?;
            }
            Ok(())
        })
        .await?;
        settle_streams(pool.clone(), inner.clone()).await;
        Ok(())
    }
    .await;
    if let Err(e) = done {
        eprintln!("music quality: the rescue didn't happen ({e})");
    }
    inner.rescuing.store(false, Ordering::SeqCst);
}

/// mpv's audio-filter chain for a pre-emphasized rip: FFmpeg's aemphasis in
/// CD reproduction mode undoes the 50/15 µs boost the disc carried. An
/// empty chain plays the file as is.
const DE_EMPHASIS_AF: &str = "lavfi=[aemphasis=mode=reproduction:type=cd]";

fn set_de_emphasis(mpv: &MpvHandle, on: bool) -> Result<(), String> {
    mpv.set_property_string("af", if on { DE_EMPHASIS_AF } else { "" })
}

/// Append the NEXT queue track to mpv's internal playlist so the transition
/// happens inside mpv (gapless-audio) instead of via a frontend round-trip —
/// back-to-back tracks like Parabol→Parabola play seamlessly. Guarded by the
/// expected current path so a stale in-flight prefetch (user already switched
/// tracks) can't append the wrong file. Returns:
///   "appended" — next entry queued, mpv will advance natively.
///   "stale"    — current file no longer matches; nothing appended.
///   "eof"      — the current file already ended (keep-open hold) before the
///                prefetch landed; the frontend should advance normally.
#[tauri::command]
pub async fn music_prefetch_next(
    state: State<'_, AppState>,
    current_path: String,
    path: String,
) -> Result<&'static str, String> {
    let inner = current_music(&state)?;
    // What the player has loaded, in the queue's terms: a server track's
    // address goes back to its locator (the same track has a different
    // address at each quality, so addresses can't be compared).
    let check = move |mpv: &MpvHandle, current_path: &str| -> Option<&'static str> {
        let loaded = mpv.get_property_string("path").map(crate::remote::queue_path);
        if loaded.as_deref() != Some(current_path) {
            return Some("stale");
        }
        (mpv.get_property_string("eof-reached").as_deref() == Some("yes")).then_some("eof")
    };
    // Checked before the server is asked for anything: a conversion started
    // for a track that then isn't queued is work for nothing.
    let current = current_path.clone();
    if let Some(status) = run_music(inner.clone(), move |mpv| Ok(check(mpv, &current))).await? {
        return Ok(status);
    }
    let next = crate::music_quality::stream(&state.app_db, &path).await?;
    let status = run_music(inner.clone(), move |mpv| {
        if let Some(status) = check(mpv, &current_path) {
            return Ok(status);
        }
        // A server track is fetched ahead: once the one playing is fully
        // downloaded the player starts on the next, so a dead spot on the
        // road has up to two tracks to play through. A file needs no such
        // head start, and keeps the player's ordinary behaviour.
        let _ = mpv.set_property_string("prefetch-playlist", if next.remote { "yes" } else { "no" });
        mpv.command(&["loadfile", &next.url, "append"])?;
        Ok("appended")
    })
    .await?;
    tauri::async_runtime::spawn(settle_streams(state.app_db.clone(), inner));
    Ok(status)
}

/// Swap in a play-history row for a track mpv advanced to NATIVELY (gapless
/// playlist advance). Playback is already running — this never touches mpv.
/// Manual starts go through music_play_track instead.
#[tauri::command]
pub async fn music_track_started(
    app: AppHandle,
    state: State<'_, AppState>,
    track_id: i64,
) -> Result<(), String> {
    let inner = current_music(&state)?;
    // A failed insert (track row deleted mid-rescan) must NOT leave the
    // previous track's log in place — the event loop would keep crediting
    // listened-seconds to a row the new track has nothing to do with.
    let res = match sqlx::query("INSERT INTO music_play (track_id) VALUES (?)")
        .bind(track_id)
        .execute(&state.app_db)
        .await
    {
        Ok(res) => res,
        Err(err) => {
            *inner.log.lock().map_err(|e| e.to_string())? = None;
            return Err(err.to_string());
        }
    };
    *inner.log.lock().map_err(|e| e.to_string())? = Some(PlayLog {
        row_id: res.last_insert_rowid(),
        listened_secs: 0.0,
        last_pos: None,
        duration: 0.0,
        scrobbled: false,
    });
    let presence_pool = state.app_db.clone();
    tauri::async_runtime::spawn(crate::discord_presence::music_started(presence_pool, track_id));
    crate::play_sync::started(&app, track_id);
    // A gapless advance skipped music_play_track, so the filter chain still
    // reflects the previous track — re-point it at this one's release.
    let de_emphasize = crate::music::track_pre_emphasis(&state.app_db, track_id).await;
    run_music(inner, move |mpv| set_de_emphasis(mpv, de_emphasize)).await
}

#[tauri::command]
pub async fn music_command(
    state: State<'_, AppState>,
    cmd: String,
    args: Vec<String>,
) -> Result<(), String> {
    let inner = current_music(&state)?;
    run_music(inner, move |mpv| {
        let mut all: Vec<&str> = vec![&cmd];
        all.extend(args.iter().map(|s| s.as_str()));
        mpv.command(&all)
    })
    .await
}

#[tauri::command]
pub async fn music_set_property(
    state: State<'_, AppState>,
    name: String,
    value: String,
) -> Result<(), String> {
    let inner = current_music(&state)?;
    run_music(inner, move |mpv| mpv.set_property_string(&name, &value)).await
}

#[derive(serde::Serialize)]
pub struct MusicStatus {
    pub path: Option<String>,
    pub paused: bool,
    pub position: f64,
    pub duration: f64,
    pub volume: f64,
    pub muted: bool,
    /// What plays is its server's conversion (Opus 128), not the original.
    pub reduced: bool,
}

/// Snapshot for rehydrating the now-playing bar after a webview refresh.
#[tauri::command]
pub async fn music_get_status(state: State<'_, AppState>) -> Result<Option<MusicStatus>, String> {
    let inner = {
        let guard = state.music_player.lock().map_err(|e| e.to_string())?;
        match guard.as_ref() {
            Some(inner) => inner.clone(),
            None => return Ok(None),
        }
    };
    let reduced = inner.reduced.load(Ordering::SeqCst);
    run_music(inner, move |mpv| {
        let num = |key: &str| {
            mpv.get_property_string(key)
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0)
        };
        let flag = |key: &str| mpv.get_property_string(key).map(|s| s == "yes").unwrap_or(false);
        Ok(Some(MusicStatus {
            // In the queue's terms: a stream address goes back to the
            // locator the frontend holds (and never leaves the backend).
            path: mpv.get_property_string("path").map(crate::remote::queue_path),
            paused: flag("pause"),
            position: num("time-pos"),
            duration: num("duration"),
            volume: num("volume"),
            muted: flag("mute"),
            reduced,
        }))
    })
    .await
}

/// Stop playback (queue cleared frontend-side). The instance stays alive for
/// the next play.
#[tauri::command]
pub async fn music_stop(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let inner = match state.music_player.lock().map_err(|e| e.to_string())?.as_ref() {
        Some(inner) => inner.clone(),
        None => return Ok(()),
    };
    *inner.log.lock().map_err(|e| e.to_string())? = None;
    crate::discord_presence::stopped(crate::discord_presence::Kind::Music);
    crate::play_sync::ended(&app, None);
    inner.reduced.store(false, Ordering::SeqCst);
    let stopped = run_music(inner.clone(), |mpv| mpv.command(&["stop"])).await;
    // Nothing is in the player's list any more.
    tauri::async_runtime::spawn(settle_streams(state.app_db.clone(), inner));
    stopped
}

// ---------------------------------------------------------------------------
// Event loop
// ---------------------------------------------------------------------------

fn event_loop(app: &AppHandle, inner: Arc<MusicInner>) {
    let mut last_emit: Option<std::time::Instant> = None;
    const EMIT_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);
    let mut last_log_write: Option<std::time::Instant> = None;
    // The place and pause state last seen, for the server a track of a
    // server library plays from (play_sync).
    let mut last_pos = 0.0_f64;
    let mut paused = false;
    // Auto quality's watch on what is playing (music_quality.rs): what the
    // player was handed, since when its buffer has been dry, since when it
    // has been opening, and whether it ran dry at all.
    let mut current: Option<crate::music_quality::Handed> = None;
    let mut stall_since: Option<std::time::Instant> = None;
    let mut load_since: Option<std::time::Instant> = None;
    let mut stalled_this_file = false;
    let mut last_speed: Option<std::time::Instant> = None;

    loop {
        if inner.shutdown.load(Ordering::SeqCst) {
            break;
        }
        // A server's original, under Auto: the one thing Auto may swap for
        // the reduced quality mid-track — when it has sat dry, or unopened,
        // for too long.
        let rescuable = current.as_ref().is_some_and(|c| c.auto && !c.reduced);
        if rescuable
            && (stall_since.is_some_and(|t| t.elapsed() >= STALL_WAIT)
                || load_since.is_some_and(|t| t.elapsed() >= LOAD_WAIT))
        {
            stall_since = None;
            load_since = None;
            stalled_this_file = true;
            if !inner.rescuing.swap(true, Ordering::SeqCst) {
                tauri::async_runtime::spawn(rescue(app.clone(), inner.clone()));
            }
        }
        let event = inner.mpv.wait_event(0.0);
        match event.event_id {
            mpv::event_id::NONE => {
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            mpv::event_id::SHUTDOWN => break,
            mpv::event_id::PROPERTY_CHANGE => {
                if event.data.is_null() {
                    continue;
                }
                let prop = unsafe { &*(event.data as *const mpv::MpvEventProperty) };
                if prop.name.is_null() {
                    continue;
                }
                let name = unsafe { CStr::from_ptr(prop.name).to_string_lossy().into_owned() };
                if name == "time-pos" {
                    let now = std::time::Instant::now();
                    if let Some(pos) = property_value_to_f64(prop) {
                        update_play_log(app, &inner, pos, &mut last_log_write, now);
                        last_pos = pos;
                        crate::play_sync::beat(pos, paused);
                    }
                    // How fast the original is coming in is what Auto goes
                    // by for the next track.
                    if rescuable && last_speed.is_none_or(|t| now.duration_since(t) >= SPEED_EVERY) {
                        last_speed = Some(now);
                        note_download_speed(&inner.mpv);
                    }
                    if last_emit.is_some_and(|t| now.duration_since(t) < EMIT_MIN_INTERVAL) {
                        continue;
                    }
                    last_emit = Some(now);
                    // Rich presence rides the throttled stream (~5/s); the
                    // worker only re-sends on real seeks.
                    if let Some(pos) = property_value_to_f64(prop) {
                        crate::discord_presence::tick(crate::discord_presence::Kind::Music, pos);
                    }
                }
                let value = property_value_to_json(prop);
                match name.as_str() {
                    "pause" => {
                        if let Some(now_paused) = value.as_bool() {
                            crate::discord_presence::pause_changed(
                                crate::discord_presence::Kind::Music,
                                now_paused,
                            );
                            paused = now_paused;
                            crate::play_sync::beat(last_pos, paused);
                        }
                    }
                    "duration" => {
                        if let Some(dur) = value.as_f64() {
                            crate::discord_presence::duration_changed(
                                crate::discord_presence::Kind::Music,
                                dur,
                            );
                        }
                    }
                    // keep-open hold at the end of the queue: nothing is
                    // playing any more, so the presence card goes away.
                    "eof-reached" => {
                        if value.as_bool() == Some(true) {
                            crate::discord_presence::soft_end(crate::discord_presence::Kind::Music);
                            crate::play_sync::ended(app, Some(last_pos));
                        }
                    }
                    // The buffer ran dry (a stream that isn't arriving fast
                    // enough), or filled again.
                    "paused-for-cache" => {
                        stall_since = match value.as_bool() {
                            Some(true) => stall_since.or(Some(std::time::Instant::now())),
                            _ => None,
                        };
                    }
                    _ => {}
                }
                let _ = app.emit(
                    "music-property-change",
                    serde_json::json!({ "name": name, "value": value }),
                );
            }
            EV_START_FILE => {
                current = inner
                    .mpv
                    .get_property_string("path")
                    .and_then(|path| crate::music_quality::handed(&path));
                load_since = Some(std::time::Instant::now());
                stall_since = None;
                stalled_this_file = false;
            }
            EV_END_FILE => {
                load_since = None;
                stall_since = None;
                // Final history write for whatever just ended.
                flush_play_log(app, &inner);
                let reason = if !event.data.is_null() {
                    let ef = unsafe { &*(event.data as *const mpv::MpvEventEndFile) };
                    ef.reason as i32
                } else {
                    -1
                };
                if reason == 0 {
                    // An original that played through without running dry:
                    // the connection is carrying it again (Auto quality).
                    if rescuable && !stalled_this_file {
                        crate::music_quality::note_clean();
                    }
                    // Natural EOF (native gapless advance follows): drop the
                    // finished row so the next track's early time-pos can't
                    // smear it — music_track_started installs the new row.
                    // Manual switches install theirs in music_play_track, so
                    // other reasons must NOT clear.
                    if let Ok(mut guard) = inner.log.lock() {
                        *guard = None;
                    }
                    // Its server hears the stop now, at the track's end —
                    // before the next track's first positions arrive.
                    crate::play_sync::ended(app, Some(last_pos));
                }
                let _ = app.emit("music-end-file", serde_json::json!({ "reason": reason }));
            }
            EV_FILE_LOADED => {
                // Deferred unpause from music_play_track — the new file is now
                // current, so this can't leak audio from the previous one.
                if inner.unpause_on_load.swap(false, Ordering::SeqCst) {
                    let _ = inner.mpv.set_property_string("pause", "no");
                }
                let _ = inner.mpv.observe_property(3, "pause", MpvFormat::Flag);
                load_since = None;
                current = inner
                    .mpv
                    .get_property_string("path")
                    .and_then(|path| crate::music_quality::handed(&path));
                announce_stream(app, &inner, current.as_ref());
                let _ = app.emit("music-file-loaded", ());
            }
            _ => {}
        }
    }
}

/// Read how fast the file playing is downloading, while it still is — a
/// finished download reads zero, which says nothing about the connection.
fn note_download_speed(mpv: &MpvHandle) {
    if mpv.get_property_string("demuxer-cache-idle").as_deref() == Some("yes") {
        return;
    }
    if let Some(bytes_per_second) = mpv.get_property_double("cache-speed") {
        if bytes_per_second > 0.0 {
            crate::music_quality::note_speed(bytes_per_second * 8.0);
        }
    }
}

/// A file has loaded: tell the bar whether what plays is its server's
/// conversion. What actually arrived decides, not what was asked for — a
/// server with no Opus conversion set up sends the original regardless,
/// and the listener is told so once.
fn announce_stream(app: &AppHandle, inner: &Arc<MusicInner>, handed: Option<&crate::music_quality::Handed>) {
    let asked = handed.is_some_and(|h| h.reduced);
    let codec = inner.mpv.get_property_string("current-tracks/audio/codec");
    let not_converted = asked && codec.as_deref().is_some_and(|c| !c.eq_ignore_ascii_case("opus"));
    if not_converted {
        if let Some(note) = handed.and_then(crate::music_quality::sent_original) {
            let _ = app.emit("music-quality-note", note);
        }
    }
    let reduced = asked && !not_converted;
    inner.reduced.store(reduced, Ordering::SeqCst);
    let _ = app.emit("music-stream", serde_json::json!({ "reduced": reduced }));
}

/// Accumulate listened time, throttle DB writes, flip `scrobbled` when the
/// rule trips. Only small forward deltas count as listening — a seek shows up
/// as one large (or negative) jump and credits nothing.
fn update_play_log(
    app: &AppHandle,
    inner: &Arc<MusicInner>,
    pos: f64,
    last_write: &mut Option<std::time::Instant>,
    now: std::time::Instant,
) {
    let mut wrote = false;
    if let Ok(mut guard) = inner.log.lock() {
        if let Some(log) = guard.as_mut() {
            if let Some(last) = log.last_pos {
                let delta = pos - last;
                if delta > 0.0 && delta < MAX_TICK_SECS {
                    log.listened_secs += delta;
                }
            }
            log.last_pos = Some(pos);
            if log.duration <= 0.0 {
                if let Some(d) = inner.mpv.get_property_double("duration") {
                    log.duration = d;
                }
            }
            let due = last_write.map_or(true, |t| now.duration_since(t) >= LOG_WRITE_INTERVAL);
            let scrobble_now = !log.scrobbled
                && log.duration > 0.0
                && log.listened_secs >= (log.duration * SCROBBLE_RATIO).min(SCROBBLE_CAP_SECS);
            if due || scrobble_now {
                if scrobble_now {
                    log.scrobbled = true;
                }
                *last_write = Some(now);
                wrote = true;
                let (row_id, listened, duration, scrobbled) =
                    (log.row_id, log.listened_secs, log.duration, log.scrobbled);
                let pool = app.state::<AppState>().app_db.clone();
                let emit_app = scrobble_now.then(|| app.clone());
                tauri::async_runtime::spawn(async move {
                    let _ = sqlx::query(
                        "UPDATE music_play SET played_secs = ?, duration_secs = ?, scrobbled = ? WHERE id = ?",
                    )
                    .bind(listened)
                    .bind(if duration > 0.0 { Some(duration) } else { None })
                    .bind(scrobbled as i64)
                    .bind(row_id)
                    .execute(&pool)
                    .await;
                    // The play count just ticked — tell any open page showing
                    // counts, so they refresh without a manual reload.
                    if let Some(app) = emit_app {
                        // (And a Subsonic server, which counts plays by
                        // this same rule, is sent this one.)
                        crate::play_sync::counted(&app, row_id);
                        let track_id: Option<(i64,)> =
                            sqlx::query_as("SELECT track_id FROM music_play WHERE id = ?")
                                .bind(row_id)
                                .fetch_optional(&pool)
                                .await
                                .ok()
                                .flatten();
                        if let Some((track_id,)) = track_id {
                            let _ = app.emit(
                                "music-scrobbled",
                                serde_json::json!({ "trackId": track_id }),
                            );
                        }
                    }
                });
            }
        }
    }
    let _ = wrote;
}

/// Write the current log row one last time (track ended / was replaced).
fn flush_play_log(app: &AppHandle, inner: &Arc<MusicInner>) {
    if let Ok(mut guard) = inner.log.lock() {
        if let Some(log) = guard.as_mut() {
            let was_scrobbled = log.scrobbled;
            if log.duration > 0.0 {
                // On natural EOF, credit the played tail between the last tick
                // and the actual end — but only that tail, never a seek gap.
                if let Some(eof) = inner.mpv.get_property_string("eof-reached") {
                    if eof == "yes" {
                        if let Some(last) = log.last_pos {
                            let tail = log.duration - last;
                            if tail > 0.0 && tail < MAX_TICK_SECS {
                                log.listened_secs += tail;
                            }
                        }
                    }
                }
                if log.listened_secs >= (log.duration * SCROBBLE_RATIO).min(SCROBBLE_CAP_SECS) {
                    log.scrobbled = true;
                }
            }
            let (row_id, listened, duration, scrobbled) =
                (log.row_id, log.listened_secs, log.duration, log.scrobbled);
            let pool = app.state::<AppState>().app_db.clone();
            // EOF can be the moment the scrobble rule trips (the credited
            // tail pushes it over) — announce that one too.
            let emit_app = (!was_scrobbled && scrobbled).then(|| app.clone());
            tauri::async_runtime::spawn(async move {
                let _ = sqlx::query(
                    "UPDATE music_play SET played_secs = ?, duration_secs = ?, scrobbled = ? WHERE id = ?",
                )
                .bind(listened)
                .bind(if duration > 0.0 { Some(duration) } else { None })
                .bind(scrobbled as i64)
                .bind(row_id)
                .execute(&pool)
                .await;
                if let Some(app) = emit_app {
                    crate::play_sync::counted(&app, row_id);
                    let track_id: Option<(i64,)> =
                        sqlx::query_as("SELECT track_id FROM music_play WHERE id = ?")
                            .bind(row_id)
                            .fetch_optional(&pool)
                            .await
                            .ok()
                            .flatten();
                    if let Some((track_id,)) = track_id {
                        let _ = app
                            .emit("music-scrobbled", serde_json::json!({ "trackId": track_id }));
                    }
                }
            });
        }
    }
}

fn property_value_to_f64(prop: &mpv::MpvEventProperty) -> Option<f64> {
    if prop.data.is_null() || prop.format != MpvFormat::Double as c_int {
        return None;
    }
    Some(unsafe { *(prop.data as *const f64) })
}

fn property_value_to_json(prop: &mpv::MpvEventProperty) -> serde_json::Value {
    if prop.data.is_null() {
        return serde_json::Value::Null;
    }
    match prop.format {
        f if f == MpvFormat::Double as c_int => {
            let val = unsafe { *(prop.data as *const f64) };
            serde_json::json!(val)
        }
        f if f == MpvFormat::Flag as c_int => {
            let val = unsafe { *(prop.data as *const c_int) };
            serde_json::json!(val != 0)
        }
        f if f == MpvFormat::String as c_int => {
            let ptr = unsafe { *(prop.data as *const *const c_char) };
            if ptr.is_null() {
                serde_json::Value::Null
            } else {
                let s = unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() };
                serde_json::json!(s)
            }
        }
        _ => serde_json::Value::Null,
    }
}
