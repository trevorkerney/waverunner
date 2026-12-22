//! Streaming quality for video played from a Jellyfin library.
//!
//! The original file is one choice among several (the default). The others
//! ask the server to convert the video down to a bitrate — a tool for a
//! connection that can't carry the original, never a compatibility fix: the
//! player plays anything. Music has its own, simpler choice
//! (music_quality.rs); video from anything but Jellyfin plays the original.
//!
//! The choice (setting `video_quality`, per device) is a STANDING LIMIT, and
//! each file is held against it on its own:
//!
//!   - a file already at or under the limit plays as the original;
//!   - a file over it is converted to the limit, at the limit's size or the
//!     file's own, whichever is smaller (a 1080p file at 50 Mbps under
//!     "4K · 40 Mbps" plays at 1080p · 40 Mbps);
//!   - the limit itself only changes when the viewer picks another.
//!
//! The menu lists only what would change something for the file playing
//! (their call, 2026-12-20: no greyed-out entries). Every step that applies
//! means SDR — Jellyfin tone-maps HDR whenever it converts video, whatever
//! the app can show.
//!
//! A converted stream carries one audio stream and no subtitles, so in that
//! mode the track menus are the SERVER's lists: another audio stream is a
//! reload at the same position, a text subtitle is fetched as a file and
//! drawn by the player, a picture subtitle is drawn into the video by the
//! server (a reload). Tracks are numbered the way mpv numbers them in the
//! original — first audio stream = 1 — so a choice carries across a change
//! of quality.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use sqlx::SqlitePool;
use tauri::{Emitter, State};

use crate::jellyfin;
use crate::player::{self, PlayerInner};
use crate::remote::{self, Server};
use crate::AppState;

/// The `settings` key holding the choice: "original", "auto", or
/// "<height>:<kbps>" ("1080:10000").
pub const SETTING: &str = "video_quality";

// ---------------------------------------------------------------------------
// The choice, the steps, and what a file gets — pure
// ---------------------------------------------------------------------------

/// One reduced quality: a picture height class (2160 = 4K, 1440, 1080, 720,
/// 480) and a bitrate in kilobits a second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub height: i64,
    pub kbps: i64,
}

impl Step {
    fn key(self) -> String {
        format!("{}:{}", self.height, self.kbps)
    }

    fn label(self) -> String {
        format!("{} · {} Mbps", class_name(self.height), mbps_text(self.kbps))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Original,
    Auto,
    Limit(Step),
}

impl Choice {
    /// Anything unreadable — or never set — is the original.
    pub fn parse(value: Option<&str>) -> Choice {
        match value {
            Some("auto") => Choice::Auto,
            Some(other) => other
                .split_once(':')
                .and_then(|(h, k)| Some(Step { height: h.parse().ok()?, kbps: k.parse().ok()? }))
                .filter(|step| step.height > 0 && step.kbps > 0)
                .map_or(Choice::Original, Choice::Limit),
            None => Choice::Original,
        }
    }

    pub fn key(self) -> String {
        match self {
            Choice::Original => "original".to_string(),
            Choice::Auto => "auto".to_string(),
            Choice::Limit(step) => step.key(),
        }
    }
}

/// What the server says about the file behind an item.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileInfo {
    pub width: i64,
    pub height: i64,
    /// The whole file's bitrate, kilobits a second, when the server knows it.
    pub kbps: Option<i64>,
    /// "HDR10", "HDR10+", "HLG", "Dolby Vision" — None for SDR.
    pub range: Option<&'static str>,
}

/// The steps always on offer where they apply.
const FIXED: [Step; 5] = [
    Step { height: 2160, kbps: 40_000 },
    Step { height: 1080, kbps: 20_000 },
    Step { height: 1080, kbps: 10_000 },
    Step { height: 720, kbps: 4_000 },
    Step { height: 480, kbps: 1_500 },
];

/// The share of a measured connection speed Auto will spend on a stream.
const AUTO_SHARE: f64 = 0.8;

/// How far ahead of a seek's target the player starts reading a converted
/// stream, in seconds: a little over one of Jellyfin's pieces (3 seconds
/// when it converts the video). See `stream_for`.
const SEEK_LEAD: f64 = 3.5;

/// A picture's height class, by whichever of its sides says more — a scope
/// film is 3840 wide and only 1600 tall, an old 4:3 one 1440 wide and 1080.
pub fn class_of(width: i64, height: i64) -> i64 {
    if width >= 3000 || height >= 1700 {
        2160
    } else if width >= 2300 || height >= 1300 {
        1440
    } else if width >= 1600 || height >= 900 {
        1080
    } else if width >= 1100 || height >= 620 {
        720
    } else {
        480
    }
}

fn class_name(height: i64) -> String {
    if height == 2160 {
        "4K".to_string()
    } else {
        format!("{height}p")
    }
}

fn mbps_text(kbps: i64) -> String {
    if kbps % 1000 == 0 {
        (kbps / 1000).to_string()
    } else {
        format!("{:.1}", kbps as f64 / 1000.0)
    }
}

