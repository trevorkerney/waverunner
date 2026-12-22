//! Higher-level player state management — Tauri commands that drive the
//! mpv FFI wrapper and an event loop thread that pushes property changes
//! to the React frontend.

use std::os::raw::{c_char, c_int};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::ffi::CStr;

use tauri::{AppHandle, Emitter, Manager, State};

use crate::decode::{self, Decoding, DropWatch, Why};
use crate::mpv::{self, MpvFormat, MpvHandle};
use crate::watch::WatchTarget;
use crate::AppState;

/// Holds the live mpv instance + a flag the event loop checks for shutdown.
pub struct PlayerInner {
    pub mpv: MpvHandle,
    pub shutdown: Arc<AtomicBool>,
    /// What's playing, for watch-history attribution (set_watch_target). The
    /// event loop samples it on time-pos ticks; None (extras etc.) = untracked.
    pub watch: Mutex<Option<WatchTarget>>,
    /// Processor or graphics card, and why (decode.rs). Lives with the
    /// player, so "playback fell behind" lasts one viewing session.
    pub decode: Mutex<Decoding>,
    /// When a mid-file decoder switch was asked for, until mpv shows a frame
    /// again — and how long the last one took, for Stats for nerds.
    pub switch_started: Mutex<Option<std::time::Instant>>,
    pub last_switch_ms: Mutex<Option<u64>>,
    /// Where the player is with the title it was last told to play (the
    /// PHASE_* values). Its place only counts for watch history while a
    /// file of that title is SHOWING — not while the next one is being
    /// loaded and the old one is still on screen under the new name.
    pub phase: AtomicU8,
}

/// A new title was named (set_watch_target); nothing of it has loaded yet.
pub(crate) const PHASE_BETWEEN: u8 = 0;
/// A file is open and on its way to its first frame.
pub(crate) const PHASE_LOADING: u8 = 1;
/// A file of the named title has shown a frame.
pub(crate) const PHASE_SHOWING: u8 = 2;

/// The play the player is on comes to an end here (it is closing, or the
/// next title is about to be named): where it stopped, if a file of it was
/// showing. After this nothing counts until the next file shows.
pub(crate) fn ending_play(inner: &PlayerInner) -> Option<crate::watch_sync::Ending> {
    let was = inner.phase.swap(PHASE_BETWEEN, Ordering::SeqCst);
    if was != PHASE_SHOWING {
        return None;
    }
    let target = (*inner.watch.lock().ok()?)?;
    Some(crate::watch_sync::Ending {
        target,
        position_secs: inner.mpv.get_property_double("time-pos")?,
        duration_secs: inner.mpv.get_property_double("duration").filter(|d| *d > 0.0)?,
    })
}

/// mpv's `hwdec` for each choice. "auto-safe" is mpv's own list of the
/// hardware decoders known to give exact output with no lossy hand-off; a
/// format the card cannot take just plays on the processor.
fn hwdec_value(card: bool) -> &'static str {
    if card {
        "auto-safe"
    } else {
        "no"
    }
}

/// Point mpv at the decoder the facts now call for. Returns the change when
/// one was made. Mid-file this restarts mpv's decoder with a seek to the
/// current frame, so callers choose their moment (see the event loop); before
/// a file's first frame (the on_preloaded hook) it costs nothing.
fn settle_decoder(inner: &PlayerInner) -> Option<(bool, Why)> {
    let (card, why) = {
        let mut d = inner.decode.lock().ok()?;
        let (card, why) = d.wanted();
        d.why = why;
        if card == d.card {
            return None;
        }
        d.card = card;
        d.card_live = false;
        d.fell_back = false;
        (card, why)
    };
    if let Ok(mut started) = inner.switch_started.lock() {
        *started = Some(std::time::Instant::now());
    }
    if let Err(e) = inner.mpv.set_property_string("hwdec", hwdec_value(card)) {
        eprintln!("[player] could not change the decoder: {e}");
    }
    Some((card, why))
}

/// Whether the decoder in use is not the one the facts call for — a change
/// waiting for its moment.
fn decoder_change_waiting(inner: &PlayerInner) -> bool {
    inner.decode.lock().map(|d| d.wanted().0 != d.card).unwrap_or(false)
}

/// The Hardware decoding setting changed (set_setting). The viewer asked, so
/// a live player follows at once — except an interactive title, whose engine
/// times its own seeks; that one takes it up with its next file.
pub(crate) fn decoding_mode_changed(state: &AppState, value: &str) {
    decode::set_mode(decode::Mode::parse(Some(value)));
    let inner = match state.player.lock() {
        Ok(guard) => guard.as_ref().cloned(),
        Err(_) => None,
    };
    let Some(inner) = inner else { return };
    let interactive = state.interactive.lock().map(|g| g.is_some()).unwrap_or(false);
    if !interactive {
        settle_decoder(&inner);
    }
}

