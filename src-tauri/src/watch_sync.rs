//! Watch history shared with a Jellyfin server.
//!
//! For a Jellyfin video library the SERVER holds the truth of what the
//! account has watched and how far (their call, 2026-12-21): every app of
//! the account reads and writes the same record, which is what lets a film
//! stopped here be picked up on a phone. `movie_watch` / `episode_watch`
//! are this app's COPY of it for those libraries — everything on screen
//! still reads those tables, exactly as for a local library.
//!
//!   UP    While a title plays, the player's place is reported to the
//!         server (start, every few seconds, pauses, stop). The server
//!         keeps the resume point and the watched mark by ITS rules and
//!         settings, and shows the play on its dashboard. Marking watched
//!         or unwatched by hand is done on the server.
//!   DOWN  The server's marks replace the copy: for the whole library
//!         (`pull` — when the library is opened, and after a refresh), for
//!         one title when its page opens (`refresh_title`), and for the
//!         title just played when the player lets go of it.
//!
//! The copy holds a row for EVERY title the server has marks for, and an
//! unwatched title is an explicit unwatched row — on a server library "not
//! watched" is something the server knows, not the absence of a record.
//!
//! A stop the server never heard (the connection dropped) stays in
//! `watch_unsent` with its time. Next contact, the newer of the two wins:
//! if the server has a later play of that title its record stands, else
//! the unsent one is written to it with the time it really happened.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use sqlx::SqlitePool;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::jellyfin::{self, PlayReport, PlayStage, UserData};
use crate::remote::{self, Server};
use crate::watch::{self, WatchTarget};
use crate::AppState;

/// Heard by the frontend: what is kept here about watched state changed
/// outside its own doing — re-read it.
const CHANGED: &str = "watch-marks-changed";

/// How often the server hears where a playing title is, and how often it
/// hears a paused one is still open (it forgets a silent player).
const PLAYING_EVERY: Duration = Duration::from_secs(10);
const PAUSED_EVERY: Duration = Duration::from_secs(30);
/// A title's page asks the server again no sooner than this.
const TITLE_FRESH: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------
// Rows and server items
// ---------------------------------------------------------------------------

/// The Jellyfin item behind a movie or an episode, with its library — None
/// for anything of a local library.
pub(crate) async fn server_item(pool: &SqlitePool, target: WatchTarget) -> Option<(String, String)> {
    let found = match target {
        WatchTarget::Movie { entry_id } => sqlx::query_as::<_, (String, String)>(
            "SELECT me.library_id, re.remote_id FROM media_entry me
             JOIN remote_entry re ON re.entry_id = me.id WHERE me.id = ?",
        )
        .bind(entry_id)
        .fetch_optional(pool)
        .await
        .ok()??,
        WatchTarget::Episode { episode_id } => {
            let path: String = sqlx::query_scalar("SELECT file_path FROM episode WHERE id = ?")
                .bind(episode_id)
                .fetch_optional(pool)
                .await
                .ok()??;
            remote::parse_locator(&path)?
        }
    };
    // Only where the server is one that keeps plays this way.
    client(pool, &found.0).await.map(|_| found)
}

async fn client(pool: &SqlitePool, library_id: &str) -> Option<Arc<Server>> {
    crate::quality::jellyfin_for(pool, library_id).await.ok().flatten()
}

fn jellyfin(server: &Server) -> &jellyfin::Client {
    match server {
        Server::Jellyfin(client) => client,
        _ => unreachable!("jellyfin_for only gives Jellyfin servers"),
    }
}

/// The server's time ("2026-12-20T05:12:33.1234567Z", UTC) as this
/// database writes times ("2026-12-20 05:12:33", UTC — SQLite's
/// datetime('now')). Both sort as text.
pub(crate) fn local_time(server: &str) -> Option<String> {
    let head = server.get(..19)?;
    let b = head.as_bytes();
    (b[4] == b'-' && b[7] == b'-' && b[10] == b'T' && b[13] == b':' && b[16] == b':')
        .then(|| head.replacen('T', " ", 1))
}

pub(crate) fn server_time(local: &str) -> String {
    format!("{}Z", local.replacen(' ', "T", 1))
}

fn close(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => (a - b).abs() < 0.5,
        _ => false,
    }
}

/// One title's marks from the server, for the copy: whose they are, the
/// marks, and its length in seconds when the server said.
type Marks = (WatchTarget, UserData, Option<f64>);