/// The steps that would change something for this file, best first: the
/// fixed ones no larger than it and under its bitrate, plus — for a file
/// with bitrate to spare — more at its own size every 20 Mbps (every 100
/// from 100 up). The 4K ones start at 40: under that Jellyfin's own size
/// table shrinks the picture to 1440p, and a step must be what it says.
/// A file whose bitrate the server doesn't know is offered the fixed steps.
pub fn steps_for(file: &FileInfo) -> Vec<Step> {
    let class = class_of(file.width, file.height);
    let mut steps: Vec<Step> = FIXED
        .iter()
        .copied()
        .filter(|step| step.height <= class && file.kbps.map_or(true, |kbps| step.kbps < kbps))
        .collect();
    if let Some(kbps) = file.kbps {
        let mut rung = if class >= 2160 { 40_000 } else { 20_000 };
        while rung < kbps {
            let step = Step { height: class, kbps: rung };
            if !steps.contains(&step) {
                steps.push(step);
            }
            rung += if rung >= 100_000 { 100_000 } else { 20_000 };
        }
    }
    steps.sort_by(|a, b| b.kbps.cmp(&a.kbps).then(b.height.cmp(&a.height)));
    steps
}

/// What a file gets under a standing limit: None = the original (it is
/// already at or under the limit).
pub fn resolve(limit: Step, file: &FileInfo) -> Option<Step> {
    if file.kbps.is_some_and(|kbps| kbps <= limit.kbps) {
        return None;
    }
    Some(Step { height: limit.height.min(class_of(file.width, file.height)), kbps: limit.kbps })
}

/// What Auto gives a file on a connection measured at `bits_per_second`:
/// the original when it fits, else the best step that does — or the
/// smallest there is, when nothing fits.
pub fn resolve_auto(bits_per_second: f64, file: &FileInfo) -> Option<Step> {
    let budget = (bits_per_second * AUTO_SHARE / 1000.0) as i64;
    if file.kbps.is_some_and(|kbps| kbps <= budget) {
        return None;
    }
    let steps = steps_for(file);
    steps.iter().copied().find(|step| step.kbps <= budget).or(steps.last().copied())
}

/// The widest picture to ask the server for: the step's usual width, less
/// for a picture narrower than 16:9 (so its HEIGHT is the step's), and
/// never more than the file's own.
pub fn max_width(step: Step, file: &FileInfo) -> i64 {
    let usual = match step.height {
        2160 => 3840,
        1440 => 2560,
        1080 => 1920,
        720 => 1280,
        _ => 854,
    };
    if file.width <= 0 || file.height <= 0 {
        return usual;
    }
    let by_height = (step.height as f64 * file.width as f64 / file.height as f64).ceil() as i64;
    let width = usual.min(by_height).min(file.width);
    width - width % 2
}

fn range_label(range_type: Option<&str>) -> Option<&'static str> {
    match range_type? {
        t if t.starts_with("DOVI") => Some("Dolby Vision"),
        "HDR10Plus" => Some("HDR10+"),
        "HDR10" => Some("HDR10"),
        "HLG" => Some("HLG"),
        _ => None,
    }
}

/// "Original · 4K · HDR10 · 62 Mbps" — the file's own size, range and bitrate.
fn original_label(file: &FileInfo) -> String {
    let mut parts = vec!["Original".to_string()];
    if file.width > 0 && file.height > 0 {
        let class = class_of(file.width, file.height);
        // Below the smallest class, say the real height.
        parts.push(if class == 480 && file.height < 400 { format!("{}p", file.height) } else { class_name(class) });
    }
    if let Some(range) = file.range {
        parts.push(range.to_string());
    }
    if let Some(kbps) = file.kbps {
        let mbps = kbps as f64 / 1000.0;
        parts.push(if mbps >= 10.0 { format!("{mbps:.0} Mbps") } else { format!("{mbps:.1} Mbps") });
    }
    parts.join(" · ")
}

/// A step as the menu words it. On an HDR file it says SDR: that is what
/// the server makes when it converts.
fn step_label(step: Step, file: &FileInfo) -> String {
    if file.range.is_some() {
        format!("{} · SDR", step.label())
    } else {
        step.label()
    }
}

// ---------------------------------------------------------------------------
// The video player's current server stream
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Track {
    /// The stream's number on the server.
    index: i64,
    title: Option<String>,
    lang: Option<String>,
    /// A text subtitle (fetched as a file); false = pictures (burned in).
    text: bool,
    /// Styled text (ASS/SSA), fetched as such so the styling survives.
    styled: bool,
}

/// An item's file as the server describes it.
#[derive(Clone, Debug)]
struct Known {
    source_id: String,
    file: FileInfo,
    /// In mpv's order: position + 1 is the track's id in the original.
    audio: Vec<Track>,
    /// The file's own subtitle streams in mpv's order, then the subtitle
    /// files the server keeps beside it.
    subs: Vec<Track>,
    default_audio: Option<usize>,
    default_sub: Option<usize>,
}