/// Whether the file mpv is opening is a heavy one (decode::is_heavy), judged
/// on its first real video track — the one mpv plays unless told otherwise.
fn opening_file_is_heavy(mpv: &MpvHandle) -> bool {
    let count: i64 = mpv
        .get_property_string("track-list/count")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    for i in 0..count {
        let prefix = format!("track-list/{i}");
        if mpv.get_property_string(&format!("{prefix}/type")).as_deref() != Some("video") {
            continue;
        }
        // Embedded cover art is a "video" track too.
        if mpv.get_property_string(&format!("{prefix}/albumart")).as_deref() == Some("yes") {
            continue;
        }
        let (Some(w), Some(h)) = (
            mpv.get_property_double(&format!("{prefix}/demux-w")),
            mpv.get_property_double(&format!("{prefix}/demux-h")),
        ) else {
            continue;
        };
        let fps = mpv.get_property_double(&format!("{prefix}/demux-fps"));
        let codec = mpv.get_property_string(&format!("{prefix}/codec"));
        return decode::is_heavy(w, h, fps, codec.as_deref());
    }
    false
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn init_player(window: tauri::WebviewWindow, state: State<'_, AppState>, titlebar_height: Option<u32>) -> Result<(), String> {
    let mut guard = state.player.lock().map_err(|e| e.to_string())?;
    if guard.is_some() {
        return Err("Player already initialised".into());
    }

    // Build list of directories to search for libmpv
    let search_dirs = libmpv_search_dirs(window.app_handle());
    let dir_refs: Vec<&std::path::Path> = search_dirs.iter().map(|p| p.as_path()).collect();
    let mpv = MpvHandle::new(&dir_refs)?;

    // ---- Pre-init options ------------------------------------------------

    // Embed into our window
    let wid = get_native_window_id(&window)?;
    mpv.set_option_string("wid", &wid)?;

    // Push video below the titlebar by setting a top margin ratio
    if let Some(tb_h) = titlebar_height {
        if tb_h > 0 {
            if let Ok(size) = window.inner_size() {
                let ratio = tb_h as f64 / size.height as f64;
                mpv.set_option_string("video-margin-ratio-top", &format!("{ratio:.6}"))?;
            }
        }
    }

    // No built-in UI — we build our own in React
    mpv.set_option_string("osc", "no")?;
    mpv.set_option_string("osd-level", "0")?;
    mpv.set_option_string("input-default-bindings", "no")?;
    mpv.set_option_string("input-vo-keyboard", "no")?;

    // Keep the window open when playback ends (we manage lifecycle)
    mpv.set_option_string("keep-open", "yes")?;
    mpv.set_option_string("idle", "yes")?;
    // A server library plays from an http address. It is the file itself,
    // never a web page to hand to a downloader script.
    let _ = mpv.set_option_string("ytdl", "no");

    // The decoder for the first file, from the saved setting and — in
    // Automatic — the power reading. What kind of file it is isn't known
    // until it opens; the on_preloaded hook settles that before its first
    // frame.
    let mut decoding = Decoding { on_battery: decode::on_battery(), ..Default::default() };
    let (card, why) = decoding.wanted();
    decoding.card = card;
    decoding.why = why;
    let _ = mpv.set_option_string("hwdec", hwdec_value(card));

    // Initialize
    mpv.initialize()?;

    // Stop each file once it is open and its tracks are known, before any
    // decoder exists, so its decoder can be chosen with nothing to restart.
    // Without the hook (it failing is not expected) files still play; the
    // choice then only follows the setting and the power.
    if let Err(e) = mpv.hook_add(HOOK_PRELOADED, "on_preloaded", 0) {
        eprintln!("[player] {e}");
    }

    // ---- Observe properties we care about --------------------------------
    // Note: `pause` is NOT observed here — it's deferred until FILE_LOADED
    // so we don't get a spurious pause=true from the idle state.
    mpv.observe_property(1, "time-pos", MpvFormat::Double)?;
    mpv.observe_property(2, "duration", MpvFormat::Double)?;
    mpv.observe_property(4, "volume", MpvFormat::Double)?;
    mpv.observe_property(5, "mute", MpvFormat::Flag)?;
    mpv.observe_property(6, "eof-reached", MpvFormat::Flag)?;
    mpv.observe_property(7, "seeking", MpvFormat::Flag)?;
    mpv.observe_property(8, "track-list/count", MpvFormat::String)?;

    // ---- Event loop thread -----------------------------------------------
    let shutdown = Arc::new(AtomicBool::new(false));
    let app = window.app_handle().clone();

    // The handle lives behind an Arc so commands can clone it out and call mpv
    // *without* holding the player mutex — keeping playback control responsive
    // even while a file is loading off a slow/spun-down disk. The event loop
    // gets its own clone instead of re-locking state every iteration.
    let inner = Arc::new(PlayerInner {
        mpv,
        shutdown,
        watch: Mutex::new(None),
        decode: Mutex::new(decoding),
        switch_started: Mutex::new(None),
        last_switch_ms: Mutex::new(None),
        phase: AtomicU8::new(PHASE_BETWEEN),
    });
    let loop_inner = inner.clone();
    std::thread::spawn(move || {
        event_loop(&app, loop_inner);
    });

    *guard = Some(inner);
    Ok(())
}

#[derive(serde::Serialize)]
pub struct PlayerStatus {
    pub path: Option<String>,
    pub paused: bool,
    pub position: f64,
    pub duration: f64,
    pub volume: f64,
    pub muted: bool,
}

/// Snapshot of the live mpv instance, or None when no player exists. Used to
/// rehydrate the React player UI after a webview refresh (F5): mpv is native
/// and keeps playing; the frontend state it was driven by is gone.
#[tauri::command]
pub async fn get_player_status(state: State<'_, AppState>) -> Result<Option<PlayerStatus>, String> {
    let inner = {
        let guard = state.player.lock().map_err(|e| e.to_string())?;
        match guard.as_ref() {
            Some(inner) => inner.clone(),
            None => return Ok(None),
        }
    };
    run_mpv(inner, |mpv| {
        let num = |key: &str| {
            mpv.get_property_string(key)
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0)
        };
        let flag = |key: &str| mpv.get_property_string(key).map(|s| s == "yes").unwrap_or(false);
        Ok(Some(PlayerStatus {
            // In the frontend's terms: a server item's stream address goes
            // back to the locator it was asked to play (remote::playable).
            path: mpv.get_property_string("path").map(crate::remote::queue_path),
            paused: flag("pause"),
            position: num("time-pos"),
            duration: num("duration"),
            volume: num("volume"),
            muted: flag("mute"),
        }))
    })
    .await
}