/// Write the server's marks over the copy. Titles with a stop the server
/// hasn't heard yet are left alone. Returns whether anything changed.
async fn apply(pool: &SqlitePool, marks: &[Marks]) -> Result<bool, String> {
    if marks.is_empty() {
        return Ok(false);
    }
    type Row = (i64, Option<f64>, Option<f64>, i64, Option<String>, Option<String>);
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let mut existing: HashMap<(&'static str, i64), Row> = HashMap::new();
    for (kind, table, key) in [("movie", "movie_watch", "entry_id"), ("episode", "episode_watch", "episode_id")] {
        let one = (marks.len() == 1 && marks[0].0.kind_and_id().0 == kind).then(|| marks[0].0.kind_and_id().1);
        if marks.len() == 1 && one.is_none() {
            continue;
        }
        let sql = format!(
            "SELECT {key}, position_secs, duration_secs, watched, watched_at, last_played_at FROM {table}{}",
            if one.is_some() { format!(" WHERE {key} = ?") } else { String::new() }
        );
        let mut q = sqlx::query_as::<_, Row>(&sql);
        if let Some(id) = one {
            q = q.bind(id);
        }
        for row in q.fetch_all(&mut *tx).await.map_err(|e| e.to_string())? {
            existing.insert((kind, row.0), row);
        }
    }
    let dismissed: HashMap<(String, i64), String> =
        sqlx::query_as::<_, (String, i64, String)>("SELECT kind, id, played_at FROM watch_dismissed")
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|(kind, id, at)| ((kind, id), at))
            .collect();
    let unsent: HashSet<(String, i64)> = sqlx::query_as::<_, (String, i64)>("SELECT kind, id FROM watch_unsent")
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .collect();

    let mut changed = false;
    for (target, data, duration) in marks {
        let (table, key, id) = target.table_and_id();
        let (kind, _) = target.kind_and_id();
        if unsent.contains(&(kind.to_string(), id)) {
            continue;
        }
        let old = existing.get(&(kind, id));
        let mut last_played = data.last_played_date.as_deref().and_then(local_time);
        // Taken off the Recently watched rail here: it stays off until the
        // server knows of a later play.
        if let Some(at) = dismissed.get(&(kind.to_string(), id)) {
            if last_played.as_deref().map_or(true, |l| l <= at.as_str()) {
                last_played = None;
            } else {
                sqlx::query("DELETE FROM watch_dismissed WHERE kind = ? AND id = ?")
                    .bind(kind)
                    .bind(id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        let position = data.resume_secs();
        let duration = duration.filter(|d| *d > 0.0).or(old.and_then(|o| o.2));
        let same = old.is_some_and(|o| {
            (o.3 != 0) == data.played && close(o.1, position) && close(o.2, duration) && o.5 == last_played
        });
        if same {
            continue;
        }
        // The first finish is kept; one the server knows and this copy
        // doesn't is dated by the server's last play.
        let watched_at = old.and_then(|o| o.4.clone()).or(last_played.clone());
        let sql = format!(
            "INSERT INTO {table} ({key}, position_secs, duration_secs, watched, watched_at, last_played_at)
             VALUES (?1, ?2, ?3, ?4, CASE WHEN ?4 THEN COALESCE(?5, datetime('now')) END, ?6)
             ON CONFLICT({key}) DO UPDATE SET
                position_secs = excluded.position_secs,
                duration_secs = excluded.duration_secs,
                watched = excluded.watched,
                watched_at = excluded.watched_at,
                last_played_at = excluded.last_played_at"
        );
        sqlx::query(&sql)
            .bind(id)
            .bind(position)
            .bind(duration)
            .bind(data.played)
            .bind(watched_at)
            .bind(last_played)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        changed = true;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(changed)
}

// ---------------------------------------------------------------------------
// Up: the play in the video player
// ---------------------------------------------------------------------------

/// The play the server has been told about.
struct Play {
    library_id: String,
    target: WatchTarget,
    report: PlayReport,
    duration_secs: f64,
    last_sent: Instant,
}

static PLAY: LazyLock<Mutex<Option<Play>>> = LazyLock::new(|| Mutex::new(None));

/// Is a server title playing in the video player right now (not paused)?
/// The music player shares this app's one session on the server, so a
/// paused track stays quiet there while this is so.
pub(crate) fn showing() -> bool {
    PLAY.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|p| !p.report.paused)
}

/// The player's state, once a second while a file is showing. Tells the
/// server a play began, then where it is — every few seconds, and at once
/// when it is paused or picked up again. Nothing for a local library.
pub fn beat(app: &AppHandle, target: Option<WatchTarget>, position_secs: Option<f64>, duration_secs: Option<f64>, paused: bool) {
    let (Some(target), Some(position_secs), Some(duration_secs)) = (target, position_secs, duration_secs) else {
        return;
    };
    let Some(playing) = crate::quality::playing() else { return };
    let mut guard = PLAY.lock().unwrap_or_else(|e| e.into_inner());
    let known = guard
        .as_ref()
        .is_some_and(|p| p.target == target && p.report.item_id == playing.item_id && p.library_id == playing.library_id);
    let stage = match guard.as_ref() {
        Some(play) if known => {
            let every = if paused { PAUSED_EVERY } else { PLAYING_EVERY };
            if play.report.paused == paused && play.last_sent.elapsed() < every {
                return;
            }
            // Still paused, and music is playing from a server: the one
            // session this app has there belongs to the track for now.
            if paused && play.report.paused && crate::play_sync::sounding() {
                return;
            }
            PlayStage::Progress
        }
        _ => PlayStage::Started,
    };
    let play = Play {
        library_id: playing.library_id,
        target,
        report: PlayReport {
            item_id: playing.item_id,
            source_id: playing.source_id,
            play_session: playing.play_session,
            position_secs,
            paused,
            converted: playing.converted,
        },
        duration_secs,
        last_sent: Instant::now(),
    };
    let (library_id, report) = (play.library_id.clone(), play.report.clone());
    *guard = Some(play);
    drop(guard);
    let pool = app.state::<AppState>().app_db.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(server) = client(&pool, &library_id).await {
            // A report that doesn't arrive is made up for by the next one.
            let _ = jellyfin(&server).report_play(stage, &report).await;
        }
    });
}

/// Where a play ended, read from the player as it let go of the file.
#[derive(Debug, Clone, Copy)]
pub struct Ending {
    pub target: WatchTarget,
    pub position_secs: f64,
    pub duration_secs: f64,
}

/// A play is over — the player is closing, or about to load something
/// else. `ending` is where it stopped (None when no file was showing).
/// Records that place here, and for a server title tells the server it
/// stopped and takes the server's verdict back.
pub fn finish(app: &AppHandle, pool: SqlitePool, ending: Option<Ending>) {
    let play = PLAY.lock().unwrap_or_else(|e| e.into_inner()).take();
    if ending.is_none() && play.is_none() {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(end) = ending {
            watch::record_progress(&pool, end.target, end.position_secs, end.duration_secs).await;
        }
        if let Some(mut play) = play {
            if let Some(end) = ending.filter(|e| e.target == play.target) {
                play.report.position_secs = end.position_secs;
                play.duration_secs = end.duration_secs;
            }
            stopped(&pool, &play).await;
        }
        let _ = app.emit(CHANGED, ());
    });
}