#[derive(Clone, Debug)]
struct Session {
    locator: String,
    library_id: String,
    item_id: String,
    /// Fetched on first need — the default choice (the original) starts
    /// playing without asking the server anything.
    known: Option<Known>,
    choice: Choice,
    /// What is playing: None = the original file.
    plan: Option<Step>,
    /// The server's handle on a conversion, to stop it by.
    play_session: Option<String>,
    /// The viewer's audio track (1-based); None = whichever is the default.
    audio: Option<usize>,
    /// The viewer's subtitle track (1-based; None = off), once `sub_set`.
    sub: Option<usize>,
    sub_set: bool,
}

static SESSION: LazyLock<Mutex<Option<Session>>> = LazyLock::new(|| Mutex::new(None));

/// Connection speeds measured for Auto, by library, kept a few minutes.
static MEASURED: LazyLock<Mutex<HashMap<String, (Instant, f64)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
const MEASURE_KEPT: Duration = Duration::from_secs(300);

fn session() -> Option<Session> {
    SESSION.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn keep(session: Session) {
    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = Some(session);
}

async fn saved_choice(pool: &SqlitePool) -> Choice {
    let saved: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(SETTING)
        .fetch_optional(pool)
        .await
        .unwrap_or(None);
    Choice::parse(saved.as_deref())
}

/// What the video player has loaded from a Jellyfin library, as the
/// server knows it — for reporting the play (watch_sync.rs).
pub struct Playing {
    pub library_id: String,
    pub item_id: String,
    pub source_id: Option<String>,
    pub play_session: Option<String>,
    pub converted: bool,
}

pub fn playing() -> Option<Playing> {
    let session = session()?;
    Some(Playing {
        source_id: session.known.as_ref().map(|k| k.source_id.clone()),
        converted: session.plan.is_some(),
        play_session: session.play_session,
        library_id: session.library_id,
        item_id: session.item_id,
    })
}

/// The server behind a library, when it is a Jellyfin VIDEO library.
pub(crate) async fn jellyfin_for(pool: &SqlitePool, library_id: &str) -> Result<Option<Arc<Server>>, String> {
    let (server, video) = remote::client_for(pool, library_id).await?;
    Ok((video && matches!(&*server, Server::Jellyfin(_))).then_some(server))
}

fn known_from(source: jellyfin::MediaSource) -> Result<Known, String> {
    let source_id = source.id.clone().ok_or("The server didn't name the file to play.")?;
    let of_kind = |kind: &str| -> Vec<&jellyfin::MediaStream> {
        let mut streams: Vec<&jellyfin::MediaStream> = source
            .media_streams
            .iter()
            .filter(|s| s.kind.as_deref() == Some(kind) && s.index.is_some())
            .collect();
        // The file's own streams in file order (mpv's order), then outside files.
        streams.sort_by_key(|s| (s.is_external, s.index));
        streams
    };
    let track = |s: &jellyfin::MediaStream| Track {
        index: s.index.unwrap_or(0),
        title: s.display_title.clone(),
        lang: s.language.clone(),
        text: s.is_text_subtitle_stream,
        styled: matches!(s.codec.as_deref(), Some("ass") | Some("ssa")),
    };
    let video = of_kind("Video").into_iter().next();
    let audio: Vec<Track> = of_kind("Audio").into_iter().filter(|s| !s.is_external).map(track).collect();
    let subs: Vec<Track> = of_kind("Subtitle").into_iter().map(track).collect();
    let place = |tracks: &[Track], index: Option<i64>| {
        index.filter(|i| *i >= 0).and_then(|i| tracks.iter().position(|t| t.index == i)).map(|p| p + 1)
    };
    Ok(Known {
        file: FileInfo {
            width: video.and_then(|v| v.width).unwrap_or(0),
            height: video.and_then(|v| v.height).unwrap_or(0),
            kbps: source.bitrate.or(video.and_then(|v| v.bit_rate)).filter(|b| *b > 0).map(|b| b / 1000),
            range: range_label(video.and_then(|v| v.video_range_type.as_deref())),
        },
        default_audio: place(&audio, source.default_audio_stream_index),
        default_sub: place(&subs, source.default_subtitle_stream_index),
        source_id,
        audio,
        subs,
    })
}

async fn ensure_known(client: &jellyfin::Client, session: &mut Session) -> Result<Known, String> {
    if let Some(known) = &session.known {
        return Ok(known.clone());
    }
    let known = known_from(client.media_source(&session.item_id).await?)?;
    session.known = Some(known.clone());
    Ok(known)
}

async fn connection_speed(client: &jellyfin::Client, library_id: &str) -> Result<f64, String> {
    let kept = MEASURED.lock().unwrap_or_else(|e| e.into_inner()).get(library_id).copied();
    if let Some((at, speed)) = kept {
        if at.elapsed() < MEASURE_KEPT {
            return Ok(speed);
        }
    }
    let speed = client.measure_bitrate().await?;
    MEASURED.lock().unwrap_or_else(|e| e.into_inner()).insert(library_id.to_string(), (Instant::now(), speed));
    Ok(speed)
}

async fn plan_for(client: &jellyfin::Client, library_id: &str, choice: Choice, file: &FileInfo) -> Result<Option<Step>, String> {
    Ok(match choice {
        Choice::Original => None,
        Choice::Limit(limit) => resolve(limit, file),
        Choice::Auto => resolve_auto(connection_speed(client, library_id).await?, file),
    })
}

/// mpv's quoting for a value inside a `loadfile` option list — an address
/// holds `=` and may hold `,`.
fn quoted(value: &str) -> String {
    format!("%{}%{value}", value.len())
}

fn subtitle_address(client: &jellyfin::Client, session: &Session, known: &Known, track: &Track) -> String {
    client.subtitle_url(&session.item_id, &known.source_id, track.index, if track.styled { "ass" } else { "srt" })
}

/// The subtitle track in force: the viewer's once they chose (off counts),
/// else the server's default for the account.
fn chosen_sub(session: &Session, known: &Known) -> Option<usize> {
    if session.sub_set { session.sub } else { known.default_sub }
}

/// The address and per-file player options for what the session's plan
/// calls for, and the server's handle when it is a conversion.
async fn stream_for(
    client: &jellyfin::Client,
    session: &Session,
    known: Option<&Known>,
) -> Result<(String, Vec<String>, Option<String>), String> {
    let (Some(step), Some(known)) = (session.plan, known) else {
        // The original: every stream is in the file, so the viewer's tracks
        // are mpv's own, by number.
        let mut options = Vec::new();
        if let Some(audio) = session.audio {
            options.push(format!("aid={audio}"));
        }
        if session.sub_set {
            // A subtitle FILE beside the video isn't in the original stream.
            let inside = known.map_or(usize::MAX, |k| k.subs.len());
            options.push(match session.sub.filter(|s| *s <= inside) {
                Some(sub) => format!("sid={sub}"),
                None => "sid=no".to_string(),
            });
        }
        return Ok((client.stream_url(&session.item_id, true), options, None));
    };
    let audio = session.audio.or(known.default_audio).and_then(|a| known.audio.get(a - 1));
    let sub = chosen_sub(session, known).and_then(|s| known.subs.get(s - 1));
    let made = client
        .transcode(
            &session.item_id,
            &known.source_id,
            step.kbps * 1000,
            max_width(step, &known.file),
            audio.map(|a| a.index),
            sub.filter(|s| !s.text).map(|s| s.index),
        )
        .await?;
    // A converted stream comes in pieces a few seconds long, and a seek in
    // one lands on the NEXT piece's first frame — up to a piece late. Have
    // the player aim a piece early and step forward to the exact frame, so
    // a resume point or a change of quality starts where it should.
    let mut options = vec![format!("hr-seek-demuxer-offset={SEEK_LEAD}")];
    if let Some(sub) = sub.filter(|s| s.text) {
        options.push(format!("sub-files={}", quoted(&subtitle_address(client, session, known, sub))));
    }
    Ok((made.url, options, made.play_session))
}

fn stop_conversion(client: &jellyfin::Client, play_session: Option<String>) {
    if let Some(play_session) = play_session {
        let client = client.clone();
        tauri::async_runtime::spawn(async move {
            let _ = client.stop_transcode(&play_session).await;
        });
    }
}

/// What `play_file` loads for a queue path.
pub struct Opened {
    pub url: String,
    /// Per-file player options, without the start position.
    pub options: Vec<String>,
    /// Something the viewer should be told (a refused conversion).
    pub note: Option<String>,
}

/// Turn a queue path into what the video player should load, at the saved
/// quality. Anything but a Jellyfin video plays as it always has.
pub async fn open(pool: &SqlitePool, path: &str) -> Result<Opened, String> {
    close(pool).await;
    let plain = |url: String| Opened { url, options: Vec::new(), note: None };
    let Some((library_id, item_id)) = remote::parse_locator(path) else {
        return Ok(plain(path.to_string()));
    };
    let Some(server) = jellyfin_for(pool, &library_id).await? else {
        return Ok(plain(remote::playable(pool, path).await?));
    };
    let Server::Jellyfin(client) = &*server else { unreachable!() };
    let mut session = Session {
        locator: path.to_string(),
        library_id,
        item_id,
        known: None,
        choice: saved_choice(pool).await,
        plan: None,
        play_session: None,
        audio: None,
        sub: None,
        sub_set: false,
    };
    let mut note = None;
    if session.choice != Choice::Original {
        // A limit that can't be honoured plays the original and says so —
        // a film that won't start is worse than one at full size.
        let planned = async {
            let known = ensure_known(client, &mut session).await?;
            session.plan = plan_for(client, &session.library_id, session.choice, &known.file).await?;
            stream_for(client, &session, Some(&known)).await
        }
        .await;
        match planned {
            Ok((url, options, play_session)) => {
                session.play_session = play_session;
                remote::remember_playing(&url, path);
                keep(session);
                return Ok(Opened { url, options, note });
            }
            Err(e) => {
                session.plan = None;
                note = Some(format!("Playing the original. {e}"));
            }
        }
    }
    let url = client.stream_url(&session.item_id, true);
    remote::remember_playing(&url, path);
    keep(session);
    Ok(Opened { url, options: Vec::new(), note })
}

/// The player let go of its stream (closed, or about to load another):
/// forget it, and tell the server to stop converting.
pub async fn close(pool: &SqlitePool) {
    stop_ended(pool, end()).await;
}

/// A stream the player has let go of, on its way to being stopped.
pub struct Ended(Option<Session>);

/// Forget the player's stream NOW. Split from the telling-the-server part
/// so a player being closed can forget at once and tell in the background —
/// a late "forget" would otherwise take the next file's stream with it.
pub fn end() -> Ended {
    Ended(SESSION.lock().unwrap_or_else(|e| e.into_inner()).take())
}

pub async fn stop_ended(pool: &SqlitePool, ended: Ended) {
    let Some(ended) = ended.0 else { return };
    if ended.play_session.is_none() {
        return;
    }
    if let Ok(Some(server)) = jellyfin_for(pool, &ended.library_id).await {
        if let Server::Jellyfin(client) = &*server {
            stop_conversion(client, ended.play_session);
        }
    }
}

/// Load what the session now calls for, at the position playing. The pause
/// state carries over on its own (mpv keeps it across a load).
async fn reload(
    app: Option<&tauri::AppHandle>,
    client: &jellyfin::Client,
    inner: Arc<PlayerInner>,
    session: &mut Session,
) -> Result<(), String> {
    let known = ensure_known(client, session).await?;
    let (url, mut options, play_session) = stream_for(client, session, Some(&known)).await?;
    let position = player::run_mpv(inner.clone(), |mpv| Ok(mpv.get_property_double("time-pos"))).await?;
    if let Some(position) = position {
        options.insert(0, format!("start={position:.3}"));
    }
    remote::remember_playing(&url, &session.locator);
    // The server may take a few seconds to start a conversion: the window
    // shows it is working until the first frame of the new stream.
    if let Some(app) = app {
        let _ = app.emit("player-reloading", ());
    }
    let load = url.clone();
    player::run_mpv(inner, move |mpv| mpv.command(&["loadfile", &load, "replace", "-1", &options.join(",")])).await?;
    stop_conversion(client, session.play_session.take());
    session.play_session = play_session;
    Ok(())
}

/// While the original plays, the tracks in force are mpv's — note them, so
/// they carry into a conversion.
async fn note_player_tracks(inner: Arc<PlayerInner>, session: &mut Session) {
    let read = player::run_mpv(inner, |mpv| Ok((mpv.get_property_string("aid"), mpv.get_property_string("sid")))).await;
    let Ok((aid, sid)) = read else { return };
    if let Some(audio) = aid.and_then(|a| a.parse::<usize>().ok()) {
        session.audio = Some(audio);
    }
    if let Some(sid) = sid {
        session.sub = sid.parse::<usize>().ok();
        session.sub_set = true;
    }
}

// ---------------------------------------------------------------------------
// The menu
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct MenuOption {
    pub key: String,
    pub label: String,
}

/// The Quality group of the player's settings menu, for the file playing.
#[derive(Debug, Serialize)]
pub struct Menu {
    /// "Original · 4K · HDR10 · 62 Mbps".
    pub original: String,
    /// The steps that apply to this file, best first (key = "1080:10000").
    pub options: Vec<MenuOption>,
    /// The standing choice is Auto.
    pub auto: bool,
    /// What is playing: "original" or a step's key.
    pub playing: String,
    /// What is playing, in words ("Original", "1080p · 10 Mbps · SDR").
    pub playing_label: String,
}

fn menu_of(session: &Session, known: &Known) -> Menu {
    let mut steps = steps_for(&known.file);
    // What is playing is always listed, even where the fixed list and the
    // ladder don't hold it (a limit carried over from a larger file).
    if let Some(step) = session.plan {
        if !steps.contains(&step) {
            steps.push(step);
            steps.sort_by(|a, b| b.kbps.cmp(&a.kbps).then(b.height.cmp(&a.height)));
        }
    }
    Menu {
        original: original_label(&known.file),
        options: steps.iter().map(|s| MenuOption { key: s.key(), label: step_label(*s, &known.file) }).collect(),
        auto: session.choice == Choice::Auto,
        playing: session.plan.map_or("original".to_string(), Step::key),
        playing_label: session.plan.map_or("Original".to_string(), |s| step_label(s, &known.file)),
    }
}

/// The Quality menu for what the video player has loaded; None when that
/// isn't a Jellyfin video (a local file, another kind of server).
#[tauri::command]
pub async fn get_video_quality(state: State<'_, AppState>) -> Result<Option<Menu>, String> {
    menu(&state.app_db).await
}

pub(crate) async fn menu(pool: &SqlitePool) -> Result<Option<Menu>, String> {
    let Some(mut session) = session() else { return Ok(None) };
    let Some(server) = jellyfin_for(pool, &session.library_id).await? else { return Ok(None) };
    let Server::Jellyfin(client) = &*server else { unreachable!() };
    let known = ensure_known(client, &mut session).await?;
    let menu = menu_of(&session, &known);
    keep(session);
    Ok(Some(menu))
}

/// The viewer picked a quality. It becomes the standing choice, and what is
/// playing changes to match — a reload at the same position — unless this
/// file comes out the same under it. A choice the server refuses is not
/// kept: the error says why, and playback carries on as it was.
#[tauri::command]
pub async fn set_video_quality(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    choice: String,
) -> Result<Option<Menu>, String> {
    change(Some(&app), &state.app_db, player::current_player(&state).ok(), &choice).await
}

pub(crate) async fn change(
    app: Option<&tauri::AppHandle>,
    pool: &SqlitePool,
    player: Option<Arc<PlayerInner>>,
    choice: &str,
) -> Result<Option<Menu>, String> {
    let choice = Choice::parse(Some(choice));
    let save = || async {
        sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)")
            .bind(SETTING)
            .bind(choice.key())
            .execute(pool)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    };
    let Some(mut session) = session() else {
        save().await?;
        return Ok(None);
    };
    let Some(server) = jellyfin_for(pool, &session.library_id).await? else {
        save().await?;
        return Ok(None);
    };
    let Server::Jellyfin(client) = &*server else { unreachable!() };
    let known = ensure_known(client, &mut session).await?;
    let plan = plan_for(client, &session.library_id, choice, &known.file).await?;
    if plan != session.plan {
        let inner = player.ok_or("Player not initialised")?;
        if session.plan.is_none() {
            note_player_tracks(inner.clone(), &mut session).await;
        }
        let was = session.plan;
        session.plan = plan;
        if let Err(e) = reload(app, client, inner, &mut session).await {
            session.plan = was;
            keep(session);
            return Err(e);
        }
    }
    session.choice = choice;
    save().await?;
    let menu = menu_of(&session, &known);
    keep(session);
    Ok(Some(menu))
}