#[tauri::command]
pub fn destroy_player(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    // An interactive session drives this mpv instance — stop it first.
    crate::interactive_session::stop_session(&state);
    let mut guard = state.player.lock().map_err(|e| e.to_string())?;
    if let Some(inner) = guard.take() {
        // The play ends where the player is right now — the exact place,
        // not the last few-second sample (watch_sync.rs).
        let ending = ending_play(&inner);
        crate::watch_sync::finish(&app, state.app_db.clone(), ending);
        // The player is sitting on the exact frame the user left at — snap it
        // for the Home hub's continue-watching card before quitting. Keyed by
        // watch target so the card and the frame can't disagree; "video" skips
        // subtitles/OSD. Best-effort (EOF-idle or audio-only just fails).
        if let Ok(watch_guard) = inner.watch.lock() {
            if let Some(target) = watch_guard.as_ref() {
                let (kind, id) = match target {
                    WatchTarget::Movie { entry_id } => ("movie", *entry_id),
                    WatchTarget::Episode { episode_id } => ("episode", *episode_id),
                };
                let dir = state.app_data_dir.join("cache").join("resume_frames");
                if std::fs::create_dir_all(&dir).is_ok() {
                    let path = dir.join(format!("{kind}_{id}.jpg"));
                    let _ = inner
                        .mpv
                        .command(&["screenshot-to-file", &path.to_string_lossy(), "video"]);
                }
            }
        }
        // Signal event loop to stop
        inner.shutdown.store(true, Ordering::SeqCst);
        // Send quit command so mpv_wait_event returns SHUTDOWN
        let _ = inner.mpv.command(&["quit"]);
        // MpvHandle::drop calls mpv_terminate_destroy
    }
    // A stream the server was converting for this player: tell it to stop.
    let ended = crate::quality::end();
    let pool = state.app_db.clone();
    tauri::async_runtime::spawn(async move {
        crate::quality::stop_ended(&pool, ended).await;
    });
    crate::discord_presence::stopped(crate::discord_presence::Kind::Video);
    Ok(())
}

/// Load a queue path. `start` (seconds) begins playback there — a resume —
/// as part of the load itself, so a stream is only ever asked for from the
/// place it will play from.
#[tauri::command]
pub async fn play_file(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    start: Option<f64>,
) -> Result<(), String> {
    // Linear playback replaces any interactive session on this instance.
    crate::interactive_session::stop_session(&state);
    // Video and music never play at once; starting one pauses the other.
    crate::music_player::pause_music(&state);
    // A server library's item arrives as a locator; mpv gets its stream
    // address — the original file or, under a quality limit, a conversion
    // (quality.rs) — which goes no further than this process.
    let opened = crate::quality::open(&state.app_db, &path).await?;
    if let Some(note) = &opened.note {
        crate::quality::tell(&app, note);
    }
    let mut options = opened.options;
    if let Some(start) = start.filter(|s| s.is_finite() && *s > 0.0) {
        options.insert(0, format!("start={start:.3}"));
    }
    let path = opened.url;
    let inner = current_player(&state)?;
    run_mpv(inner, move |mpv| {
        if options.is_empty() {
            mpv.command(&["loadfile", &path])?;
        } else {
            mpv.command(&["loadfile", &path, "replace", "-1", &options.join(",")])?;
        }
        // `pause` is sticky across loadfile, and keep-open leaves mpv paused
        // after a natural EOF — without this the next file sits frozen on its
        // first frame.
        mpv.set_property_string("pause", "no")
    })
    .await
}

#[tauri::command]
pub async fn player_command(
    state: State<'_, AppState>,
    cmd: String,
    args: Vec<String>,
) -> Result<(), String> {
    let inner = current_player(&state)?;
    run_mpv(inner, move |mpv| {
        let mut all: Vec<&str> = vec![&cmd];
        all.extend(args.iter().map(|s| s.as_str()));
        mpv.command(&all)
    })
    .await
}

#[tauri::command]
pub async fn set_player_property(
    state: State<'_, AppState>,
    name: String,
    value: String,
) -> Result<(), String> {
    let inner = current_player(&state)?;
    run_mpv(inner, move |mpv| mpv.set_property_string(&name, &value)).await
}

#[tauri::command]
pub async fn set_player_region(
    state: State<'_, AppState>,
    left: f64,
    right: f64,
    top: f64,
    bottom: f64,
) -> Result<(), String> {
    let inner = current_player(&state)?;
    let clamp = |v: f64| v.max(0.0).min(1.0);
    let (left, right, top, bottom) = (clamp(left), clamp(right), clamp(top), clamp(bottom));
    run_mpv(inner, move |mpv| {
        mpv.set_property_string("video-margin-ratio-left", &format!("{left:.6}"))?;
        mpv.set_property_string("video-margin-ratio-right", &format!("{right:.6}"))?;
        mpv.set_property_string("video-margin-ratio-top", &format!("{top:.6}"))?;
        mpv.set_property_string("video-margin-ratio-bottom", &format!("{bottom:.6}"))?;
        Ok(())
    })
    .await
}

#[derive(serde::Serialize)]
pub struct PlayerStats {
    pub file: Option<String>,
    pub video_codec: Option<String>,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub container_fps: Option<f64>,
    pub estimated_fps: Option<f64>,
    pub dropped_frames: Option<f64>,
    /// The hardware decoder really in use (mpv's `hwdec-current`): "no" on
    /// the processor, a decoder name ("d3d11va") on the graphics card.
    pub hwdec: Option<String>,
    /// The Hardware decoding setting: "auto" / "always" / "never".
    pub decoder_mode: &'static str,
    /// Whether mpv was asked for the card, and why (decode::Why).
    pub decoder_card: bool,
    pub decoder_why: &'static str,
    /// The card gave up partway through this file.
    pub decoder_fell_back: bool,
    /// The decoder isn't the one called for and changes at the next pause,
    /// seek or file.
    pub decoder_waiting: bool,
    /// How long the last mid-file decoder switch took.
    pub decoder_switch_ms: Option<u64>,
    /// The picture as the file carries it: pixel format (the real one behind
    /// a hardware surface), transfer curve, primaries, mastering peak (HDR).
    pub source_format: Option<String>,
    pub source_transfer: Option<String>,
    pub source_primaries: Option<String>,
    pub source_peak: Option<f64>,
    /// The file's Dolby Vision profile, when its container declares one.
    pub dolby_vision_profile: Option<f64>,
    /// For a Jellyfin video: the original file, or a conversion and to what
    /// (quality.rs). None for anything else.
    pub stream: Option<String>,
    /// The picture as it is sent to the display — the answer to "is HDR
    /// reaching the screen": the same curve and primaries as the source
    /// means passed through, an SDR curve under an HDR source means
    /// tone-mapped. None on a renderer that doesn't report it.
    pub output_format: Option<String>,
    pub output_transfer: Option<String>,
    pub output_primaries: Option<String>,
    pub output_peak: Option<f64>,
    pub renderer: Option<String>,
    pub gpu_context: Option<String>,
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub cache_secs: Option<f64>,
}