/// Tell the server a play stopped, and copy its verdict. A stop it never
/// hears is kept to be sent later.
async fn stopped(pool: &SqlitePool, play: &Play) {
    let Some(server) = client(pool, &play.library_id).await else { return };
    let client = jellyfin(&server);
    let (kind, id) = play.target.kind_and_id();
    if let Err(e) = client.report_play(PlayStage::Stopped, &play.report).await {
        eprintln!("watch: the server didn't hear the stop ({e}); kept to send later");
        // The copy holds this app's own verdict (record_progress); it goes
        // up, with this moment as its time, when the server is back.
        watch::record_progress(pool, play.target, play.report.position_secs, play.duration_secs).await;
        let _ = sqlx::query("INSERT OR REPLACE INTO watch_unsent (kind, id, played_at) VALUES (?, ?, datetime('now'))")
            .bind(kind)
            .bind(id)
            .execute(pool)
            .await;
        return;
    }
    // Heard: nothing older is waiting for this title any more.
    let _ = sqlx::query("DELETE FROM watch_unsent WHERE kind = ? AND id = ?").bind(kind).bind(id).execute(pool).await;
    match client.user_data(&play.report.item_id).await {
        Ok(data) => {
            let duration = Some(play.duration_secs).filter(|d| *d > 0.0);
            if let Err(e) = apply(pool, &[(play.target, data, duration)]).await {
                eprintln!("watch: couldn't keep the server's marks: {e}");
            }
        }
        Err(e) => eprintln!("watch: couldn't read the server's marks back: {e}"),
    }
}