// ---------------------------------------------------------------------------
// Tracks while a conversion plays
// ---------------------------------------------------------------------------

/// The audio and subtitle menus while a conversion plays — the server's
/// lists, in the shape `get_player_tracks` gives. None while the original
/// plays (mpv's own list is right then).
pub fn converted_tracks() -> Option<Vec<serde_json::Value>> {
    let session = session()?;
    session.plan?;
    let known = session.known.as_ref()?;
    let audio_on = session.audio.or(known.default_audio);
    let sub_on = chosen_sub(&session, known);
    let row = |kind: &str, place: usize, track: &Track, on: Option<usize>| {
        serde_json::json!({
            "id": place as i64,
            "type": kind,
            "title": track.title,
            "lang": track.lang,
            "selected": on == Some(place),
            "albumart": false,
        })
    };
    let mut rows: Vec<serde_json::Value> =
        known.audio.iter().enumerate().map(|(i, t)| row("audio", i + 1, t, audio_on)).collect();
    rows.extend(known.subs.iter().enumerate().map(|(i, t)| row("sub", i + 1, t, sub_on)));
    Some(rows)
}

/// The viewer picked an audio or subtitle track (`id` 0 = subtitles off).
/// On the original — and on anything that isn't a Jellyfin video — that is
/// mpv's own track switch. On a conversion it is the server's: see the
/// module notes.
#[tauri::command]
pub async fn player_select_track(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    kind: String,
    id: i64,
) -> Result<(), String> {
    select_track(Some(&app), &state.app_db, player::current_player(&state)?, &kind, id).await
}