/// Live decode/playback numbers for the stats-for-nerds panel. Cheap property
/// reads, polled by the frontend only while the panel is open.
#[tauri::command]
pub async fn get_player_stats(state: State<'_, AppState>) -> Result<Option<PlayerStats>, String> {
    let inner = {
        let guard = state.player.lock().map_err(|e| e.to_string())?;
        match guard.as_ref() {
            Some(inner) => inner.clone(),
            None => return Ok(None),
        }
    };
    let (decoder_card, decoder_why, decoder_fell_back, decoder_waiting) = {
        let d = inner.decode.lock().map_err(|e| e.to_string())?;
        (d.card, d.why.as_str(), d.fell_back, d.wanted().0 != d.card)
    };
    let decoder_switch_ms = inner.last_switch_ms.lock().ok().and_then(|ms| *ms);
    run_mpv(inner, move |mpv| {
        // A stream address carries its sign-in in the query, and mpv's
        // "filename" for one is its tail, query and all — so a stream shows
        // its address without the query instead.
        let file = match mpv.get_property_string("path") {
            Some(path) if path.starts_with("http://") || path.starts_with("https://") => {
                Some(crate::remote::shown_name(path))
            }
            _ => mpv.get_property_string("filename"),
        };
        Ok(Some(PlayerStats {
            file,
            video_codec: mpv.get_property_string("video-codec"),
            width: mpv.get_property_double("video-params/w"),
            height: mpv.get_property_double("video-params/h"),
            container_fps: mpv.get_property_double("container-fps"),
            estimated_fps: mpv.get_property_double("estimated-vf-fps"),
            dropped_frames: mpv.get_property_double("frame-drop-count"),
            hwdec: mpv.get_property_string("hwdec-current"),
            decoder_mode: decode::mode().as_str(),
            decoder_card,
            decoder_why,
            decoder_fell_back,
            decoder_waiting,
            decoder_switch_ms,
            // On the card the frame is a GPU surface ("d3d11"); the format
            // inside it is the one worth showing.
            source_format: mpv
                .get_property_string("video-params/hw-pixelformat")
                .or_else(|| mpv.get_property_string("video-params/pixelformat")),
            source_transfer: mpv.get_property_string("video-params/gamma"),
            source_primaries: mpv.get_property_string("video-params/primaries"),
            source_peak: mpv.get_property_double("video-params/max-luma"),
            dolby_vision_profile: mpv.get_property_double("current-tracks/video/dolby-vision-profile"),
            stream: crate::quality::stats_line(),
            output_format: mpv.get_property_string("video-target-params/pixelformat"),
            output_transfer: mpv.get_property_string("video-target-params/gamma"),
            output_primaries: mpv.get_property_string("video-target-params/primaries"),
            output_peak: mpv.get_property_double("video-target-params/max-luma"),
            renderer: mpv.get_property_string("current-vo"),
            gpu_context: mpv.get_property_string("current-gpu-context"),
            position: mpv.get_property_double("time-pos"),
            duration: mpv.get_property_double("duration"),
            cache_secs: mpv.get_property_double("demuxer-cache-duration"),
        }))
    })
    .await
}

/// Get all audio/subtitle/video tracks as JSON array.
#[tauri::command]
pub async fn get_player_tracks(state: State<'_, AppState>) -> Result<String, String> {
    let inner = current_player(&state)?;
    run_mpv(inner, |mpv| {
        let count: i64 = mpv
            .get_property_string("track-list/count")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);

        let mut tracks = Vec::new();
        for i in 0..count {
            let prefix = format!("track-list/{i}");
            let id = mpv.get_property_string(&format!("{prefix}/id")).unwrap_or_default();
            let kind = mpv.get_property_string(&format!("{prefix}/type")).unwrap_or_default();
            let title = mpv.get_property_string(&format!("{prefix}/title"));
            let lang = mpv.get_property_string(&format!("{prefix}/lang"));
            let selected = mpv.get_property_string(&format!("{prefix}/selected"))
                .map(|s| s == "yes")
                .unwrap_or(false);
            // Attached-picture streams (embedded cover art / backdrops / posters)
            // show up as "video" tracks; mpv flags them so we can hide them from
            // the video-track picker.
            let albumart = mpv.get_property_string(&format!("{prefix}/albumart"))
                .map(|s| s == "yes")
                .unwrap_or(false);

            tracks.push(serde_json::json!({
                "id": id.parse::<i64>().unwrap_or(0),
                "type": kind,
                "title": title,
                "lang": lang,
                "selected": selected,
                "albumart": albumart,
            }));
        }

        // While the server converts the video, the stream holds one audio
        // track and no subtitles: the menus show the server's lists instead
        // (quality.rs), and the picture tracks stay mpv's.
        if let Some(converted) = crate::quality::converted_tracks() {
            tracks.retain(|t| t["type"] == "video");
            tracks.extend(converted);
        }

        serde_json::to_string(&tracks).map_err(|e| e.to_string())
    })
    .await
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Clone the live mpv handle out from under the lock. The lock is released as
/// soon as this returns, so the (potentially slow) FFI call in `run_mpv` never
/// blocks other player commands.
pub(crate) fn current_player(state: &State<'_, AppState>) -> Result<Arc<PlayerInner>, String> {
    let guard = state.player.lock().map_err(|e| e.to_string())?;
    guard
        .as_ref()
        .cloned()
        .ok_or_else(|| "Player not initialised".to_string())
}

/// Run a blocking mpv call on a worker thread so the async command never ties
/// up the Tauri main thread (the window's event loop). Combined with
/// `current_player` holding no lock, a `pause`/`stop` issued during a slow
/// `loadfile` is serviced immediately — mpv's client API is thread-safe.
pub(crate) async fn run_mpv<F, T>(inner: Arc<PlayerInner>, f: F) -> Result<T, String>
where
    F: FnOnce(&MpvHandle) -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || f(&inner.mpv))
        .await
        .map_err(|e| e.to_string())?
}