/// Send the stops the server never heard, for one library (or all). For
/// each, the newer play wins: the server's own later record stands,
/// otherwise this one is written to it with the time it happened.
async fn flush_unsent(pool: &SqlitePool, library_id: Option<&str>) {
    let waiting: Vec<(String, i64, String)> = sqlx::query_as("SELECT kind, id, played_at FROM watch_unsent")
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    for (kind, id, played_at) in waiting {
        let target = if kind == "movie" { WatchTarget::Movie { entry_id: id } } else { WatchTarget::Episode { episode_id: id } };
        let forget = || async {
            let _ = sqlx::query("DELETE FROM watch_unsent WHERE kind = ? AND id = ?").bind(&kind).bind(id).execute(pool).await;
        };
        let (table, key, _) = target.table_and_id();
        let row: Option<(Option<f64>, i64)> =
            sqlx::query_as(&format!("SELECT position_secs, watched FROM {table} WHERE {key} = ?"))
                .bind(id)
                .fetch_optional(pool)
                .await
                .unwrap_or(None);
        let (Some((position, watched)), Some((library, item_id))) = (row, server_item(pool, target).await) else {
            // The title, or its library, is gone.
            forget().await;
            continue;
        };
        if library_id.is_some_and(|only| only != library) {
            continue;
        }
        let Some(server) = client(pool, &library).await else { continue };
        let client = jellyfin(&server);
        let Ok(theirs) = client.user_data(&item_id).await else { continue };
        let newer_there = theirs.last_played_date.as_deref().and_then(local_time).is_some_and(|t| t > played_at);
        if newer_there || client.set_play_state(&item_id, position, watched != 0, &server_time(&played_at)).await.is_ok() {
            forget().await;
        }
    }
}

// ---------------------------------------------------------------------------
// Down: the server's marks
// ---------------------------------------------------------------------------

/// Libraries being read right now, so two reads of one never overlap.
static PULLING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Read every title's marks for a Jellyfin video library and make the copy
/// match. Ok(false) = nothing differed (or not such a library).
pub(crate) async fn pull(pool: &SqlitePool, library_id: &str) -> Result<bool, String> {
    let Some(server) = crate::quality::jellyfin_for(pool, library_id).await? else { return Ok(false) };
    if !PULLING.lock().unwrap_or_else(|e| e.into_inner()).insert(library_id.to_string()) {
        return Ok(false);
    }
    let result = pull_from(pool, library_id, jellyfin(&server)).await;
    PULLING.lock().unwrap_or_else(|e| e.into_inner()).remove(library_id);
    result
}