pub(crate) async fn select_track(
    app: Option<&tauri::AppHandle>,
    pool: &SqlitePool,
    inner: Arc<PlayerInner>,
    kind: &str,
    id: i64,
) -> Result<(), String> {
    let audio = kind == "audio";
    let place = usize::try_from(id).ok().filter(|p| *p > 0);
    let current = session();
    let converting = current.as_ref().is_some_and(|s| s.plan.is_some() && s.known.is_some());
    if !converting {
        if let Some(mut session) = current {
            if audio {
                session.audio = place.or(session.audio);
            } else {
                session.sub = place;
                session.sub_set = true;
            }
            keep(session);
        }
        return player::run_mpv(inner, move |mpv| {
            if audio {
                mpv.set_property_string("aid", &id.to_string())
            } else if id > 0 {
                mpv.set_property_string("sid", &id.to_string())?;
                mpv.set_property_string("sub-visibility", "yes")
            } else {
                mpv.set_property_string("sid", "no")
            }
        })
        .await;
    }
    let mut session = current.expect("converting implies a session");
    let known = session.known.clone().expect("converting implies the file is known");
    let Some(server) = jellyfin_for(pool, &session.library_id).await? else { return Ok(()) };
    let Server::Jellyfin(client) = &*server else { unreachable!() };

    if audio {
        let Some(place) = place.filter(|p| *p <= known.audio.len()) else { return Ok(()) };
        if session.audio.or(known.default_audio) == Some(place) {
            return Ok(());
        }
        let was = session.audio;
        session.audio = Some(place);
        if let Err(e) = reload(app, client, inner, &mut session).await {
            session.audio = was;
            keep(session);
            return Err(e);
        }
        keep(session);
        return Ok(());
    }

    let pictures = |place: Option<usize>| place.and_then(|p| known.subs.get(p - 1)).is_some_and(|t| !t.text);
    let before = chosen_sub(&session, &known);
    let place = place.filter(|p| *p <= known.subs.len());
    let (was_sub, was_set) = (session.sub, session.sub_set);
    session.sub = place;
    session.sub_set = true;
    if pictures(before) || pictures(place) {
        // In or out of a subtitle the server draws into the picture.
        if let Err(e) = reload(app, client, inner, &mut session).await {
            session.sub = was_sub;
            session.sub_set = was_set;
            keep(session);
            return Err(e);
        }
        keep(session);
        return Ok(());
    }
    let add = place
        .and_then(|p| known.subs.get(p - 1))
        .map(|t| (subtitle_address(client, &session, &known, t), t.title.clone().unwrap_or_default(), t.lang.clone().unwrap_or_default()));
    keep(session);
    player::run_mpv(inner, move |mpv| {
        // Drop the subtitle file loaded before, if any (an error = none was).
        let _ = mpv.command(&["sub-remove"]);
        match add {
            Some((address, title, lang)) => {
                mpv.command(&["sub-add", &address, "select", &title, &lang])?;
                mpv.set_property_string("sub-visibility", "yes")
            }
            None => Ok(()),
        }
    })
    .await
}