/// Directories to probe for libmpv, in priority order. Shared by the player,
/// the thumbnailer, and the music player.
pub(crate) fn libmpv_search_dirs(app: &AppHandle) -> Vec<std::path::PathBuf> {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    // 1. Tauri resource dir (where `resources` config copies files in production)
    if let Ok(res) = app.path().resource_dir() {
        dirs.push(res.join("lib"));
    }
    // 2. Next to the executable (common for bundled apps)
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            dirs.push(exe_dir.to_path_buf());
            dirs.push(exe_dir.join("lib"));
        }
    }
    // 3. Source lib/ dir (for dev mode: src-tauri/lib/)
    dirs.push(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("lib"));
    dirs
}

// ---------------------------------------------------------------------------
// Seek-bar thumbnail preview
// ---------------------------------------------------------------------------
//
// A second, headless libmpv instance (vo=null, no audio) used only to grab the
// frame under the cursor while hovering the seek bar. It is created lazily
// (first hover) and torn down after the user stops hovering, so the extra
// decoder costs RAM *only* during active scrubbing — never while just watching.

// Real mpv_event_id values. NOTE: the shared `mpv::event_id` module has several
// incorrect constants (it works for the main player only because PROPERTY_CHANGE
// is right); use the correct values here.
const EV_FILE_LOADED: u32 = 8;
const EV_SEEK: u32 = 20;
const EV_PLAYBACK_RESTART: u32 = 21;
const EV_HOOK: u32 = 25;

/// Our mark on the on_preloaded hook (any value; it comes back with the event).
const HOOK_PRELOADED: u64 = 0x7072_656c;

struct ThumbReq {
    time: f64,
    resp: std::sync::mpsc::Sender<Result<Vec<u8>, String>>,
}

/// Handle to the live thumbnailer worker. Dropping it closes the request
/// channel, which ends the worker loop and destroys its mpv instance.
pub struct Thumbnailer {
    /// The file this instance is loaded with — lets us reuse it across hovers
    /// and rebuild only when the playing file changes.
    pub path: String,
    req_tx: std::sync::mpsc::Sender<ThumbReq>,
}

impl Thumbnailer {
    fn request(&self, time: f64) -> Result<std::sync::mpsc::Receiver<Result<Vec<u8>, String>>, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.req_tx
            .send(ThumbReq { time, resp: tx })
            .map_err(|_| "thumbnailer stopped".to_string())?;
        Ok(rx)
    }
}

/// Build and load a headless mpv tuned for cheap single-frame grabs.
fn build_thumb_mpv(dirs: &[std::path::PathBuf], path: &str) -> Result<MpvHandle, String> {
    let dir_refs: Vec<&std::path::Path> = dirs.iter().map(|p| p.as_path()).collect();
    let mpv = MpvHandle::new(&dir_refs)?;

    // Lean, decode-only configuration. Errors on individual options are
    // non-fatal — defaults are acceptable.
    for (k, v) in [
        ("vo", "null"),                  // decode but discard frames (no window)
        ("ao", "null"),                  // no audio device
        ("aid", "no"),                   // don't even select an audio track
        ("sid", "no"),                   // skip subtitles
        ("hwdec", "no"),                 // keep frames in system memory for screenshots
        ("vf", "scale=480:-2"),          // pre-scale; final downscale happens in Rust
        ("keep-open", "yes"),
        ("idle", "yes"),
        ("pause", "yes"),
        ("cache", "no"),                 // minimise RAM
        ("demuxer-max-bytes", "32MiB"),  // bound the demuxer buffer
        ("osc", "no"),
        ("osd-level", "0"),
        ("screenshot-format", "jpg"),
        ("ytdl", "no"),                  // a stream address is the file, not a page
    ] {
        let _ = mpv.set_option_string(k, v);
    }

    mpv.initialize()?;
    mpv.command(&["loadfile", path])?;
    Ok(mpv)
}

/// Block (up to `budget`) until mpv emits the given event id. Returns whether
/// the event was seen. Uses a short blocking poll so it doesn't busy-spin.
fn wait_for_event(mpv: &MpvHandle, want: u32, budget: std::time::Duration) -> bool {
    let start = std::time::Instant::now();
    loop {
        if start.elapsed() >= budget {
            return false;
        }
        let ev = mpv.wait_event(0.05);
        if ev.event_id == want {
            return true;
        }
        if ev.event_id == mpv::event_id::SHUTDOWN {
            return false;
        }
    }
}

/// Seek to `time` and return a small JPEG of that frame.
fn grab_frame(mpv: &MpvHandle, time: f64, tmp: &std::path::Path) -> Result<Vec<u8>, String> {
    // `exact` forces a precise seek (decode up to the exact frame) so the
    // preview matches where the main player lands — it does a precise absolute
    // seek too. `keyframes` would snap to an earlier keyframe and look "behind".
    mpv.command(&["seek", &format!("{time:.3}"), "absolute+exact"])?;
    // Wait for the seek to settle so the screenshot captures the new frame,
    // not the one we were parked on. Exact seeks decode further, so allow more.
    wait_for_event(mpv, EV_PLAYBACK_RESTART, std::time::Duration::from_millis(2000));

    let tmp_s = tmp.to_string_lossy().to_string();
    mpv.command(&["screenshot-to-file", &tmp_s, "video"])?;

    let raw = std::fs::read(tmp).map_err(|e| e.to_string())?;
    // Normalise to a small, predictable payload regardless of source resolution.
    let img = image::load_from_memory(&raw).map_err(|e| e.to_string())?;
    let thumb = img.resize(320, u32::MAX, image::imageops::FilterType::Triangle);
    let mut out = std::io::Cursor::new(Vec::new());
    thumb
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .map_err(|e| e.to_string())?;
    Ok(out.into_inner())
}