async fn pull_from(pool: &SqlitePool, library_id: &str, client: &jellyfin::Client) -> Result<bool, String> {
    flush_unsent(pool, Some(library_id)).await;
    let mut theirs: HashMap<String, (UserData, Option<f64>)> = HashMap::new();
    for (view_id, _, _) in remote::selected_views(pool, library_id).await? {
        for item in client.all_items(&view_id, "Movie,Episode", "", true, |_, _| {}).await? {
            if let Some(data) = item.user_data {
                let length = item.run_time_ticks.filter(|t| *t > 0).map(|t| t as f64 / 10_000_000.0);
                theirs.insert(item.id, (data, length));
            }
        }
    }
    let movies: Vec<(i64, String)> = sqlx::query_as(
        "SELECT re.entry_id, re.remote_id FROM remote_entry re
         JOIN movie m ON m.id = re.entry_id
         JOIN media_entry me ON me.id = re.entry_id
         WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let episodes: Vec<(i64, String)> = sqlx::query_as(
        "SELECT e.id, e.file_path FROM episode e
         JOIN season s ON s.id = e.season_id
         JOIN media_entry me ON me.id = s.show_id
         WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut marks: Vec<Marks> = Vec::new();
    for (entry_id, remote_id) in movies {
        if let Some((data, length)) = theirs.remove(&remote_id) {
            marks.push((WatchTarget::Movie { entry_id }, data, length));
        }
    }
    for (episode_id, path) in episodes {
        let Some((_, item_id)) = remote::parse_locator(&path) else { continue };
        if let Some((data, length)) = theirs.remove(&item_id) {
            marks.push((WatchTarget::Episode { episode_id }, data, length));
        }
    }
    apply(pool, &marks).await
}

/// Read a library's marks from its server now. The frontend calls this
/// when a server library is opened; it hears `watch-marks-changed` if
/// anything differed.
#[tauri::command]
pub async fn sync_watch_marks(app: AppHandle, state: State<'_, AppState>, library_id: String) -> Result<bool, String> {
    let changed = pull(&state.app_db, &library_id).await?;
    if changed {
        let _ = app.emit(CHANGED, ());
    }
    Ok(changed)
}

/// The server item behind a movie or show ENTRY of a server library, with
/// the library and whether it is a show.
async fn server_entry(pool: &SqlitePool, entry_id: i64) -> Option<(String, String, bool)> {
    sqlx::query_as::<_, (String, String, bool)>(
        "SELECT me.library_id, re.remote_id, EXISTS (SELECT 1 FROM show sh WHERE sh.id = me.id)
         FROM media_entry me JOIN remote_entry re ON re.entry_id = me.id WHERE me.id = ?",
    )
    .bind(entry_id)
    .fetch_optional(pool)
    .await
    .ok()?
}

/// Read one movie's marks, or every episode's of one show, and make the
/// copy match. Ok(false) = nothing differed.
async fn pull_title(pool: &SqlitePool, client: &jellyfin::Client, library_id: &str, entry_id: i64, remote_id: &str, show: bool) -> Result<bool, String> {
    flush_unsent(pool, Some(library_id)).await;
    if !show {
        let data = client.user_data(remote_id).await?;
        return apply(pool, &[(WatchTarget::Movie { entry_id }, data, None)]).await;
    }
    let mut theirs: HashMap<String, (UserData, Option<f64>)> = HashMap::new();
    for item in client.all_items(remote_id, "Episode", "", true, |_, _| {}).await? {
        if let Some(data) = item.user_data {
            let length = item.run_time_ticks.filter(|t| *t > 0).map(|t| t as f64 / 10_000_000.0);
            theirs.insert(item.id, (data, length));
        }
    }
    let episodes: Vec<(i64, String)> = sqlx::query_as(
        "SELECT e.id, e.file_path FROM episode e JOIN season s ON s.id = e.season_id WHERE s.show_id = ?",
    )
    .bind(entry_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut marks: Vec<Marks> = Vec::new();
    for (episode_id, path) in episodes {
        let Some((_, item_id)) = remote::parse_locator(&path) else { continue };
        if let Some((data, length)) = theirs.remove(&item_id) {
            marks.push((WatchTarget::Episode { episode_id }, data, length));
        }
    }
    apply(pool, &marks).await
}

/// When each title's page last asked the server.
static ASKED: LazyLock<Mutex<HashMap<i64, Instant>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// A title's page is opening: ask the server for its marks in the
/// background, and say so if they differ from the copy. Costs nothing for
/// a local library's title.
pub(crate) fn refresh_title(app: &AppHandle, pool: SqlitePool, entry_id: i64) {
    {
        let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
        if asked.get(&entry_id).is_some_and(|at| at.elapsed() < TITLE_FRESH) {
            return;
        }
        if asked.len() > 2048 {
            asked.clear();
        }
        asked.insert(entry_id, Instant::now());
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some((library_id, remote_id, show)) = server_entry(&pool, entry_id).await else { return };
        let Some(server) = client(&pool, &library_id).await else { return };
        match pull_title(&pool, jellyfin(&server), &library_id, entry_id, &remote_id, show).await {
            Ok(true) => {
                let _ = app.emit(CHANGED, ());
            }
            Ok(false) => {}
            // The page shows the copy; a server that is away isn't news.
            Err(_) => {}
        }
    });
}

// ---------------------------------------------------------------------------
// Marking by hand
// ---------------------------------------------------------------------------

/// Mark a server library's movie or episode watched / unwatched: on the
/// server first, then the copy from the server's answer. A server that
/// can't be reached is an error and nothing changes.
pub(crate) async fn mark(pool: &SqlitePool, library_id: &str, item_id: &str, target: WatchTarget, watched: bool) -> Result<(), String> {
    let server = client(pool, library_id).await.ok_or("This library's server isn't set up.")?;
    let client = jellyfin(&server);
    client.mark_played(item_id, watched).await?;
    // The hand's word is newer than any stop still waiting to be sent.
    let (kind, id) = target.kind_and_id();
    let _ = sqlx::query("DELETE FROM watch_unsent WHERE kind = ? AND id = ?").bind(kind).bind(id).execute(pool).await;
    let data = client.user_data(item_id).await?;
    apply(pool, &[(target, data, None)]).await.map(|_| ())
}

/// Mark every episode of a server library's show. Ok(false) = the show is
/// a local library's (nothing was done; the caller marks it locally).
pub(crate) async fn mark_show(pool: &SqlitePool, show_id: i64, watched: bool) -> Result<bool, String> {
    let Some((library_id, remote_id, true)) = server_entry(pool, show_id).await else { return Ok(false) };
    let Some(server) = client(pool, &library_id).await else { return Ok(false) };
    let client = jellyfin(&server);
    client.mark_played(&remote_id, watched).await?;
    let _ = sqlx::query(
        "DELETE FROM watch_unsent WHERE kind = 'episode' AND id IN (
            SELECT e.id FROM episode e JOIN season s ON s.id = e.season_id WHERE s.show_id = ?)",
    )
    .bind(show_id)
    .execute(pool)
    .await;
    pull_title(pool, client, &library_id, show_id, &remote_id, true).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_cross_between_the_two_formats() {
        assert_eq!(local_time("2026-12-20T05:12:33.1234567Z").as_deref(), Some("2026-12-20 05:12:33"));
        assert_eq!(local_time("2026-12-20T05:12:33Z").as_deref(), Some("2026-12-20 05:12:33"));
        assert_eq!(local_time("yesterday"), None);
        assert_eq!(server_time("2026-12-20 05:12:33"), "2026-12-20T05:12:33Z");
        // Text order is time order, which the "newer wins" rule leans on.
        assert!(local_time("2026-12-20T05:12:34Z").unwrap().as_str() > "2026-12-20 05:12:33");
    }

    async fn pool_with_titles() -> (SqlitePool, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("wr-watch-sync-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::db::create_app_pool(&dir.join("t.db")).await.unwrap();
        (pool, dir)
    }

    fn marks(played: bool, resume_secs: f64, at: Option<&str>) -> UserData {
        UserData {
            played,
            playback_position_ticks: (resume_secs * 10_000_000.0) as i64,
            last_played_date: at.map(str::to_string),
            ..Default::default()
        }
    }

    /// The copy follows the server: a resume point, a watched title being
    /// watched again (both at once), an unwatched one as an explicit row,
    /// and a dismissed title staying off the rail until it is played again.
    #[tokio::test]
    async fn the_copy_follows_the_server() {
        let (pool, dir) = pool_with_titles().await;
        // The watch row hangs off an entry; the barest one will do.
        sqlx::query("INSERT INTO library (id, name, format) VALUES ('L', 'Films', 'video')").execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO media_entry (id, library_id, parent_id, entry_type_id)
             VALUES (7, 'L', NULL, (SELECT id FROM media_entry_type WHERE name = 'movie'))",
        )
        .execute(&pool)
        .await
        .unwrap();
        let movie = WatchTarget::Movie { entry_id: 7 };
        let row = || async {
            sqlx::query_as::<_, (Option<f64>, Option<f64>, i64, Option<String>, Option<String>)>(
                "SELECT position_secs, duration_secs, watched, watched_at, last_played_at FROM movie_watch WHERE entry_id = 7",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        };

        // In progress on the server.
        let at = "2026-12-20T05:00:00.0000000Z";
        assert!(apply(&pool, &[(movie, marks(false, 1200.0, Some(at)), Some(7200.0))]).await.unwrap());
        assert_eq!(row().await, (Some(1200.0), Some(7200.0), 0, None, Some("2026-12-20 05:00:00".to_string())));
        // The same again changes nothing.
        assert!(!apply(&pool, &[(movie, marks(false, 1200.0, Some(at)), Some(7200.0))]).await.unwrap());

        // Finished: watched, no resume point, dated by the server's play.
        let done = "2026-12-20T07:00:00Z";
        assert!(apply(&pool, &[(movie, marks(true, 0.0, Some(done)), None)]).await.unwrap());
        assert_eq!(
            row().await,
            (None, Some(7200.0), 1, Some("2026-12-20 07:00:00".to_string()), Some("2026-12-20 07:00:00".to_string()))
        );

        // Watched AND being watched again: both are kept, the first finish too.
        let again = "2026-12-21T01:00:00Z";
        assert!(apply(&pool, &[(movie, marks(true, 600.0, Some(again)), None)]).await.unwrap());
        let (position, _, watched, watched_at, _) = row().await;
        assert_eq!((position, watched, watched_at.as_deref()), (Some(600.0), 1, Some("2026-12-20 07:00:00")));

        // Taken off the rail here: the server's date stays out…
        sqlx::query("INSERT INTO watch_dismissed (kind, id, played_at) VALUES ('movie', 7, '2026-12-21 01:00:00')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE movie_watch SET last_played_at = NULL WHERE entry_id = 7").execute(&pool).await.unwrap();
        assert!(!apply(&pool, &[(movie, marks(true, 600.0, Some(again)), None)]).await.unwrap());
        assert_eq!(row().await.4, None);
        // …until it is played again.
        let later = "2026-12-22T01:00:00Z";
        assert!(apply(&pool, &[(movie, marks(true, 900.0, Some(later)), None)]).await.unwrap());
        assert_eq!(row().await.4.as_deref(), Some("2026-12-22 01:00:00"));
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM watch_dismissed").fetch_one(&pool).await.unwrap();
        assert_eq!(left, 0);

        // Marked unwatched on the server: an explicit unwatched row.
        assert!(apply(&pool, &[(movie, marks(false, 0.0, None), None)]).await.unwrap());
        assert_eq!(row().await, (None, Some(7200.0), 0, None, None));

        // A stop the server hasn't heard is not overwritten.
        sqlx::query("INSERT INTO watch_unsent (kind, id, played_at) VALUES ('movie', 7, '2026-12-23 00:00:00')")
            .execute(&pool)
            .await
            .unwrap();
        assert!(!apply(&pool, &[(movie, marks(true, 0.0, Some(later)), None)]).await.unwrap());
        assert_eq!(row().await.2, 0);

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// LIVE, opt-in: watch history against a real Jellyfin server — the
    /// library's marks read, a play reported and stopped partway and then
    /// near the end, marking by hand, and a stop the server never heard
    /// sent later (and NOT sent when the server has a newer play).
    ///
    ///   WR_LIVE_SERVER_URL, WR_LIVE_SERVER_USER, WR_LIVE_SERVER_PASS
    ///   WR_LIVE_SERVER_ITEM   a movie's id, at least ten minutes long
    ///
    ///   cargo test --lib watch_sync::tests::live -- --ignored --nocapture
    ///
    /// It WRITES to the account: that one movie's resume point and watched
    /// mark change as it runs, and are put back as they were at the end.
    #[tokio::test]
    #[ignore = "needs a server: set WR_LIVE_SERVER_URL, _USER, _PASS and _ITEM"]
    async fn live_server_keeps_watch_history() {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let (Some(url), Some(user), Some(item)) =
            (var("WR_LIVE_SERVER_URL"), var("WR_LIVE_SERVER_USER"), var("WR_LIVE_SERVER_ITEM"))
        else {
            eprintln!("skipped: no server or movie named in the environment");
            return;
        };
        let pass = std::env::var("WR_LIVE_SERVER_PASS").unwrap_or_default();
        const SRV: &str = "wr-live-watch";
        const LIB: &str = "wr-live-watch-lib";
        let (pool, dir) = pool_with_titles().await;
        let (signed_in, _) = jellyfin::sign_in(&url, &user, &pass, "wr-live-test").await.expect("sign-in");
        let views = signed_in.views().await.expect("the server's libraries");
        remote::hold_client_for_test(SRV, Some(Server::Jellyfin(signed_in.clone())));
        let client = &signed_in;

        sqlx::query("INSERT INTO server (id, kind, name, url, username) VALUES (?, 'jellyfin', 'Live', ?, ?)")
            .bind(SRV)
            .bind(&url)
            .bind(&user)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO library (id, name, format, source) VALUES (?, 'Live', 'video', 'jellyfin')")
            .bind(LIB)
            .execute(&pool)
            .await
            .unwrap();
        for (n, view) in views.iter().enumerate() {
            sqlx::query("INSERT INTO library_server_view (library_id, server_id, view_id, name, kind, sort_order) VALUES (?, ?, ?, 'v', 'movies', ?)")
                .bind(LIB)
                .bind(SRV)
                .bind(&view.id)
                .bind(n as i64)
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query(
            "INSERT INTO media_entry (id, library_id, parent_id, entry_type_id)
             VALUES (7, ?, NULL, (SELECT id FROM media_entry_type WHERE name = 'movie'))",
        )
        .bind(LIB)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO movie (id, title) VALUES (7, 'Live')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO remote_entry (entry_id, remote_id) VALUES (7, ?)").bind(&item).execute(&pool).await.unwrap();
        let movie = WatchTarget::Movie { entry_id: 7 };
        assert_eq!(server_item(&pool, movie).await, Some((LIB.to_string(), item.clone())));
        let row = || async {
            sqlx::query_as::<_, (Option<f64>, Option<f64>, i64, Option<String>)>(
                "SELECT position_secs, duration_secs, watched, last_played_at FROM movie_watch WHERE entry_id = 7",
            )
            .fetch_optional(&pool)
            .await
            .unwrap()
        };

        let before = client.user_data(&item).await.expect("the movie's marks");
        eprintln!("before: played {}, resume {:?}, last {:?}", before.played, before.resume_secs(), before.last_played_date);

        // Start from a known place: unwatched, by hand. The copy says so.
        mark(&pool, LIB, &item, movie, false).await.expect("marking unwatched");
        assert_eq!(row().await.map(|r| (r.0, r.2, r.3)), Some((None, 0, None)));

        // The whole library's marks: the movie is among them, with its length.
        pull(&pool, LIB).await.expect("reading the library's marks");
        let length = row().await.and_then(|r| r.1).expect("the pull brings the movie's length");
        eprintln!("length: {length:.0}s");
        assert!(length >= 600.0, "the movie must be at least ten minutes long");

        // A play, stopped partway: the server keeps a resume point, and the
        // copy takes the server's word for it.
        let play_at = |position_secs: f64| Play {
            library_id: LIB.to_string(),
            target: movie,
            report: PlayReport { item_id: item.clone(), position_secs, ..Default::default() },
            duration_secs: length,
            last_sent: Instant::now(),
        };
        let partway = (length * 0.4).floor();
        client.report_play(PlayStage::Started, &play_at(partway - 30.0).report).await.expect("start report");
        client.report_play(PlayStage::Progress, &play_at(partway - 10.0).report).await.expect("progress report");
        stopped(&pool, &play_at(partway)).await;
        let theirs = client.user_data(&item).await.unwrap();
        eprintln!("stopped at 40%: played {}, resume {:?}", theirs.played, theirs.resume_secs());
        assert!(!theirs.played && close(theirs.resume_secs(), Some(partway)));
        let (position, _, watched, last) = row().await.unwrap();
        assert!(close(position, Some(partway)) && watched == 0 && last.is_some());

        // Stopped near the end: watched, no resume point — the server's verdict.
        client.report_play(PlayStage::Started, &play_at(length * 0.9).report).await.unwrap();
        stopped(&pool, &play_at(length * 0.97)).await;
        let theirs = client.user_data(&item).await.unwrap();
        eprintln!("stopped at 97%: played {}, resume {:?}", theirs.played, theirs.resume_secs());
        assert!(theirs.played && theirs.resume_secs().is_none());
        assert_eq!(row().await.map(|r| (r.0, r.2)), Some((None, 1)));

        // Watched again partway: it stays watched, with a resume point.
        client.report_play(PlayStage::Started, &play_at(partway - 30.0).report).await.unwrap();
        stopped(&pool, &play_at(partway)).await;
        let (position, _, watched, _) = row().await.unwrap();
        eprintln!("watched again to 40%: watched {watched}, resume {position:?}");
        assert!(close(position, Some(partway)) && watched == 1);

        // A stop the server never heard, older than what the server has:
        // the server's record stands and nothing is sent.
        mark(&pool, LIB, &item, movie, true).await.expect("marking watched");
        assert_eq!(row().await.map(|r| (r.0, r.2)), Some((None, 1)));
        sqlx::query("UPDATE movie_watch SET position_secs = 300, watched = 0 WHERE entry_id = 7").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO watch_unsent (kind, id, played_at) VALUES ('movie', 7, '2001-01-01 00:00:00')")
            .execute(&pool)
            .await
            .unwrap();
        flush_unsent(&pool, Some(LIB)).await;
        let waiting: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM watch_unsent").fetch_one(&pool).await.unwrap();
        let theirs = client.user_data(&item).await.unwrap();
        assert_eq!(waiting, 0);
        assert!(theirs.played && theirs.resume_secs().is_none(), "an older unsent stop must not overwrite the server");

        // One NEWER than the server's goes up, with its own time.
        sqlx::query("INSERT INTO watch_unsent (kind, id, played_at) VALUES ('movie', 7, '2099-01-01 00:00:00')")
            .execute(&pool)
            .await
            .unwrap();
        flush_unsent(&pool, Some(LIB)).await;
        let waiting: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM watch_unsent").fetch_one(&pool).await.unwrap();
        let theirs = client.user_data(&item).await.unwrap();
        eprintln!("unsent stop sent: played {}, resume {:?}, last {:?}", theirs.played, theirs.resume_secs(), theirs.last_played_date);
        assert_eq!(waiting, 0);
        assert!(!theirs.played && close(theirs.resume_secs(), Some(300.0)));
        assert_eq!(theirs.last_played_date.as_deref().and_then(local_time).as_deref(), Some("2099-01-01 00:00:00"));

        // Put the account back as it was.
        client.mark_played(&item, before.played).await.expect("restoring the watched mark");
        if before.resume_secs().is_some() || before.last_played_date.is_some() {
            let at = before.last_played_date.clone().unwrap_or_else(|| server_time("2026-01-01 00:00:00"));
            client.set_play_state(&item, before.resume_secs(), before.played, &at).await.expect("restoring the resume point");
        }
        let after = client.user_data(&item).await.unwrap();
        eprintln!("after: played {}, resume {:?}", after.played, after.resume_secs());
        assert_eq!((after.played, after.resume_secs()), (before.played, before.resume_secs()));

        remote::hold_client_for_test(SRV, None);
        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