/// For Stats for nerds: whether the stream is the original or a conversion,
/// and to what. None when the player isn't on a Jellyfin video.
pub fn stats_line() -> Option<String> {
    let session = session()?;
    Some(match (session.plan, session.choice) {
        (None, Choice::Original) => "original file".to_string(),
        (None, Choice::Auto) => "original file (Auto)".to_string(),
        (None, Choice::Limit(limit)) => format!("original file (under the {} limit)", limit.label()),
        (Some(step), Choice::Auto) => format!("converted by the server to {} (Auto)", step.label()),
        (Some(step), _) => format!("converted by the server to {}", step.label()),
    })
}

/// A note for the viewer about quality (a refused conversion at the start
/// of a file) — a toast that stays.
pub fn tell(app: &tauri::AppHandle, note: &str) {
    let _ = app.emit("player-quality-note", note);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(width: i64, height: i64, mbps: f64) -> FileInfo {
        FileInfo { width, height, kbps: Some((mbps * 1000.0) as i64), range: None }
    }

    fn labels(file: &FileInfo) -> Vec<String> {
        steps_for(file).into_iter().map(Step::label).collect()
    }

    #[test]
    fn only_steps_that_change_something_are_offered() {
        // A 4K file with bitrate to spare: its own size every 20 Mbps from
        // 40 up, then the smaller fixed steps.
        assert_eq!(
            labels(&file(3840, 2160, 62.0)),
            ["4K · 60 Mbps", "4K · 40 Mbps", "1080p · 20 Mbps", "1080p · 10 Mbps", "720p · 4 Mbps", "480p · 1.5 Mbps"]
        );
        // A heavy 1080p file: nothing 4K, its own size at 40 and 20.
        assert_eq!(
            labels(&file(1920, 1080, 50.0)),
            ["1080p · 40 Mbps", "1080p · 20 Mbps", "1080p · 10 Mbps", "720p · 4 Mbps", "480p · 1.5 Mbps"]
        );
        // An ordinary 1080p episode at 8 Mbps.
        assert_eq!(labels(&file(1920, 1080, 8.0)), ["720p · 4 Mbps", "480p · 1.5 Mbps"]);
        // A small file under every step: the original is all there is.
        assert!(steps_for(&file(854, 480, 0.8)).is_empty());
        // A scope 4K film is 4K by its width.
        assert_eq!(labels(&file(3840, 1608, 45.0))[0], "4K · 40 Mbps");
        // Above 100 Mbps the ladder climbs by 100.
        assert_eq!(
            labels(&file(3840, 2160, 310.0))[..4],
            ["4K · 300 Mbps", "4K · 200 Mbps", "4K · 100 Mbps", "4K · 80 Mbps"]
        );
        // The server doesn't know the bitrate: the fixed steps up to its size.
        let unknown = FileInfo { width: 1920, height: 1080, kbps: None, range: None };
        assert_eq!(labels(&unknown), ["1080p · 20 Mbps", "1080p · 10 Mbps", "720p · 4 Mbps", "480p · 1.5 Mbps"]);
    }

    #[test]
    fn a_limit_is_held_against_each_file() {
        let limit = Step { height: 2160, kbps: 40_000 };
        // Their three-video queue: over, under, over again.
        assert_eq!(resolve(limit, &file(3840, 2160, 70.0)), Some(limit));
        assert_eq!(resolve(limit, &file(1280, 720, 4.0)), None);
        assert_eq!(resolve(limit, &file(3840, 2160, 55.0)), Some(limit));
        // A smaller file over the limit keeps its own size at the limit.
        assert_eq!(resolve(limit, &file(1920, 1080, 50.0)), Some(Step { height: 1080, kbps: 40_000 }));
        // Exactly at the limit is under it.
        assert_eq!(resolve(limit, &file(3840, 2160, 40.0)), None);
        // A smaller step on a larger file shrinks it.
        let small = Step { height: 720, kbps: 4_000 };
        assert_eq!(resolve(small, &file(3840, 2160, 70.0)), Some(small));
        // …but never a file already under the bitrate, whatever its size.
        assert_eq!(resolve(small, &file(1920, 1080, 3.0)), None);
    }

    #[test]
    fn auto_spends_most_of_the_connection_and_no_more() {
        let film = file(3840, 2160, 62.0);
        // 100 Mbps measured: 80 to spend, the original fits.
        assert_eq!(resolve_auto(100_000_000.0, &film), None);
        // 30 Mbps: 24 to spend — the best step under it.
        assert_eq!(resolve_auto(30_000_000.0, &film), Some(Step { height: 1080, kbps: 20_000 }));
        // 6 Mbps: 4.8 to spend.
        assert_eq!(resolve_auto(6_000_000.0, &film), Some(Step { height: 720, kbps: 4_000 }));
        // Nothing fits: the smallest there is.
        assert_eq!(resolve_auto(500_000.0, &film), Some(Step { height: 480, kbps: 1_500 }));
        // A file with no steps under it plays as it is.
        assert_eq!(resolve_auto(500_000.0, &file(640, 480, 0.8)), None);
    }

    #[test]
    fn the_width_asked_for_fits_the_picture() {
        let hd = Step { height: 1080, kbps: 10_000 };
        let small = Step { height: 720, kbps: 4_000 };
        // 16:9 and scope: the usual width (scope keeps its shape under it).
        assert_eq!(max_width(hd, &file(3840, 2160, 60.0)), 1920);
        assert_eq!(max_width(hd, &file(3840, 1608, 60.0)), 1920);
        // 4:3: narrower, so the height is the step's (960 x 720).
        assert_eq!(max_width(small, &file(1440, 1080, 20.0)), 960);
        // Never wider than the file itself.
        assert_eq!(max_width(Step { height: 1080, kbps: 40_000 }, &file(1920, 1080, 50.0)), 1920);
        assert_eq!(max_width(Step { height: 2160, kbps: 40_000 }, &file(3840, 2160, 80.0)), 3840);
    }

    #[test]
    fn a_choice_reads_back_as_written() {
        for choice in [Choice::Original, Choice::Auto, Choice::Limit(Step { height: 1080, kbps: 10_000 })] {
            assert_eq!(Choice::parse(Some(&choice.key())), choice);
        }
        assert_eq!(Choice::parse(None), Choice::Original);
        assert_eq!(Choice::parse(Some("nonsense")), Choice::Original);
        assert_eq!(Choice::parse(Some("0:0")), Choice::Original);
    }

    #[test]
    fn the_menu_words_say_what_the_file_is() {
        let mut film = file(3840, 2160, 62.4);
        assert_eq!(original_label(&film), "Original · 4K · 62 Mbps");
        film.range = range_label(Some("DOVIWithHDR10"));
        assert_eq!(original_label(&film), "Original · 4K · Dolby Vision · 62 Mbps");
        // On an HDR file every step says what the server will make of it.
        assert_eq!(step_label(Step { height: 1080, kbps: 10_000 }, &film), "1080p · 10 Mbps · SDR");
        assert_eq!(original_label(&file(1920, 1080, 7.4)), "Original · 1080p · 7.4 Mbps");
        assert_eq!(range_label(Some("SDR")), None);
        assert_eq!(range_label(Some("HDR10Plus")), Some("HDR10+"));
    }

    #[test]
    fn the_servers_streams_line_up_with_the_players_numbering() {
        let stream = |kind: &str, index: i64, external: bool| jellyfin::MediaStream {
            kind: Some(kind.to_string()),
            index: Some(index),
            is_external: external,
            is_text_subtitle_stream: kind == "Subtitle" && index != 4,
            width: (kind == "Video").then_some(3840),
            height: (kind == "Video").then_some(2160),
            video_range_type: (kind == "Video").then(|| "HDR10".to_string()),
            ..Default::default()
        };
        let source = jellyfin::MediaSource {
            id: Some("src".to_string()),
            bitrate: Some(62_000_000),
            // The server lists an outside subtitle file first here.
            media_streams: vec![
                stream("Subtitle", 5, true),
                stream("Video", 0, false),
                stream("Audio", 1, false),
                stream("Audio", 2, false),
                stream("Subtitle", 3, false),
                stream("Subtitle", 4, false),
            ],
            default_audio_stream_index: Some(2),
            default_subtitle_stream_index: Some(-1),
            ..Default::default()
        };
        let known = known_from(source).unwrap();
        assert_eq!(known.file, FileInfo { width: 3840, height: 2160, kbps: Some(62_000), range: Some("HDR10") });
        assert_eq!(known.audio.iter().map(|t| t.index).collect::<Vec<_>>(), [1, 2]);
        // The file's own subtitles first, in order; the outside file last.
        assert_eq!(known.subs.iter().map(|t| t.index).collect::<Vec<_>>(), [3, 4, 5]);
        assert_eq!(known.subs.iter().map(|t| t.text).collect::<Vec<_>>(), [true, false, true]);
        assert_eq!(known.default_audio, Some(2));
        assert_eq!(known.default_sub, None);
    }
}