/// Owns the headless mpv and answers frame requests until the channel closes.
fn thumbnailer_worker(
    mpv: MpvHandle,
    tmp: std::path::PathBuf,
    rx: std::sync::mpsc::Receiver<ThumbReq>,
) {
    // Wait for the initial load so the first seek has a timeline to seek within.
    wait_for_event(&mpv, EV_FILE_LOADED, std::time::Duration::from_secs(10));

    while let Ok(mut req) = rx.recv() {
        // Coalesce: if the user moved on while we were busy, skip to the most
        // recent request and short-circuit the stale ones.
        while let Ok(newer) = rx.try_recv() {
            let _ = req.resp.send(Err("superseded".to_string()));
            req = newer;
        }
        let res = grab_frame(&mpv, req.time, &tmp);
        let _ = req.resp.send(res);
    }
    // Channel closed (Thumbnailer dropped) → mpv terminates as it drops here.
}

/// Start (or reuse) the thumbnailer for `path`. Called on first seek-bar hover.
#[tauri::command]
pub async fn thumbnailer_start(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<(), String> {
    {
        let guard = state.thumbnailer.lock().map_err(|e| e.to_string())?;
        if guard.as_ref().map(|t| t.path == path).unwrap_or(false) {
            return Ok(()); // already running for this file
        }
    }
    // Tear down any existing instance first so we never hold two decoders.
    {
        *state.thumbnailer.lock().map_err(|e| e.to_string())? = None;
    }

    let dirs = libmpv_search_dirs(&app);
    let tmp = state.app_data_dir.join("thumb-preview.jpg");
    // The instance is remembered by what the frontend asked for (a
    // locator, for a server item) and loaded with what plays it.
    let build_path = crate::remote::playable(&state.app_db, &path).await?;
    let mpv = tauri::async_runtime::spawn_blocking(move || build_thumb_mpv(&dirs, &build_path))
        .await
        .map_err(|e| e.to_string())??;

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || thumbnailer_worker(mpv, tmp, rx));

    *state.thumbnailer.lock().map_err(|e| e.to_string())? = Some(Thumbnailer { path, req_tx: tx });
    Ok(())
}

/// Grab the frame at `time` (seconds) as a JPEG. Returns raw bytes so the
/// frontend receives an ArrayBuffer rather than a bloated JSON number array.
#[tauri::command]
pub async fn thumbnail_at(
    state: State<'_, AppState>,
    time: f64,
) -> Result<tauri::ipc::Response, String> {
    let rx = {
        let guard = state.thumbnailer.lock().map_err(|e| e.to_string())?;
        let t = guard
            .as_ref()
            .ok_or_else(|| "thumbnailer not started".to_string())?;
        t.request(time)?
    };
    let bytes = tauri::async_runtime::spawn_blocking(move || rx.recv().map_err(|e| e.to_string())?)
        .await
        .map_err(|e| e.to_string())??;
    Ok(tauri::ipc::Response::new(bytes))
}

/// Destroy the thumbnailer (frees the second decoder). Called after hovering ends.
#[tauri::command]
pub async fn thumbnailer_stop(state: State<'_, AppState>) -> Result<(), String> {
    *state.thumbnailer.lock().map_err(|e| e.to_string())? = None;
    Ok(())
}

/// Extract the native window handle as a string mpv understands for `wid`.
fn get_native_window_id(window: &tauri::WebviewWindow) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        use raw_window_handle::HasWindowHandle;
        let handle = window.window_handle().map_err(|e| e.to_string())?;
        match handle.as_raw() {
            raw_window_handle::RawWindowHandle::Win32(h) => {
                Ok(format!("{}", h.hwnd.get() as isize))
            }
            _ => Err("Unexpected window handle type on Windows".into()),
        }
    }
    #[cfg(target_os = "linux")]
    {
        use raw_window_handle::HasWindowHandle;
        let handle = window.window_handle().map_err(|e| e.to_string())?;
        match handle.as_raw() {
            raw_window_handle::RawWindowHandle::Xlib(h) => Ok(format!("{}", h.window)),
            raw_window_handle::RawWindowHandle::Xcb(h) => Ok(format!("{}", h.window.get())),
            _ => Err("Unsupported Linux display server (Wayland not yet supported for mpv wid)".into()),
        }
    }
    #[cfg(target_os = "macos")]
    {
        use raw_window_handle::HasWindowHandle;
        let handle = window.window_handle().map_err(|e| e.to_string())?;
        match handle.as_raw() {
            raw_window_handle::RawWindowHandle::AppKit(h) => {
                Ok(format!("{}", h.ns_view.as_ptr() as usize))
            }
            _ => Err("Unexpected window handle type on macOS".into()),
        }
    }
}

// ---------------------------------------------------------------------------
// Event loop — runs on a dedicated thread
// ---------------------------------------------------------------------------

