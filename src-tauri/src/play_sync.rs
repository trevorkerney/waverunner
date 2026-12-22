//! Music plays shared with a media server.
//!
//! For a server music library the SERVER holds how many times the account
//! has played each track and when it last did — one number and one date,
//! fed by every app of the account (their call, 2026-12-21: "all devices
//! should contribute to the same track played count"). `remote_track_play`
//! is this app's COPY of them: a server library's play counts read from
//! it, and Recently played lists the plays made in other apps from it.
//! This computer's own `music_play` log goes on being written as before.
//!
//!   UP    Jellyfin counts a play the moment a track STARTS, as every
//!         Jellyfin app does (their pick), so the music player reports
//!         start, progress, pauses and stop the way the video player does —
//!         which also puts the track on the server's dashboard. A Subsonic
//!         server is told what is playing when a track starts, and is sent
//!         the play itself once the track has really been listened to
//!         (half of it, or four minutes): the rule apps of that family
//!         follow, and the one this app's own log already keeps.
//!   DOWN  The server's numbers replace the copy: for the whole library
//!         at every refresh and when the library is opened (`pull`), and
//!         for the one track just played, read straight back.
//!
//! A play the server never heard (it couldn't be reached) waits in
//! `music_play_unsent` with its time and is added to the server's count
//! the next time the server answers.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use sqlx::SqlitePool;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::mpsc;

use crate::jellyfin::{PlayReport, PlayStage, UserData};
use crate::remote::{self, Server};
use crate::subsonic;
use crate::watch_sync::{local_time, server_time};
use crate::AppState;

/// Heard by the frontend: a server library's play counts or last-played
/// dates changed here — re-read what shows them.
const CHANGED: &str = "music-plays-changed";

/// How often a Jellyfin server hears where a playing track is, and how
/// often it hears a paused one is still open (it forgets a silent player).
const PLAYING_EVERY: Duration = Duration::from_secs(10);
const PAUSED_EVERY: Duration = Duration::from_secs(30);
/// How long the reporting task waits for news before looking whether a
/// paused track is due a sign of life.
const QUIET: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// What a server says, and the copy of it
// ---------------------------------------------------------------------------

/// What a server holds about the account's plays of one track.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Heard {
    pub count: i64,
    /// UTC, as this database writes times.
    pub last: Option<String>,
}

impl Heard {
    pub(crate) fn jellyfin(data: Option<&UserData>) -> Self {
        data.map(|d| Heard {
            count: d.play_count.max(0),
            last: d.last_played_date.as_deref().and_then(local_time),
        })
        .unwrap_or_default()
    }

    pub(crate) fn subsonic(song: &subsonic::Song) -> Self {
        Heard {
            count: song.play_count.unwrap_or(0).max(0),
            last: song.played.as_deref().and_then(local_time),
        }
    }

    /// Never played, as far as the server knows.
    fn nothing(&self) -> bool {
        self.count <= 0 && self.last.is_none()
    }
}

/// Where a batch of the server's numbers came from.
#[derive(Clone, Copy)]
enum Source {
    /// Read straight back after a play made here: the date is this app's
    /// own doing, not another app's.
    Own,
    /// Read from the server in a sweep that began at this moment. A track
    /// played here since then keeps what its own read-back said.
    Sweep(Instant),
}

/// Track id → when its numbers were last read back after a play here.
static OWN_READS: LazyLock<Mutex<HashMap<i64, Instant>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Make the copy say what the server said. `whole` = `heard` covers the
/// entire library, so a track of it that isn't named has no plays there.
/// Returns whether anything changed.
async fn keep(
    pool: &SqlitePool,
    library_id: &str,
    heard: &HashMap<i64, Heard>,
    whole: bool,
    source: Source,
) -> Result<bool, String> {
    let fresh: HashSet<i64> = match source {
        Source::Own => HashSet::new(),
        Source::Sweep(began) => OWN_READS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, at)| **at >= began)
            .map(|(id, _)| *id)
            .collect(),
    };
    type Row = (i64, i64, Option<String>, Option<String>);
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let mut known: HashMap<i64, (i64, Option<String>, Option<String>)> = HashMap::new();
    if whole {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT rp.track_id, rp.play_count, rp.last_played, rp.own_played FROM remote_track_play rp
             JOIN media_entry me ON me.id = rp.track_id WHERE me.library_id = ?",
        )
        .bind(library_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        known.extend(rows.into_iter().map(|(id, count, last, own)| (id, (count, last, own))));
    } else {
        for track_id in heard.keys() {
            let row: Option<Row> = sqlx::query_as(
                "SELECT track_id, play_count, last_played, own_played FROM remote_track_play WHERE track_id = ?",
            )
            .bind(track_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
            if let Some((id, count, last, own)) = row {
                known.insert(id, (count, last, own));
            }
        }
    }

    let own = matches!(source, Source::Own);
    let mut changed = false;
    for (track_id, said) in heard {
        if fresh.contains(track_id) {
            continue;
        }
        let old = known.get(track_id);
        if said.nothing() {
            if old.is_some() {
                sqlx::query("DELETE FROM remote_track_play WHERE track_id = ?")
                    .bind(track_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| e.to_string())?;
                changed = true;
            }
            continue;
        }
        if old.is_some_and(|(count, last, mine)| *count == said.count && *last == said.last && (!own || *mine == said.last)) {
            continue;
        }
        let sql = if own {
            "INSERT INTO remote_track_play (track_id, play_count, last_played, own_played) VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(track_id) DO UPDATE SET
                play_count = excluded.play_count, last_played = excluded.last_played, own_played = excluded.own_played"
        } else {
            "INSERT INTO remote_track_play (track_id, play_count, last_played) VALUES (?1, ?2, ?3)
             ON CONFLICT(track_id) DO UPDATE SET
                play_count = excluded.play_count, last_played = excluded.last_played"
        };
        sqlx::query(sql)
            .bind(track_id)
            .bind(said.count)
            .bind(&said.last)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        changed = true;
    }
    if whole {
        for track_id in known.keys() {
            if heard.contains_key(track_id) || fresh.contains(track_id) {
                continue;
            }
            sqlx::query("DELETE FROM remote_track_play WHERE track_id = ?")
                .bind(track_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
            changed = true;
        }
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    if own {
        let mut reads = OWN_READS.lock().unwrap_or_else(|e| e.into_inner());
        if reads.len() > 4096 {
            reads.clear();
        }
        let now = Instant::now();
        reads.extend(heard.keys().map(|id| (*id, now)));
    }
    Ok(changed)
}

/// The server item behind a track, with its library — None for a file of
/// a local library.
async fn track_item(pool: &SqlitePool, track_id: i64) -> Option<(String, String)> {
    let path: String = sqlx::query_scalar("SELECT file_path FROM track WHERE id = ?")
        .bind(track_id)
        .fetch_optional(pool)
        .await
        .ok()??;
    remote::parse_locator(&path)
}

/// A music library's server, from its saved sign-in.
async fn music_server(pool: &SqlitePool, library_id: &str) -> Option<Arc<Server>> {
    match remote::client_for(pool, library_id).await {
        Ok((server, false)) => Some(server),
        _ => None,
    }
}

/// Server item id → track, for every track of a library.
async fn library_tracks(pool: &SqlitePool, library_id: &str) -> Result<HashMap<String, i64>, String> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT t.id, t.file_path FROM track t JOIN media_entry me ON me.id = t.id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, path)| remote::parse_locator(&path).map(|(_, item)| (item, id)))
        .collect())
}