fn event_loop(app: &AppHandle, inner: Arc<PlayerInner>) {
    // Owns its own Arc clone of the player, so it never touches the player
    // mutex — commands and the loop no longer contend. mpv stays alive until
    // this loop drops its Arc (after `destroy_player` flips the shutdown flag),
    // which also avoids tearing down the ctx while we're mid `wait_event`.

    // mpv fires `time-pos` many times per second during playback. Forwarding
    // every one to the webview floods the IPC bridge and re-renders the UI
    // dozens of times a second — wasteful, and over a long session the churn
    // grows the WebView2 renderer's memory unbounded. Throttle to ~5/sec; the
    // time label only shows whole seconds and the bar moves sub-pixel/sec, so
    // there's no visible difference.
    let mut last_timepos_emit: Option<std::time::Instant> = None;
    const TIMEPOS_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);

    // Watch-history sampling rides the same time-pos stream on its own ~5s
    // throttle. Pauses stop the stream, so paused time never writes; worst
    // case on crash/power-loss is 5 seconds of lost progress.
    let mut last_watch_write: Option<std::time::Instant> = None;
    const WATCH_WRITE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

    // Decoder upkeep (decode.rs). Once a second: read the power, watch for
    // playback falling behind, notice the card giving up. `seek_in_flight`
    // marks a seek so the restart that ends it is known for the end of a
    // seek and not a file's first frame; `seek_landed` then waits a beat for
    // the seeking to really be over before a waiting decoder change is made
    // (a change made while another seek is on its way would undo that seek).
    let mut drops = DropWatch::default();
    let mut card_missing_ticks: u8 = 0;
    let mut last_decode_tick = std::time::Instant::now();
    const DECODE_TICK: std::time::Duration = std::time::Duration::from_secs(1);
    let mut seek_in_flight = false;
    let mut seek_landed: Option<std::time::Instant> = None;
    const SEEK_SETTLE: std::time::Duration = std::time::Duration::from_millis(150);

    loop {
        if inner.shutdown.load(Ordering::SeqCst) {
            break;
        }

        if last_decode_tick.elapsed() >= DECODE_TICK {
            last_decode_tick = std::time::Instant::now();
            decode_tick(app, &inner, &mut drops, &mut card_missing_ticks);
            // A server library's title: the server hears where it is.
            if inner.phase.load(Ordering::SeqCst) == PHASE_SHOWING {
                let target = inner.watch.lock().ok().and_then(|g| *g);
                if target.is_some() {
                    crate::watch_sync::beat(
                        app,
                        target,
                        inner.mpv.get_property_double("time-pos"),
                        inner.mpv.get_property_double("duration").filter(|d| *d > 0.0),
                        inner.mpv.get_property_string("pause").as_deref() == Some("yes"),
                    );
                }
            }
        }
        if seek_landed.is_some_and(|t| t.elapsed() >= SEEK_SETTLE) {
            seek_landed = None;
            decoder_moment(app, &inner);
        }

        // Non-blocking poll; we sleep between empty polls to avoid spinning.
        let event = inner.mpv.wait_event(0.0);

        match event.event_id {
            mpv::event_id::NONE => {
                std::thread::sleep(std::time::Duration::from_millis(4));
            }
            mpv::event_id::SHUTDOWN => {
                break;
            }
            mpv::event_id::PROPERTY_CHANGE => {
                if !event.data.is_null() {
                    let prop = unsafe { &*(event.data as *const mpv::MpvEventProperty) };
                    if prop.name.is_null() {
                        continue;
                    }
                    let name =
                        unsafe { CStr::from_ptr(prop.name).to_string_lossy().into_owned() };
                    // Rate-limit the high-frequency time-pos stream; let every
                    // other property (pause, duration, eof, …) through at once.
                    if name == "time-pos" {
                        let now = std::time::Instant::now();
                        // Watch-history sample — independent of the emit throttle
                        // (a `continue` below must not starve it).
                        if inner.phase.load(Ordering::SeqCst) == PHASE_SHOWING
                            && last_watch_write.map_or(true, |t| now.duration_since(t) >= WATCH_WRITE_INTERVAL)
                        {
                            let target = inner.watch.lock().ok().and_then(|g| *g);
                            if let Some(target) = target {
                                if let Some(pos) = property_value_to_json(prop).as_f64() {
                                    if let Some(dur) = inner.mpv.get_property_double("duration") {
                                        last_watch_write = Some(now);
                                        let pool = app.state::<AppState>().app_db.clone();
                                        tauri::async_runtime::spawn(async move {
                                            crate::watch::record_progress(&pool, target, pos, dur).await;
                                        });
                                    }
                                }
                            }
                        }
                        if last_timepos_emit
                            .is_some_and(|t| now.duration_since(t) < TIMEPOS_MIN_INTERVAL)
                        {
                            continue;
                        }
                        last_timepos_emit = Some(now);
                    }
                    let value = property_value_to_json(prop);
                    // Rich presence: seeks, pauses, and the real duration ride
                    // the same property stream the UI already gets.
                    match name.as_str() {
                        "time-pos" => {
                            if let Some(pos) = value.as_f64() {
                                crate::discord_presence::tick(
                                    crate::discord_presence::Kind::Video,
                                    pos,
                                );
                            }
                        }
                        "pause" => {
                            if let Some(paused) = value.as_bool() {
                                crate::discord_presence::pause_changed(
                                    crate::discord_presence::Kind::Video,
                                    paused,
                                );
                                // A paused picture hides a decoder restart.
                                if paused && !seek_in_flight {
                                    decoder_moment(app, &inner);
                                }
                            }
                        }
                        "duration" => {
                            if let Some(dur) = value.as_f64() {
                                crate::discord_presence::duration_changed(
                                    crate::discord_presence::Kind::Video,
                                    dur,
                                );
                            }
                        }
                        "eof-reached" => {
                            if value.as_bool() == Some(true) {
                                crate::discord_presence::soft_end(
                                    crate::discord_presence::Kind::Video,
                                );
                            }
                        }
                        _ => {}
                    }
                    let _ = app.emit(
                        "mpv-property-change",
                        serde_json::json!({ "name": name, "value": value }),
                    );
                }
            }
            mpv::event_id::END_FILE => {
                let reason = if !event.data.is_null() {
                    let ef = unsafe { &*(event.data as *const mpv::MpvEventEndFile) };
                    ef.reason as i32
                } else {
                    -1
                };
                let _ = app.emit("mpv-end-file", serde_json::json!({ "reason": reason }));
            }
            mpv::event_id::FILE_LOADED => {
                // Now that a file is loaded and playing, start observing pause
                let _ = inner.mpv.observe_property(3, "pause", mpv::MpvFormat::Flag);
                let _ = app.emit("mpv-file-loaded", ());
            }
            EV_PLAYBACK_RESTART => {
                // First frame actually presented (also fires after seeks). The
                // frontend keeps its backdrop black until this — dropping to
                // transparent on FILE_LOADED alone flashes the desktop through
                // the window before mpv has drawn.
                let _ = app.emit("mpv-playback-restart", ());
                // A file that was loading is showing now (a restart after a
                // seek in the OLD file, between two titles, is not that).
                let _ = inner.phase.compare_exchange(
                    PHASE_LOADING,
                    PHASE_SHOWING,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
                // A decoder switch ends here too: note how long it took.
                let started = inner.switch_started.lock().ok().and_then(|mut s| s.take());
                if let Some(started) = started {
                    if let Ok(mut ms) = inner.last_switch_ms.lock() {
                        *ms = Some(started.elapsed().as_millis() as u64);
                    }
                }
                if seek_in_flight {
                    seek_in_flight = false;
                    seek_landed = Some(std::time::Instant::now());
                }
            }
            EV_SEEK => {
                seek_in_flight = true;
                seek_landed = None;
                drops.reset();
            }
            EV_HOOK => {
                // on_preloaded: the file is open and waits here, no decoder
                // yet — the one point its decoder can be chosen for free.
                // Interactive titles included; nothing is playing to disturb.
                inner.phase.store(PHASE_LOADING, Ordering::SeqCst);
                let heavy = opening_file_is_heavy(&inner.mpv);
                if let Ok(mut d) = inner.decode.lock() {
                    d.heavy = heavy;
                    d.on_battery = decode::on_battery();
                    d.card_live = false;
                    d.fell_back = false;
                }
                let _ = settle_decoder(&inner);
                // Not a mid-file switch: nothing to time.
                if let Ok(mut started) = inner.switch_started.lock() {
                    *started = None;
                }
                drops.reset();
                card_missing_ticks = 0;
                seek_in_flight = false;
                seek_landed = None;
                // The file does not start until this is called — it must be
                // reached on every path through this arm.
                if !event.data.is_null() {
                    let hook = unsafe { &*(event.data as *const mpv::MpvEventHook) };
                    inner.mpv.hook_continue(hook.id);
                }
            }
            _ => {}
        }
    }
}

fn interactive_playing(app: &AppHandle) -> bool {
    app.state::<AppState>().interactive.lock().map(|g| g.is_some()).unwrap_or(false)
}

/// Tell the frontend an AUTOMATIC decoder switch happened mid-file, for its
/// short toast. A switch the viewer asked for (the setting) says nothing.
fn announce_decoder_switch(app: &AppHandle, card: bool, why: Why) {
    let why = match why {
        Why::Battery => "battery",
        Why::Stutter => "stutter",
        // Back to the processor in Automatic: the battery reason went away.
        Why::Ordinary => "plugged",
        Why::Always | Why::Never | Why::Heavy => return,
    };
    let _ = app.emit("player-decoder-switched", serde_json::json!({ "card": card, "why": why }));
}

/// A moment a decoder restart goes unseen — playback just paused, or a seek
/// just landed. Makes a waiting change (power plugged in or pulled), if any.
fn decoder_moment(app: &AppHandle, inner: &PlayerInner) {
    if !decoder_change_waiting(inner) || interactive_playing(app) {
        return;
    }
    let mpv = &inner.mpv;
    // Nothing loaded, mid-seek, or held at the end of the file (keep-open
    // pauses there): the next file's start takes care of it.
    if mpv.get_property_double("time-pos").is_none()
        || mpv.get_property_flag("seeking").unwrap_or(false)
        || mpv.get_property_flag("eof-reached").unwrap_or(false)
    {
        return;
    }
    if let Some((card, why)) = settle_decoder(inner) {
        announce_decoder_switch(app, card, why);
    }
}

/// The once-a-second decoder upkeep (see the event loop).
fn decode_tick(app: &AppHandle, inner: &PlayerInner, drops: &mut DropWatch, card_missing_ticks: &mut u8) {
    let mpv = &inner.mpv;
    let flag = |name: &str| mpv.get_property_flag(name).unwrap_or(false);

    let on_battery = decode::on_battery();
    let (card, card_live) = {
        let Ok(mut d) = inner.decode.lock() else { return };
        d.on_battery = on_battery;
        (d.card, d.card_live)
    };

    let loaded = mpv.get_property_double("time-pos").is_some();
    let seeking = flag("seeking");
    if !loaded {
        drops.reset();
        *card_missing_ticks = 0;
        return;
    }

    if card {
        // Asked for the card: is it (still) the one decoding? `hwdec-current`
        // blinks empty during a restart, so a seek is skipped and a miss has
        // to hold for two readings. A file the card never took is not a
        // failure — only one it was decoding and then dropped.
        drops.reset();
        if seeking {
            return;
        }
        let live = mpv
            .get_property_string("hwdec-current")
            .is_some_and(|h| !h.is_empty() && h != "no");
        if live {
            *card_missing_ticks = 0;
            if !card_live {
                if let Ok(mut d) = inner.decode.lock() {
                    d.card_live = true;
                }
            }
        } else if card_live && mpv.get_property_string("current-tracks/video/id").is_some() {
            *card_missing_ticks += 1;
            if *card_missing_ticks >= 2 {
                *card_missing_ticks = 0;
                if let Ok(mut d) = inner.decode.lock() {
                    d.card_live = false;
                    d.fell_back = true;
                }
                let _ = app.emit(
                    "player-decoder-switched",
                    serde_json::json!({ "card": false, "why": "failed" }),
                );
            }
        }
        return;
    }
    *card_missing_ticks = 0;

    // On the processor in Automatic: is it keeping up? Only steady playback
    // at normal speed counts — and not a file with more frames a second than
    // the display shows, which loses frames by design however fast they
    // decode. (An interactive title is left alone: its engine times its own
    // seeks, and a switch here seeks.)
    let steady = !seeking
        && !flag("pause")
        && !flag("core-idle")
        && mpv.get_property_double("speed").map_or(true, |s| (s - 1.0).abs() < 0.01);
    let fps = mpv.get_property_double("container-fps").unwrap_or(24.0);
    let outruns_display = mpv.get_property_double("display-fps").is_some_and(|d| fps > d + 0.5);
    if !steady || outruns_display || decode::mode() != decode::Mode::Auto || interactive_playing(app) {
        drops.reset();
        return;
    }
    let lost = mpv.get_property_double("frame-drop-count").unwrap_or(0.0)
        + mpv.get_property_double("decoder-frame-drop-count").unwrap_or(0.0);
    if drops.feed(lost, fps) {
        drops.reset();
        if let Ok(mut d) = inner.decode.lock() {
            d.stuttered = true;
        }
        if let Some((card, why)) = settle_decoder(inner) {
            announce_decoder_switch(app, card, why);
        }
    }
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