/// Ask the server for one track's numbers.
async fn hear(server: &Server, item_id: &str) -> Result<Heard, String> {
    match server {
        Server::Jellyfin(client) => client.user_data(item_id).await.map(|d| Heard::jellyfin(Some(&d))),
        Server::Subsonic(client) => client.song(item_id).await.map(|s| Heard::subsonic(&s)),
    }
}

/// Read one track's numbers straight back after a play made here, and
/// keep them. Returns whether the copy changed.
async fn read_back(pool: &SqlitePool, server: &Server, library_id: &str, track_id: i64, item_id: &str) -> bool {
    match hear(server, item_id).await {
        Ok(said) => keep(pool, library_id, &HashMap::from([(track_id, said)]), false, Source::Own)
            .await
            .unwrap_or_else(|e| {
                eprintln!("plays: couldn't keep the server's count: {e}");
                false
            }),
        Err(e) => {
            eprintln!("plays: couldn't read the server's count back: {e}");
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Plays the server hasn't heard
// ---------------------------------------------------------------------------

/// Whether `music_play_unsent` may hold anything (so the common case costs
/// no query). True until a look finds it empty.
static WAITING: AtomicBool = AtomicBool::new(true);

/// Keep a play for later. `played_at` None = now.
async fn wait(pool: &SqlitePool, track_id: i64, played_at: Option<&str>) {
    let _ = sqlx::query("INSERT INTO music_play_unsent (track_id, played_at) VALUES (?1, COALESCE(?2, datetime('now')))")
        .bind(track_id)
        .bind(played_at)
        .execute(pool)
        .await;
    WAITING.store(true, Ordering::SeqCst);
}

/// Send the plays the server never heard, for one library (or all), each
/// with the time it happened. Returns whether the copy changed.
async fn send_waiting(pool: &SqlitePool, only: Option<&str>) -> bool {
    if !WAITING.load(Ordering::SeqCst) {
        return false;
    }
    let rows: Vec<(i64, i64, String, i64)> = sqlx::query_as(
        "SELECT id, track_id, played_at, CAST(strftime('%s', played_at) AS INTEGER) FROM music_play_unsent ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    if rows.is_empty() {
        WAITING.store(false, Ordering::SeqCst);
        return false;
    }
    // A server that doesn't answer isn't asked again for every row.
    let mut away: HashSet<String> = HashSet::new();
    let mut changed = false;
    for (id, track_id, played_at, secs) in rows {
        let forget = || async {
            let _ = sqlx::query("DELETE FROM music_play_unsent WHERE id = ?").bind(id).execute(pool).await;
        };
        let Some((library_id, item_id)) = track_item(pool, track_id).await else {
            // The track is gone, or is a local file after all.
            forget().await;
            continue;
        };
        if only.is_some_and(|o| o != library_id) || away.contains(&library_id) {
            continue;
        }
        let Some(server) = music_server(pool, &library_id).await else { continue };
        let sent = match &*server {
            // Jellyfin has no "add a play at this time": the count is read
            // and written back one higher, and the date only moves forward.
            Server::Jellyfin(client) => match client.user_data(&item_id).await {
                Ok(theirs) => {
                    let last = match theirs.last_played_date.as_deref().and_then(local_time) {
                        Some(there) if there > played_at => there,
                        _ => played_at.clone(),
                    };
                    client.set_play_count(&item_id, theirs.play_count.max(0) + 1, &server_time(&last)).await
                }
                Err(e) => Err(e),
            },
            Server::Subsonic(client) => client.scrobble(&item_id, Some(secs * 1000), true).await,
        };
        match sent {
            Ok(()) => {
                forget().await;
                changed |= read_back(pool, &server, &library_id, track_id, &item_id).await;
            }
            Err(e) => {
                eprintln!("plays: a kept play still couldn't be sent ({e})");
                away.insert(library_id);
            }
        }
    }
    changed
}

// ---------------------------------------------------------------------------
// Up: the play in the music player
// ---------------------------------------------------------------------------

/// The server track the music player has open.
struct Now {
    pool: SqlitePool,
    server: Arc<Server>,
    library_id: String,
    track_id: i64,
    item_id: String,
    position_secs: f64,
    paused: bool,
    last_sent: Instant,
}

impl Now {
    fn report(&self) -> PlayReport {
        // Whether the server is converting it (music_quality.rs), so its
        // dashboard says what is really going out.
        let (converted, play_session) =
            crate::music_quality::playing(&self.library_id, &self.item_id).unwrap_or((false, None));
        PlayReport {
            item_id: self.item_id.clone(),
            position_secs: self.position_secs,
            paused: self.paused,
            converted,
            play_session,
            ..Default::default()
        }
    }
}

enum Msg {
    Started { pool: SqlitePool, track_id: i64 },
    Beat { position_secs: f64, paused: bool },
    Counted { pool: SqlitePool, play_row: i64 },
    Ended { position_secs: Option<f64> },
}

/// A Jellyfin track is playing in the music player right now (not
/// paused). This app has ONE session on the server, shared by both
/// players, so the paused one stays quiet there meanwhile.
static SOUNDING: AtomicBool = AtomicBool::new(false);

pub(crate) fn sounding() -> bool {
    SOUNDING.load(Ordering::SeqCst)
}

/// The track that was open is over: a Jellyfin server is told it stopped,
/// and its numbers are read back (a track heard to its end gets a new
/// last-played date there). Returns whether the copy changed.
async fn close(now: &mut Option<Now>) -> bool {
    let Some(was) = now.take() else { return false };
    let Server::Jellyfin(client) = &*was.server else { return false };
    match client.report_play(PlayStage::Stopped, &was.report()).await {
        Ok(()) => read_back(&was.pool, &was.server, &was.library_id, was.track_id, &was.item_id).await,
        // Nothing is lost with an unheard stop: the play was counted at
        // its start, and the server closes a silent session by itself.
        Err(_) => false,
    }
}

/// A track began in the music player. Returns whether the copy changed.
async fn on_started(now: &mut Option<Now>, pool: &SqlitePool, track_id: i64) -> bool {
    let mut changed = close(now).await;
    let Some((library_id, item_id)) = track_item(pool, track_id).await else { return changed };
    let Some(server) = music_server(pool, &library_id).await else { return changed };
    let open = Now {
        pool: pool.clone(),
        server: server.clone(),
        library_id: library_id.clone(),
        track_id,
        item_id: item_id.clone(),
        position_secs: 0.0,
        paused: false,
        last_sent: Instant::now(),
    };
    match &*server {
        Server::Jellyfin(client) => match client.report_play(PlayStage::Started, &open.report()).await {
            Ok(()) => {
                changed |= read_back(pool, &server, &library_id, track_id, &item_id).await;
                changed |= send_waiting(pool, Some(&library_id)).await;
            }
            Err(e) => {
                eprintln!("plays: the server didn't hear the start ({e}); kept to send later");
                wait(pool, track_id, None).await;
            }
        },
        // "Now playing" — counts nothing; the play itself goes up from
        // `on_counted`.
        Server::Subsonic(client) => {
            let _ = client.scrobble(&item_id, None, false).await;
        }
    }
    *now = Some(open);
    changed
}

/// Where the open track is. A Jellyfin server hears it every few seconds,
/// and at once when it is paused or picked up again.
async fn on_beat(now: &mut Option<Now>, position_secs: f64, paused: bool) {
    let Some(open) = now.as_mut() else { return };
    let was_paused = open.paused;
    open.position_secs = position_secs;
    open.paused = paused;
    let Server::Jellyfin(client) = &*open.server else { return };
    let every = if paused { PAUSED_EVERY } else { PLAYING_EVERY };
    if was_paused == paused && open.last_sent.elapsed() < every {
        return;
    }
    open.last_sent = Instant::now();
    // A report that doesn't arrive is made up for by the next one.
    let _ = client.report_play(PlayStage::Progress, &open.report()).await;
}

/// Nothing has happened for a while: a paused Jellyfin track is due a sign
/// of life, unless the video player has the session.
async fn on_quiet(now: &mut Option<Now>) {
    let Some(open) = now.as_mut() else { return };
    if !open.paused || open.last_sent.elapsed() < PAUSED_EVERY || crate::watch_sync::showing() {
        return;
    }
    let Server::Jellyfin(client) = &*open.server else { return };
    open.last_sent = Instant::now();
    let _ = client.report_play(PlayStage::Progress, &open.report()).await;
}

/// A play in this app's own log (`music_play` row) has just become a real
/// listen. A Subsonic server is sent it, with the time the track started.
/// Returns whether the copy changed.
async fn on_counted(pool: &SqlitePool, play_row: i64) -> bool {
    let row: Option<(i64, String, i64)> = sqlx::query_as(
        "SELECT track_id, started_at, CAST(strftime('%s', started_at) AS INTEGER) FROM music_play WHERE id = ?",
    )
    .bind(play_row)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let Some((track_id, started_at, secs)) = row else { return false };
    let Some((library_id, item_id)) = track_item(pool, track_id).await else { return false };
    let Some(server) = music_server(pool, &library_id).await else { return false };
    let Server::Subsonic(client) = &*server else { return false };
    match client.scrobble(&item_id, Some(secs * 1000), true).await {
        Ok(()) => {
            let mut changed = read_back(pool, &server, &library_id, track_id, &item_id).await;
            changed |= send_waiting(pool, Some(&library_id)).await;
            changed
        }
        Err(e) => {
            eprintln!("plays: the server didn't hear the play ({e}); kept to send later");
            wait(pool, track_id, Some(&started_at)).await;
            false
        }
    }
}

async fn handle(now: &mut Option<Now>, msg: Msg) -> bool {
    match msg {
        Msg::Started { pool, track_id } => on_started(now, &pool, track_id).await,
        Msg::Beat { position_secs, paused } => {
            on_beat(now, position_secs, paused).await;
            false
        }
        Msg::Counted { pool, play_row } => on_counted(&pool, play_row).await,
        Msg::Ended { position_secs } => {
            if let (Some(open), Some(position_secs)) = (now.as_mut(), position_secs) {
                open.position_secs = position_secs;
            }
            close(now).await
        }
    }
}

/// The one task that talks to servers about the music player's plays, in
/// the order things happened — a stop must never overtake its start.
static REPORTS: LazyLock<mpsc::UnboundedSender<(Option<AppHandle>, Msg)>> = LazyLock::new(|| {
    let (tx, mut rx) = mpsc::unbounded_channel::<(Option<AppHandle>, Msg)>();
    tauri::async_runtime::spawn(async move {
        let mut now: Option<Now> = None;
        loop {
            match tokio::time::timeout(QUIET, rx.recv()).await {
                Ok(Some((app, msg))) => {
                    let changed = handle(&mut now, msg).await;
                    if let (true, Some(app)) = (changed, app) {
                        let _ = app.emit(CHANGED, ());
                    }
                }
                Ok(None) => break,
                Err(_) => on_quiet(&mut now).await,
            }
            let sounding = now.as_ref().is_some_and(|n| !n.paused && matches!(&*n.server, Server::Jellyfin(_)));
            SOUNDING.store(sounding, Ordering::SeqCst);
        }
    });
    tx
});

fn pool_of(app: &AppHandle) -> SqlitePool {
    app.state::<AppState>().app_db.clone()
}

/// A track began in the music player (a file of a local library costs one
/// lookup and nothing more).
pub fn started(app: &AppHandle, track_id: i64) {
    let _ = REPORTS.send((Some(app.clone()), Msg::Started { pool: pool_of(app), track_id }));
}

/// When the last beat went to the reporting task, and whether it said
/// paused.
static LAST_BEAT: LazyLock<Mutex<Option<(Instant, bool)>>> = LazyLock::new(|| Mutex::new(None));

/// The music player's place, as often as it likes to say: passed on once a
/// second, and at once when paused or picked up again.
pub fn beat(position_secs: f64, paused: bool) {
    {
        let mut last = LAST_BEAT.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|(at, was)| was == paused && at.elapsed() < Duration::from_secs(1)) {
            return;
        }
        *last = Some((Instant::now(), paused));
    }
    let _ = REPORTS.send((None, Msg::Beat { position_secs, paused }));
}

/// A row of this app's play log just became a real listen.
pub fn counted(app: &AppHandle, play_row: i64) {
    let _ = REPORTS.send((Some(app.clone()), Msg::Counted { pool: pool_of(app), play_row }));
}

/// The music player has nothing open any more (stopped, or the queue ran
/// out). `position_secs` is where the track was, when known.
pub fn ended(app: &AppHandle, position_secs: Option<f64>) {
    let _ = REPORTS.send((Some(app.clone()), Msg::Ended { position_secs }));
}

// ---------------------------------------------------------------------------
// Down: the server's numbers
// ---------------------------------------------------------------------------

/// What a refresh read about every track of a library (by locator), kept
/// as the copy. A refresh reads everything, so a track it doesn't name
/// with plays has none.
pub(crate) async fn keep_refreshed(
    pool: &SqlitePool,
    library_id: &str,
    said: Vec<(String, Heard)>,
    read_from: Instant,
) -> Result<(), String> {
    let tracks = library_tracks(pool, library_id).await?;
    let heard: HashMap<i64, Heard> = said
        .into_iter()
        .filter_map(|(locator, heard)| {
            let (_, item) = remote::parse_locator(&locator)?;
            tracks.get(&item).map(|id| (*id, heard))
        })
        .collect();
    keep(pool, library_id, &heard, true, Source::Sweep(read_from)).await.map(|_| ())
}

/// Libraries being read right now, so two reads of one never overlap.
static PULLING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Read a server music library's plays from its server and make the copy
/// match. Ok(false) = nothing differed (or not such a library).
pub(crate) async fn pull(pool: &SqlitePool, library_id: &str) -> Result<bool, String> {
    if !remote::is_remote(pool, library_id).await {
        return Ok(false);
    }
    let (server, video) = remote::client_for(pool, library_id).await?;
    if video {
        return Ok(false);
    }
    if !PULLING.lock().unwrap_or_else(|e| e.into_inner()).insert(library_id.to_string()) {
        return Ok(false);
    }
    let result = pull_from(pool, library_id, &server).await;
    PULLING.lock().unwrap_or_else(|e| e.into_inner()).remove(library_id);
    result
}

async fn pull_from(pool: &SqlitePool, library_id: &str, server: &Server) -> Result<bool, String> {
    let began = Instant::now();
    let mut changed = send_waiting(pool, Some(library_id)).await;
    let tracks = library_tracks(pool, library_id).await?;
    let views = remote::selected_views(pool, library_id).await?;
    match server {
        // Every song the account has ever played, in one sweep: whatever
        // isn't among them has no plays.
        Server::Jellyfin(client) => {
            let mut heard: HashMap<i64, Heard> = HashMap::new();
            for (view_id, _, _) in &views {
                for item in client.played_songs(view_id).await? {
                    if let Some(track_id) = tracks.get(&item.id) {
                        heard.insert(*track_id, Heard::jellyfin(item.user_data.as_ref()));
                    }
                }
            }
            changed |= keep(pool, library_id, &heard, true, Source::Sweep(began)).await?;
        }
        Server::Subsonic(client) => {
            let heard = subsonic_recent(client, library_id, &views, &tracks).await?;
            changed |= keep(pool, library_id, &heard, false, Source::Sweep(began)).await?;
        }
    }
    Ok(changed)
}

/// What a Subsonic server's album list says of one album's plays: when it
/// was last played and how many plays it has. Both change with any play of
/// any of its songs, in any app.
type AlbumPlays = (Option<String>, Option<i64>);

/// Library → what each played album's list entry said at the last read.
/// An album whose entry still says the same has had no play since, and
/// isn't opened again.
static SEEN: LazyLock<Mutex<HashMap<String, HashMap<String, AlbumPlays>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// How many albums a Subsonic read opens at most: the first read since
/// the app started — nothing to compare with yet, so only the most
/// recently played (the last refresh read the rest) — and any later one.
const FIRST_OPEN: usize = 30;
const LATER_OPEN: usize = 200;

/// A Subsonic server's plays since the last look. Its list of played
/// albums (cheap: no songs) is read whole, most recently played first;
/// the albums whose entry changed since the last read are opened for
/// their songs' numbers. A server whose list says nothing about plays
/// has its most recently played albums opened every time.
async fn subsonic_recent(
    client: &subsonic::Client,
    library_id: &str,
    views: &[(String, String, String)],
    tracks: &HashMap<String, i64>,
) -> Result<HashMap<i64, Heard>, String> {
    const PAGE: usize = 500;
    let before = SEEN.lock().unwrap_or_else(|e| e.into_inner()).get(library_id).cloned();
    let mut after: HashMap<String, AlbumPlays> = HashMap::new();
    let mut open: Vec<String> = Vec::new();
    for (view_id, _, _) in views {
        let mut offset = 0usize;
        loop {
            let page = client.recent_albums(Some(view_id), PAGE, offset).await?;
            let got = page.len();
            for album in page {
                if album.id.is_empty() || after.contains_key(&album.id) {
                    continue;
                }
                let says: AlbumPlays = (album.played, album.play_count);
                let silent = says == (None, None);
                let was = before.as_ref().and_then(|b| b.get(&album.id));
                let (stale, room) = match &before {
                    None => (true, FIRST_OPEN),
                    Some(_) if silent => (true, FIRST_OPEN),
                    Some(_) => (was != Some(&says), LATER_OPEN),
                };
                if !stale {
                    after.insert(album.id, says);
                } else if open.len() < room {
                    open.push(album.id.clone());
                    after.insert(album.id, says);
                } else if before.is_none() {
                    // Beyond the first read's reach: as the last refresh
                    // left it.
                    after.insert(album.id, says);
                } else if let Some(was) = was {
                    // No room this time: still owed, so it stays as it was.
                    after.insert(album.id, was.clone());
                }
            }
            if got < PAGE {
                break;
            }
            offset += got;
        }
    }
    let mut heard: HashMap<i64, Heard> = HashMap::new();
    for album_id in open {
        for song in client.album(&album_id).await?.song {
            if let Some(track_id) = tracks.get(&song.id) {
                heard.insert(*track_id, Heard::subsonic(&song));
            }
        }
    }
    // Only once every album was read: a failure above leaves the last
    // read's notes, so the same albums are opened next time.
    SEEN.lock().unwrap_or_else(|e| e.into_inner()).insert(library_id.to_string(), after);
    Ok(heard)
}

/// Read a server music library's plays from its server now. The frontend
/// calls this when the app starts and when such a library is opened; it
/// hears `music-plays-changed` if anything differed.
#[tauri::command]
pub async fn sync_music_plays(app: AppHandle, state: State<'_, AppState>, library_id: String) -> Result<bool, String> {
    let changed = pull(&state.app_db, &library_id).await?;
    if changed {
        let _ = app.emit(CHANGED, ());
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn fresh_pool(tag: &str) -> (SqlitePool, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("wr-play-sync-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::db::create_app_pool(&dir.join("t.db")).await.unwrap();
        (pool, dir)
    }

    /// A library with one album (entry id `album`) of tracks; `items` are
    /// the tracks' server ids (None = a file of a local library). Track
    /// ids follow the album's: album + 1, album + 2, …. (Each test takes
    /// its own range of ids: what was read back after a play is
    /// remembered per track id for the whole process.)
    async fn library(pool: &SqlitePool, id: &str, source: &str, album: i64, items: &[Option<&str>]) {
        sqlx::query("INSERT INTO library (id, name, format, source) VALUES (?, 'Music', 'music', ?)")
            .bind(id)
            .bind(source)
            .execute(pool)
            .await
            .unwrap();
        let entry = |entry_id: i64, parent: Option<i64>, kind: &'static str| {
            sqlx::query(
                "INSERT INTO media_entry (id, library_id, parent_id, entry_type_id)
                 VALUES (?, ?, ?, (SELECT id FROM media_entry_type WHERE name = ?))",
            )
            .bind(entry_id)
            .bind(id.to_string())
            .bind(parent)
            .bind(kind)
        };
        entry(album, None, "album").execute(pool).await.unwrap();
        sqlx::query("INSERT INTO album (id, title) VALUES (?, 'An album')").bind(album).execute(pool).await.unwrap();
        for (n, item) in items.iter().enumerate() {
            let track = album + 1 + n as i64;
            entry(track, Some(album), "track").execute(pool).await.unwrap();
            let path = match item {
                Some(item) => remote::locator(id, item),
                None => format!("An album/{n}.flac"),
            };
            sqlx::query("INSERT INTO track (id, title, file_path) VALUES (?, ?, ?)")
                .bind(track)
                .bind(format!("Track {n}"))
                .bind(path)
                .execute(pool)
                .await
                .unwrap();
        }
    }

    fn said(count: i64, last: Option<&str>) -> Heard {
        Heard { count, last: last.map(str::to_string) }
    }

    async fn copy(pool: &SqlitePool, track_id: i64) -> Option<(i64, Option<String>, Option<String>)> {
        sqlx::query_as("SELECT play_count, last_played, own_played FROM remote_track_play WHERE track_id = ?")
            .bind(track_id)
            .fetch_optional(pool)
            .await
            .unwrap()
    }

    #[test]
    fn a_servers_numbers_are_read_leniently() {
        let data: UserData =
            serde_json::from_value(serde_json::json!({"PlayCount": 3, "LastPlayedDate": "2026-12-20T05:12:33.1234567Z"})).unwrap();
        assert_eq!(Heard::jellyfin(Some(&data)), said(3, Some("2026-12-20 05:12:33")));
        assert_eq!(Heard::jellyfin(None), said(0, None));
        let song: subsonic::Song =
            serde_json::from_value(serde_json::json!({"id": "s1", "playCount": 2, "played": "2026-12-20T05:12:33.000Z"})).unwrap();
        assert_eq!(Heard::subsonic(&song), said(2, Some("2026-12-20 05:12:33")));
        // A server that says nothing about plays means none.
        let bare: subsonic::Song = serde_json::from_value(serde_json::json!({"id": "s2"})).unwrap();
        assert!(Heard::subsonic(&bare).nothing());
    }

    /// The copy follows the server: a whole read replaces it, a track the
    /// server no longer counts loses its row, and a play made here is not
    /// undone by a sweep that began reading before it.
    #[tokio::test]
    async fn the_copy_follows_the_server() {
        let (pool, dir) = fresh_pool("copy").await;
        library(&pool, "L", "jellyfin", 100, &[Some("a"), Some("b"), Some("c")]).await;
        let (a, b, c) = (101, 102, 103);
        let began = Instant::now();

        let first = HashMap::from([(a, said(3, Some("2026-12-20 05:00:00"))), (b, said(1, Some("2026-12-19 01:00:00")))]);
        assert!(keep(&pool, "L", &first, true, Source::Sweep(began)).await.unwrap());
        assert_eq!(copy(&pool, a).await, Some((3, Some("2026-12-20 05:00:00".to_string()), None)));
        assert_eq!(copy(&pool, c).await, None);
        // The same again changes nothing.
        assert!(!keep(&pool, "L", &first, true, Source::Sweep(began)).await.unwrap());

        // A play made here, read straight back: the date is this app's own.
        let mine = HashMap::from([(c, said(1, Some("2026-12-21 09:00:00")))]);
        assert!(keep(&pool, "L", &mine, false, Source::Own).await.unwrap());
        assert_eq!(
            copy(&pool, c).await,
            Some((1, Some("2026-12-21 09:00:00".to_string()), Some("2026-12-21 09:00:00".to_string())))
        );
        // A sweep that began before that play doesn't know of it — and
        // must not take it away.
        assert!(!keep(&pool, "L", &first, true, Source::Sweep(began)).await.unwrap());
        assert!(copy(&pool, c).await.is_some());

        // A later sweep is the server's word: another app played c again
        // (its own date stays), and b's plays were reset there.
        let later = HashMap::from([(a, said(3, Some("2026-12-20 05:00:00"))), (c, said(2, Some("2026-12-22 10:00:00")))]);
        assert!(keep(&pool, "L", &later, true, Source::Sweep(Instant::now())).await.unwrap());
        assert_eq!(
            copy(&pool, c).await,
            Some((2, Some("2026-12-22 10:00:00".to_string()), Some("2026-12-21 09:00:00".to_string())))
        );
        assert_eq!(copy(&pool, b).await, None);

        // A refresh names tracks by locator.
        let refreshed = vec![(remote::locator("L", "b"), said(5, Some("2026-12-23 00:00:00"))), (remote::locator("L", "zzz"), said(9, None))];
        keep_refreshed(&pool, "L", refreshed, Instant::now()).await.unwrap();
        assert_eq!(copy(&pool, b).await.map(|r| r.0), Some(5));
        assert_eq!(copy(&pool, a).await, None);

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What the track lists show: a server library's count is the
    /// server's, a local library's is this computer's real listens.
    #[tokio::test]
    async fn play_counts_come_from_where_the_library_lives() {
        let (pool, dir) = fresh_pool("counts").await;
        library(&pool, "S", "jellyfin", 200, &[Some("a"), Some("b")]).await;
        library(&pool, "F", "local", 250, &[None]).await;
        let (a, b, file) = (201, 202, 251);
        // Each was really listened to twice here, and started once more.
        for track in [a, b, file] {
            for scrobbled in [1, 1, 0] {
                sqlx::query("INSERT INTO music_play (track_id, scrobbled) VALUES (?, ?)")
                    .bind(track)
                    .bind(scrobbled)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        }
        keep(&pool, "S", &HashMap::from([(a, said(7, Some("2026-12-20 05:00:00")))]), true, Source::Sweep(Instant::now()))
            .await
            .unwrap();
        let count = |track: i64| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>(&format!("SELECT {} FROM track t WHERE t.id = ?", crate::music::PLAY_COUNT_SQL))
                    .bind(track)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(count(a).await, 7, "the server's number");
        assert_eq!(count(b).await, 0, "the server counts none, whatever was listened to here");
        assert_eq!(count(file).await, 2, "a local file: this computer's real listens");

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Recently played lists a play made in another app once, at the
    /// server's time — and never doubles a play made here.
    #[tokio::test]
    async fn plays_made_elsewhere_show_in_recently_played() {
        let (pool, dir) = fresh_pool("recent").await;
        library(&pool, "S", "jellyfin", 300, &[Some("a"), Some("b"), Some("c"), Some("d")]).await;
        let (a, b, c, d) = (301, 302, 303, 304);
        let play = |track: i64, at: &'static str, length: f64| {
            sqlx::query("INSERT INTO music_play (track_id, started_at, duration_secs) VALUES (?, ?, ?)")
                .bind(track)
                .bind(at)
                .bind(length)
        };
        // a: played here; the server's date is that same play (it moved to
        //    the END of the track, as Jellyfin does for one heard through).
        play(a, "2026-12-21 10:00:00", 240.0).execute(&pool).await.unwrap();
        // b: played here, then again on a phone the next day.
        play(b, "2026-12-20 08:00:00", 200.0).execute(&pool).await.unwrap();
        // c: only ever played elsewhere. d: never played anywhere.
        let heard = HashMap::from([
            (a, said(1, Some("2026-12-21 10:04:00"))),
            (b, said(2, Some("2026-12-21 12:00:00"))),
            (c, said(4, Some("2026-12-21 11:00:00"))),
        ]);
        keep(&pool, "S", &heard, true, Source::Sweep(Instant::now())).await.unwrap();

        let recent = crate::music::recent_music_plays(&pool, None, 50, false).await.unwrap();
        let got: Vec<(i64, &str)> = recent.iter().map(|p| (p.track_id, p.started_at.as_str())).collect();
        assert_eq!(
            got,
            vec![
                (b, "2026-12-21 12:00:00"),
                (c, "2026-12-21 11:00:00"),
                (a, "2026-12-21 10:00:00"),
                (b, "2026-12-20 08:00:00"),
            ]
        );
        assert!(!recent.iter().any(|p| p.track_id == d));

        // A date this app read back after its own play is its own, however
        // long the track sat paused: c is played here and the server's
        // date lands an hour after the start.
        play(c, "2026-12-22 09:00:00", 180.0).execute(&pool).await.unwrap();
        keep(&pool, "S", &HashMap::from([(c, said(5, Some("2026-12-22 10:00:00")))]), false, Source::Own).await.unwrap();
        let recent = crate::music::recent_music_plays(&pool, None, 50, false).await.unwrap();
        let of_c: Vec<&str> = recent.iter().filter(|p| p.track_id == c).map(|p| p.started_at.as_str()).collect();
        assert_eq!(of_c, vec!["2026-12-22 09:00:00"]);

        // "Remove from Recently listened to" hides the other app's play too…
        sqlx::query("INSERT INTO music_listen_dismiss (track_id, dismissed_at) VALUES (?, '2026-12-21 13:00:00')")
            .bind(b)
            .execute(&pool)
            .await
            .unwrap();
        let recent = crate::music::recent_music_plays(&pool, None, 50, false).await.unwrap();
        assert!(!recent.iter().any(|p| p.track_id == b));
        // …but not from the raw history.
        let raw = crate::music::recent_music_plays(&pool, None, 50, true).await.unwrap();
        assert_eq!(raw.iter().filter(|p| p.track_id == b).count(), 2);

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A play kept for later belongs to a track; when the track goes, so
    /// does the play, and an empty list stops being looked at.
    #[tokio::test]
    async fn kept_plays_of_a_gone_track_are_dropped() {
        let (pool, dir) = fresh_pool("kept").await;
        library(&pool, "F", "local", 400, &[None]).await;
        WAITING.store(true, Ordering::SeqCst);
        // A local file never waits for a server.
        wait(&pool, 401, Some("2026-12-21 10:00:00")).await;
        assert!(!send_waiting(&pool, None).await);
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM music_play_unsent").fetch_one(&pool).await.unwrap();
        assert_eq!(left, 0);
        assert!(!send_waiting(&pool, None).await);
        assert!(!WAITING.load(Ordering::SeqCst));

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- Live, opt-in ---------------------------------------------------------

    struct Live {
        pool: SqlitePool,
        dir: std::path::PathBuf,
        server: Arc<Server>,
        item: String,
    }

    const SRV: &str = "wr-live-plays";
    const LIB: &str = "wr-live-plays-lib";
    const TRACK: i64 = 501;

    /// Sign in to the server named in the environment and stand up a
    /// library holding the one song named there. None = nothing named, or
    /// the server is the other kind.
    async fn live(kind: &str) -> Option<Live> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let (Some(url), Some(user), Some(item)) =
            (var("WR_LIVE_SERVER_URL"), var("WR_LIVE_SERVER_USER"), var("WR_LIVE_SERVER_ITEM"))
        else {
            eprintln!("skipped: no server or song named in the environment");
            return None;
        };
        let pass = std::env::var("WR_LIVE_SERVER_PASS").unwrap_or_default();
        let (server, views): (Server, Vec<String>) = if kind == "jellyfin" {
            let (client, _) = crate::jellyfin::sign_in(&url, &user, &pass, "wr-live-test").await.expect("sign-in");
            let views = client.views().await.expect("the server's libraries").into_iter().map(|v| v.id).collect();
            (Server::Jellyfin(client), views)
        } else {
            let client = subsonic::Client::new(&subsonic::normalize_base(&url).unwrap(), &user, &pass).unwrap();
            client.ping_checked().await.map_err(|e| e.message).expect("sign-in");
            let views = client.music_folders().await.expect("the server's libraries").into_iter().map(|(id, _)| id).collect();
            (Server::Subsonic(client), views)
        };
        let (pool, dir) = fresh_pool(kind).await;
        sqlx::query("INSERT INTO server (id, kind, name, url, username) VALUES (?, ?, 'Live', ?, ?)")
            .bind(SRV)
            .bind(kind)
            .bind(&url)
            .bind(&user)
            .execute(&pool)
            .await
            .unwrap();
        library(&pool, LIB, kind, TRACK - 1, &[Some(&item)]).await;
        for (n, view) in views.iter().enumerate() {
            sqlx::query("INSERT INTO library_server_view (library_id, server_id, view_id, name, kind, sort_order) VALUES (?, ?, ?, 'v', 'music', ?)")
                .bind(LIB)
                .bind(SRV)
                .bind(view)
                .bind(n as i64)
                .execute(&pool)
                .await
                .unwrap();
        }
        remote::hold_client_for_test(SRV, Some(server));
        let server = music_server(&pool, LIB).await.expect("the library's server");
        assert_eq!(track_item(&pool, TRACK).await, Some((LIB.to_string(), item.clone())));
        Some(Live { pool, dir, server, item })
    }

    async fn done(live: Live) {
        remote::hold_client_for_test(SRV, None);
        live.pool.close().await;
        let _ = std::fs::remove_dir_all(&live.dir);
    }

    /// LIVE, opt-in: a Jellyfin server counts the music player's plays —
    /// one at each start, none for progress or the stop — the library's
    /// numbers read back, and a play the server never heard added later.
    ///
    ///   WR_LIVE_SERVER_URL, WR_LIVE_SERVER_USER, WR_LIVE_SERVER_PASS
    ///   WR_LIVE_SERVER_ITEM   a song's id
    ///
    ///   cargo test --lib play_sync::tests::live_jellyfin -- --ignored --nocapture
    ///
    /// It WRITES to the account: that one song's play count and
    /// last-played date change as it runs, and are put back at the end.
    #[tokio::test]
    #[ignore = "needs a Jellyfin server: set WR_LIVE_SERVER_URL, _USER, _PASS and _ITEM"]
    async fn live_jellyfin_counts_music_plays() {
        let Some(live) = live("jellyfin").await else { return };
        let Server::Jellyfin(client) = &*live.server else { unreachable!() };
        let pool = &live.pool;
        let before = client.user_data(&live.item).await.expect("the song's marks");
        eprintln!("before: count {}, last {:?}, played {}", before.play_count, before.last_played_date, before.played);

        // A track starts: the server counts it there and then, and the
        // copy has the server's number.
        let mut now: Option<Now> = None;
        assert!(on_started(&mut now, pool, TRACK).await, "the copy changes when a play is counted");
        let after_start = client.user_data(&live.item).await.unwrap();
        eprintln!("started: count {}, last {:?}", after_start.play_count, after_start.last_played_date);
        assert_eq!(after_start.play_count, before.play_count + 1);
        let (count, last, own) = copy(pool, TRACK).await.expect("a copy row");
        assert_eq!(count, after_start.play_count);
        assert!(last.is_some() && last == own, "read back after its own play: the date is its own");

        // Progress, a pause and the stop count nothing more.
        on_beat(&mut now, 12.0, false).await;
        on_beat(&mut now, 13.0, true).await;
        on_beat(&mut now, 13.0, false).await;
        now.as_mut().unwrap().position_secs = 20.0;
        close(&mut now).await;
        assert!(now.is_none());
        let after_stop = client.user_data(&live.item).await.unwrap();
        eprintln!("stopped: count {}, last {:?}", after_stop.play_count, after_stop.last_played_date);
        assert_eq!(after_stop.play_count, before.play_count + 1);

        // The whole library's numbers: the song is among the played ones,
        // and a copy that had drifted is put right.
        sqlx::query("UPDATE remote_track_play SET play_count = 999 WHERE track_id = ?").bind(TRACK).execute(pool).await.unwrap();
        assert!(pull(pool, LIB).await.expect("reading the library's plays"));
        assert_eq!(copy(pool, TRACK).await.map(|r| r.0), Some(after_stop.play_count));
        assert!(!pull(pool, LIB).await.unwrap(), "a second read finds nothing new");

        // A play the server never heard goes up later: one more on the
        // count, and the date moves forward to it.
        wait(pool, TRACK, Some("2099-01-01 00:00:00")).await;
        assert!(send_waiting(pool, Some(LIB)).await);
        let sent = client.user_data(&live.item).await.unwrap();
        eprintln!("kept play sent: count {}, last {:?}", sent.play_count, sent.last_played_date);
        assert_eq!(sent.play_count, before.play_count + 2);
        assert_eq!(sent.last_played_date.as_deref().and_then(local_time).as_deref(), Some("2099-01-01 00:00:00"));
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM music_play_unsent").fetch_one(pool).await.unwrap();
        assert_eq!(left, 0);
        // An older one adds to the count and leaves the date alone.
        wait(pool, TRACK, Some("2001-01-01 00:00:00")).await;
        send_waiting(pool, Some(LIB)).await;
        let sent = client.user_data(&live.item).await.unwrap();
        assert_eq!(sent.play_count, before.play_count + 3);
        assert_eq!(sent.last_played_date.as_deref().and_then(local_time).as_deref(), Some("2099-01-01 00:00:00"));

        // Put the account back as it was.
        if before.play_count == 0 && !before.played {
            client.mark_played(&live.item, false).await.expect("clearing the song's plays");
        } else {
            let at = before.last_played_date.clone().unwrap_or_else(|| server_time("2026-01-01 00:00:00"));
            client.set_play_count(&live.item, before.play_count, &at).await.expect("restoring the count");
        }
        let after = client.user_data(&live.item).await.unwrap();
        eprintln!("after: count {}, last {:?}", after.play_count, after.last_played_date);
        assert_eq!(after.play_count, before.play_count);
        done(live).await;
    }

    /// LIVE, opt-in: a Subsonic server hears what is playing without
    /// counting it, counts the play when it is sent, and its recent plays
    /// are read back. Same environment as the Jellyfin one.
    ///
    ///   cargo test --lib play_sync::tests::live_subsonic -- --ignored --nocapture
    ///
    /// It WRITES to the account and can't undo it: the song's play count
    /// goes up by two.
    #[tokio::test]
    #[ignore = "needs a Subsonic server: set WR_LIVE_SERVER_URL, _USER, _PASS and _ITEM"]
    async fn live_subsonic_counts_music_plays() {
        let Some(live) = live("subsonic").await else { return };
        let Server::Subsonic(client) = &*live.server else { unreachable!() };
        let pool = &live.pool;
        let before = Heard::subsonic(&client.song(&live.item).await.expect("the song"));
        eprintln!("before: {before:?}");

        // A track starts: "now playing", which counts nothing.
        let mut now: Option<Now> = None;
        assert!(!on_started(&mut now, pool, TRACK).await);
        assert_eq!(Heard::subsonic(&client.song(&live.item).await.unwrap()).count, before.count);

        // It becomes a real listen: the play goes up with the time it
        // started, and the copy has the server's number.
        let row = sqlx::query("INSERT INTO music_play (track_id, started_at) VALUES (?, datetime('now', '-3 minutes'))")
            .bind(TRACK)
            .execute(pool)
            .await
            .unwrap()
            .last_insert_rowid();
        let started_at: String = sqlx::query_scalar("SELECT started_at FROM music_play WHERE id = ?").bind(row).fetch_one(pool).await.unwrap();
        assert!(on_counted(pool, row).await);
        let counted = Heard::subsonic(&client.song(&live.item).await.unwrap());
        eprintln!("counted: {counted:?} (sent with {started_at})");
        assert_eq!(counted.count, before.count + 1);
        if counted.last.is_some() {
            assert_eq!(counted.last.as_deref(), Some(started_at.as_str()), "the server keeps the time it was sent");
        }
        assert_eq!(copy(pool, TRACK).await.map(|r| r.0), Some(counted.count));
        close(&mut now).await;

        // The library's recent plays: a copy that had drifted is put right.
        sqlx::query("UPDATE remote_track_play SET play_count = 999 WHERE track_id = ?").bind(TRACK).execute(pool).await.unwrap();
        assert!(pull(pool, LIB).await.expect("reading the library's plays"));
        assert_eq!(copy(pool, TRACK).await.map(|r| r.0), Some(counted.count));

        // A play the server never heard goes up later.
        wait(pool, TRACK, Some(&started_at)).await;
        assert!(send_waiting(pool, Some(LIB)).await);
        assert_eq!(Heard::subsonic(&client.song(&live.item).await.unwrap()).count, before.count + 2);
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM music_play_unsent").fetch_one(pool).await.unwrap();
        assert_eq!(left, 0);
        done(live).await;
    }
}
