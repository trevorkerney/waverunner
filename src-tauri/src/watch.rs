//! Watch history — progress recording and watched-state queries.
//!
//! Recording rides the existing mpv event loop: the frontend declares what is
//! playing (`set_watch_target`) and the loop calls `record_progress` every ~5s
//! of actual playback (pause stops time-pos events, so pauses write nothing).
//! Interactive titles bypass this — their driver records its own resume
//! payload and flips `movie_watch.watched` when an ending is reached.

use serde::Serialize;
use sqlx::SqlitePool;
use tauri::State;

use crate::AppState;

// The rules are Jellyfin's own, with its default numbers (their call,
// 2026-12-21: local libraries behave as server libraries do). On a server
// library the server applies them itself — with whatever its admin set —
// and its verdict replaces the one made here (watch_sync.rs).

/// No resume point in the first part of a title, in percent of its length.
const MIN_RESUME_PCT: f64 = 5.0;
/// Past this much of a title it counts as watched.
const MAX_RESUME_PCT: f64 = 90.0;
/// A title shorter than this never gets a resume point: leaving it partway
/// counts as watching it.
const MIN_RESUME_DURATION_SECS: f64 = 300.0;

/// What the player is currently playing, for progress attribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WatchTarget {
    Movie { entry_id: i64 },
    Episode { episode_id: i64 },
}

impl WatchTarget {
    pub(crate) fn table_and_id(&self) -> (&'static str, &'static str, i64) {
        match self {
            WatchTarget::Movie { entry_id } => ("movie_watch", "entry_id", *entry_id),
            WatchTarget::Episode { episode_id } => ("episode_watch", "episode_id", *episode_id),
        }
    }

    /// "movie" | "episode", with the row's id.
    pub(crate) fn kind_and_id(&self) -> (&'static str, i64) {
        match self {
            WatchTarget::Movie { entry_id } => ("movie", *entry_id),
            WatchTarget::Episode { episode_id } => ("episode", *episode_id),
        }
    }
}

/// Where one moment of playback leaves a title.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Verdict {
    /// Too near the start to count: no resume point.
    Beginning,
    /// Somewhere worth coming back to.
    Resume(f64),
    /// Near enough the end (or too short to resume): watched.
    Finished,
}

pub(crate) fn verdict(position_secs: f64, duration_secs: f64) -> Verdict {
    let pct = position_secs / duration_secs * 100.0;
    if pct < MIN_RESUME_PCT {
        Verdict::Beginning
    } else if pct > MAX_RESUME_PCT || position_secs >= duration_secs - 1.0 {
        Verdict::Finished
    } else if duration_secs < MIN_RESUME_DURATION_SECS {
        Verdict::Finished
    } else {
        Verdict::Resume(position_secs)
    }
}

/// Upsert one progress sample.
///
///   - Near the start: no resume point (one already there is dropped — the
///     title was started over), and no row is made, so brushing past a
///     title leaves no trace.
///   - In the middle: a resume point. A WATCHED title stays watched while
///     it is watched again (it shows on Continue Watching by its resume
///     point); this replaced the 2026-12-12 rule that made it unwatched.
///   - Near the end: watched, and the resume point goes. `watched_at` keeps
///     the first finish.
pub async fn record_progress(pool: &SqlitePool, target: WatchTarget, position_secs: f64, duration_secs: f64) {
    if duration_secs <= 0.0 || position_secs < 0.0 {
        return;
    }
    let (table, key, id) = target.table_and_id();
    let verdict = verdict(position_secs, duration_secs);
    let query = match verdict {
        Verdict::Finished => format!(
            "INSERT INTO {table} ({key}, position_secs, duration_secs, watched, watched_at, last_played_at)
             VALUES (?, NULL, ?, 1, datetime('now'), datetime('now'))
             ON CONFLICT({key}) DO UPDATE SET
                position_secs = NULL,
                duration_secs = excluded.duration_secs,
                watched = 1,
                watched_at = COALESCE({table}.watched_at, excluded.watched_at),
                last_played_at = excluded.last_played_at"
        ),
        Verdict::Resume(_) => format!(
            "INSERT INTO {table} ({key}, position_secs, duration_secs, watched, last_played_at)
             VALUES (?1, ?2, ?3, 0, datetime('now'))
             ON CONFLICT({key}) DO UPDATE SET
                position_secs = excluded.position_secs,
                duration_secs = excluded.duration_secs,
                last_played_at = excluded.last_played_at"
        ),
        // A watched title barely started again keeps its date: it only
        // counts as played again once it is past the start.
        Verdict::Beginning => format!(
            "UPDATE {table} SET
                position_secs = NULL,
                last_played_at = CASE WHEN watched = 1 THEN last_played_at ELSE datetime('now') END
             WHERE {key} = ?"
        ),
    };
    let mut q = sqlx::query(&query).bind(id);
    match verdict {
        Verdict::Finished => q = q.bind(duration_secs),
        Verdict::Resume(position) => q = q.bind(position).bind(duration_secs),
        Verdict::Beginning => {}
    }
    if let Err(e) = q.execute(pool).await {
        eprintln!("watch: progress write failed: {e}");
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// Declare what the player is about to play (or None for untracked files like
/// extras). Called by the frontend just before each loadfile.
#[tauri::command]
pub async fn set_watch_target(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    kind: Option<String>,
    id: Option<i64>,
) -> Result<(), String> {
    let target = match (kind.as_deref(), id) {
        (Some("movie"), Some(id)) => Some(WatchTarget::Movie { entry_id: id }),
        (Some("episode"), Some(id)) => Some(WatchTarget::Episode { episode_id: id }),
        _ => None,
    };
    let guard = state.player.lock().map_err(|e| e.to_string())?;
    if let Some(inner) = guard.as_ref() {
        // This is the line between two plays: what was playing ends here,
        // at the place it had reached, before the next thing takes its name.
        let ending = crate::player::ending_play(inner);
        *inner.watch.lock().map_err(|e| e.to_string())? = target;
        crate::watch_sync::finish(&app, state.app_db.clone(), ending);
    }
    drop(guard);
    // Rich presence follows the same declaration. Untracked files (extras,
    // interactive sessions) clear rather than show a stale card.
    match target {
        Some(target) => {
            let pool = state.app_db.clone();
            tauri::async_runtime::spawn(crate::discord_presence::video_started(pool, target));
        }
        None => crate::discord_presence::stopped(crate::discord_presence::Kind::Video),
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct WatchState {
    pub position_secs: Option<f64>,
    pub duration_secs: Option<f64>,
    pub watched: bool,
    /// Deliberately marked unwatched (explicit row; watched is the default
    /// state of a personal library, so this is what gets surfaced).
    pub unwatched: bool,
    /// Interactive titles: a mid-story resume exists (Play → "Resume").
    pub interactive_resume: bool,
}

/// Watch state for a movie detail page (also covers interactive titles).
#[tauri::command]
pub async fn get_watch_state(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    entry_id: i64,
) -> Result<WatchState, String> {
    // A server library's title: what is kept here answers at once, and the
    // server is asked in the background (the page hears if it differs).
    crate::watch_sync::refresh_title(&app, state.app_db.clone(), entry_id);
    let row: Option<(Option<f64>, Option<f64>, i64)> = sqlx::query_as(
        "SELECT position_secs, duration_secs, watched FROM movie_watch WHERE entry_id = ?",
    )
    .bind(entry_id)
    .fetch_optional(&state.app_db)
    .await
    .map_err(|e| e.to_string())?;
    let resume: Option<(i64,)> =
        sqlx::query_as("SELECT entry_id FROM interactive_resume WHERE entry_id = ?")
            .bind(entry_id)
            .fetch_optional(&state.app_db)
            .await
            .map_err(|e| e.to_string())?;
    let unwatched = matches!(&row, Some((p, _, w)) if *w == 0 && p.is_none());
    let (position_secs, duration_secs, watched) = row.map_or((None, None, false), |(p, d, w)| (p, d, w != 0));
    Ok(WatchState { position_secs, duration_secs, watched, unwatched, interactive_resume: resume.is_some() })
}

#[derive(Debug, Serialize)]
pub struct EpisodeWatch {
    pub episode_id: i64,
    pub position_secs: Option<f64>,
    pub duration_secs: Option<f64>,
    pub watched: bool,
}

/// All watch rows for a show's episodes (indicators on the episode list).
#[tauri::command]
pub async fn get_show_watch(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    show_id: i64,
) -> Result<Vec<EpisodeWatch>, String> {
    crate::watch_sync::refresh_title(&app, state.app_db.clone(), show_id);
    let rows: Vec<(i64, Option<f64>, Option<f64>, i64)> = sqlx::query_as(
        "SELECT ew.episode_id, ew.position_secs, ew.duration_secs, ew.watched
         FROM episode_watch ew
         JOIN episode e ON e.id = ew.episode_id
         JOIN season s ON s.id = e.season_id
         WHERE s.show_id = ?",
    )
    .bind(show_id)
    .fetch_all(&state.app_db)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(episode_id, position_secs, duration_secs, watched)| EpisodeWatch {
            episode_id,
            position_secs,
            duration_secs,
            watched: watched != 0,
        })
        .collect())
}

#[derive(Debug, Serialize)]
pub struct ContinueTarget {
    pub episode_id: i64,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
    pub position_secs: Option<f64>,
}

/// Where the show's Play button should land: the most recently played
/// unfinished episode, else the first unwatched episode in show order, else
/// None (everything watched → caller plays from the top).
#[tauri::command]
pub async fn get_show_continue(
    state: State<'_, AppState>,
    show_id: i64,
) -> Result<Option<ContinueTarget>, String> {
    continue_for_show(&state.app_db, show_id).await
}

/// get_show_continue's body, callable per show by aggregates (the Home hub's
/// continue-watching rail).
pub(crate) async fn continue_for_show(
    pool: &SqlitePool,
    show_id: i64,
) -> Result<Option<ContinueTarget>, String> {
    // A resume point is in-progress whatever the watched flag says (an
    // episode being watched again holds both).
    let in_progress: Option<(i64, Option<i64>, Option<i64>, Option<f64>)> = sqlx::query_as(
        "SELECT e.id, s.season_number, e.episode_number, ew.position_secs
         FROM episode_watch ew
         JOIN episode e ON e.id = ew.episode_id
         JOIN season s ON s.id = e.season_id
         WHERE s.show_id = ? AND ew.position_secs IS NOT NULL
         ORDER BY ew.last_played_at DESC
         LIMIT 1",
    )
    .bind(show_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    if let Some((episode_id, season_number, episode_number, position_secs)) = in_progress {
        return Ok(Some(ContinueTarget { episode_id, season_number, episode_number, position_secs }));
    }

    // First unwatched, in the same order the episode list plays: season order,
    // then episode order within it. A season can hold two files for one
    // episode number; watching either one covers the number, so its twin
    // isn't offered as the next thing to watch.
    let first_unwatched: Option<(i64, Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT e.id, s.season_number, e.episode_number
         FROM episode e
         JOIN season s ON s.id = e.season_id
         WHERE s.show_id = ?
           AND NOT EXISTS (
               SELECT 1 FROM episode_watch ew
               JOIN episode e2 ON e2.id = ew.episode_id
               WHERE ew.watched = 1
                 AND (e2.id = e.id
                      OR (e2.season_id = e.season_id AND e2.episode_number = e.episode_number)))
         ORDER BY s.sort_order, s.season_number, e.sort_order, e.episode_number
         LIMIT 1",
    )
    .bind(show_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    // Skip the degenerate case: nothing watched at all → plain Play, no label.
    if first_unwatched.is_some() {
        let any_watched: Option<(i64,)> = sqlx::query_as(
            "SELECT 1 FROM episode_watch ew JOIN episode e ON e.id = ew.episode_id
             JOIN season s ON s.id = e.season_id WHERE s.show_id = ? AND ew.watched = 1 LIMIT 1",
        )
        .bind(show_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
        if any_watched.is_none() {
            return Ok(None);
        }
    }
    Ok(first_unwatched.map(|(episode_id, season_number, episode_number)| ContinueTarget {
        episode_id,
        season_number,
        episode_number,
        position_secs: None,
    }))
}

/// One card on the Home hub's continue-watching rail.
#[derive(Debug, Serialize)]
pub struct ContinueWatchingItem {
    /// "movie" | "show"
    pub kind: String,
    /// Movie entry or show entry.
    pub entry_id: i64,
    pub library_id: String,
    pub title: String,
    /// Resolved cached cover path (grid convention), when any.
    pub cover: Option<String>,
    /// The frame the user left at (captured on player close), when any.
    /// Preferred card art; falls back to backdrop, then a cover treatment.
    pub frame: Option<String>,
    /// Selected/first cached backdrop for the entry, when any.
    pub backdrop: Option<String>,
    pub last_played_at: String,
    pub position_secs: Option<f64>,
    pub duration_secs: Option<f64>,
    // Show-only: the continue target episode.
    pub episode_id: Option<i64>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
    pub episode_title: Option<String>,
}

/// The Home hub's "where you left off" rail, across ALL video libraries:
/// in-progress movies plus shows with a continue target, most recent activity
/// first. Interactive titles are skipped — their resume goes through the
/// branch-graph driver, and a linear resume would be wrong.
#[tauri::command]
pub async fn get_continue_watching(
    state: State<'_, AppState>,
    limit: Option<i64>,
) -> Result<Vec<ContinueWatchingItem>, String> {
    video_rail(&state, limit.unwrap_or(20).max(1), false).await
}

/// Watch HISTORY, most recent first — everything played, whatever its state
/// (in-progress, finished, rewatched). Same card shape as continue-watching;
/// one card per show.
#[tauri::command]
pub async fn get_recently_watched(
    state: State<'_, AppState>,
    limit: Option<i64>,
) -> Result<Vec<ContinueWatchingItem>, String> {
    video_rail(&state, limit.unwrap_or(20).max(1), true).await
}

/// "Remove from Recently watched": clears the recency timestamps (the rails'
/// inclusion signal) while leaving watched flags and resume positions alone —
/// grid checkmarks/bars and detail-page Resume survive. Note this removes an
/// in-progress item from Continue Watching too (recency is what put it
/// there); the next play re-stamps everything.
#[tauri::command]
pub async fn dismiss_recently_watched(
    state: State<'_, AppState>,
    kind: String,
    id: i64,
) -> Result<(), String> {
    // On a server library the date is the server's and comes back with the
    // next read of it, so what was dismissed is remembered: the title
    // returns to the rail only when it is played again (watch_sync.rs).
    let noted = match kind.as_str() {
        "movie" => {
            sqlx::query(
                "INSERT OR REPLACE INTO watch_dismissed (kind, id, played_at)
                 SELECT 'movie', entry_id, last_played_at FROM movie_watch
                 WHERE entry_id = ? AND last_played_at IS NOT NULL",
            )
            .bind(id)
            .execute(&state.app_db)
            .await
        }
        "show" => {
            sqlx::query(
                "INSERT OR REPLACE INTO watch_dismissed (kind, id, played_at)
                 SELECT 'episode', ew.episode_id, ew.last_played_at FROM episode_watch ew
                 JOIN episode e ON e.id = ew.episode_id
                 JOIN season s ON s.id = e.season_id
                 WHERE s.show_id = ? AND ew.last_played_at IS NOT NULL",
            )
            .bind(id)
            .execute(&state.app_db)
            .await
        }
        _ => Ok(Default::default()),
    };
    noted.map_err(|e| e.to_string())?;
    match kind.as_str() {
        "movie" => {
            sqlx::query("UPDATE movie_watch SET last_played_at = NULL WHERE entry_id = ?")
                .bind(id)
                .execute(&state.app_db)
                .await
                .map_err(|e| e.to_string())?;
        }
        "show" => {
            sqlx::query(
                "UPDATE episode_watch SET last_played_at = NULL WHERE episode_id IN (
                    SELECT e.id FROM episode e JOIN season s ON s.id = e.season_id WHERE s.show_id = ?
                 )",
            )
            .bind(id)
            .execute(&state.app_db)
            .await
            .map_err(|e| e.to_string())?;
        }
        other => return Err(format!("unknown kind '{other}'")),
    }
    Ok(())
}

/// Shared card builder for the Home rails. history=false → strictly
/// in-progress (continue watching); history=true → any played row.
async fn video_rail(
    state: &State<'_, AppState>,
    cap: i64,
    history: bool,
) -> Result<Vec<ContinueWatchingItem>, String> {
    let pool = &state.app_db;
    let mut items: Vec<ContinueWatchingItem> = Vec::new();

    // The frame captured at player close, keyed the same way it was written.
    let frames_dir = state.app_data_dir.join("cache").join("resume_frames");
    let frame_for = |kind: &str, id: i64| -> Option<String> {
        let p = frames_dir.join(format!("{kind}_{id}.jpg"));
        p.exists().then(|| p.to_string_lossy().to_string())
    };

    // Per-library cover maps, fetched lazily (the rail usually spans one).
    let mut covers_cache: std::collections::HashMap<String, std::collections::HashMap<String, Vec<String>>> =
        std::collections::HashMap::new();

    // In progress = has a resume point, watched before or not (a title
    // being watched again is in progress too).
    let movie_filter = if history { "" } else { "AND mw.position_secs IS NOT NULL" };
    let movie_sql = format!(
        "SELECT me.id, me.library_id, m.title, m.folder_path, m.selected_cover,
                mw.position_secs, mw.duration_secs, mw.last_played_at
         FROM movie_watch mw
         JOIN movie m ON m.id = mw.entry_id
         JOIN media_entry me ON me.id = mw.entry_id
         WHERE mw.last_played_at IS NOT NULL
           {movie_filter}
           AND NOT EXISTS (SELECT 1 FROM interactive_resume ir WHERE ir.entry_id = mw.entry_id)
         ORDER BY mw.last_played_at DESC
         LIMIT ?"
    );
    let movie_rows: Vec<(i64, String, String, String, Option<String>, Option<f64>, Option<f64>, String)> =
        sqlx::query_as(&movie_sql)
            .bind(cap)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;

    for (entry_id, library_id, title, folder_path, selected_cover, position_secs, duration_secs, last_played_at) in movie_rows {
        if !covers_cache.contains_key(&library_id) {
            let map = crate::commands::get_all_cached_covers(pool, &library_id)
                .await
                .map_err(|e| e.to_string())?;
            covers_cache.insert(library_id.clone(), map);
        }
        let cover = covers_cache.get(&library_id).and_then(|m| {
            let covers = m.get(&folder_path)?;
            match &selected_cover {
                Some(sel) if covers.contains(sel) => Some(sel.clone()),
                _ => covers.first().cloned(),
            }
        });
        let backdrop = crate::commands::entry_backdrop(pool, entry_id).await?;
        items.push(ContinueWatchingItem {
            kind: "movie".into(),
            entry_id,
            library_id,
            title,
            cover,
            frame: frame_for("movie", entry_id),
            backdrop,
            last_played_at,
            position_secs,
            duration_secs,
            episode_id: None,
            season_number: None,
            episode_number: None,
            episode_title: None,
        });
    }

    // Shows: strictly IN-PROGRESS episodes (a resume point), newest
    // activity first, one card per show. Deliberately NOT the show page's
    // continue logic — its first-unwatched fallback surfaces S1E1 for a show
    // started mid-run, and it makes "mark as watched" unable to clear a card.
    // The rail is "where you left off", and only a mid-episode is that.
    let ep_filter = if history { "" } else { "AND ew.position_secs IS NOT NULL" };
    let ep_sql = format!(
        "SELECT sh.id, me.library_id, sh.title, sh.folder_path, sh.selected_cover,
                e.id, se.season_number, e.episode_number, e.title,
                ew.position_secs, ew.duration_secs, ew.last_played_at
         FROM episode_watch ew
         JOIN episode e ON e.id = ew.episode_id
         JOIN season se ON se.id = e.season_id
         JOIN show sh ON sh.id = se.show_id
         JOIN media_entry me ON me.id = sh.id
         WHERE ew.last_played_at IS NOT NULL
           {ep_filter}
         ORDER BY ew.last_played_at DESC",
    );
    let ep_rows: Vec<(i64, String, String, String, Option<String>, i64, Option<i64>, Option<i64>, String, Option<f64>, Option<f64>, String)> =
        sqlx::query_as(&ep_sql)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;

    let mut seen_shows: std::collections::HashSet<i64> = std::collections::HashSet::new();
    for (show_id, library_id, title, folder_path, selected_cover, episode_id, season_number, episode_number, episode_title, position_secs, duration_secs, last_played_at) in ep_rows {
        if !seen_shows.insert(show_id) {
            continue; // one card per show — the most recent episode wins
        }
        if items.len() >= cap as usize * 2 {
            break; // plenty to merge/sort below
        }
        if !covers_cache.contains_key(&library_id) {
            let map = crate::commands::get_all_cached_covers(pool, &library_id)
                .await
                .map_err(|e| e.to_string())?;
            covers_cache.insert(library_id.clone(), map);
        }
        let cover = covers_cache.get(&library_id).and_then(|m| {
            let covers = m.get(&folder_path)?;
            match &selected_cover {
                Some(sel) if covers.contains(sel) => Some(sel.clone()),
                _ => covers.first().cloned(),
            }
        });
        let backdrop = crate::commands::entry_backdrop(pool, show_id).await?;
        items.push(ContinueWatchingItem {
            kind: "show".into(),
            entry_id: show_id,
            library_id,
            title,
            cover,
            // Frames are per-EPISODE — captured when that episode was the one
            // playing at close.
            frame: frame_for("episode", episode_id),
            backdrop,
            last_played_at,
            position_secs,
            duration_secs,
            episode_id: Some(episode_id),
            season_number,
            episode_number,
            episode_title: Some(episode_title).filter(|t| !t.is_empty()),
        });
    }

    // SQLite datetimes sort correctly as strings.
    items.sort_by(|a, b| b.last_played_at.cmp(&a.last_played_at));
    items.truncate(cap as usize);
    Ok(items)
}

/// Manually flip watched state. Marking watched clears the resume point;
/// marking unwatched writes an EXPLICIT unwatched row (watched=0, no resume)
/// — distinct from never-tracked, so the grid can badge deliberately
/// unwatched titles without badging the whole library.
#[tauri::command]
pub async fn mark_watched(
    state: State<'_, AppState>,
    kind: String,
    id: i64,
    watched: bool,
) -> Result<(), String> {
    let target = match kind.as_str() {
        "movie" => WatchTarget::Movie { entry_id: id },
        "episode" => WatchTarget::Episode { episode_id: id },
        _ => return Err(format!("unknown watch kind '{kind}'")),
    };
    // A server library's title is marked ON the server — every app of the
    // account sees it — and what is kept here follows the server's answer.
    if let Some((library_id, item_id)) = crate::watch_sync::server_item(&state.app_db, target).await {
        return crate::watch_sync::mark(&state.app_db, &library_id, &item_id, target, watched).await;
    }
    let (table, key, id) = target.table_and_id();
    let query = if watched {
        format!(
            "INSERT INTO {table} ({key}, position_secs, watched, watched_at, last_played_at)
             VALUES (?, NULL, 1, datetime('now'), datetime('now'))
             ON CONFLICT({key}) DO UPDATE SET
                position_secs = NULL, watched = 1,
                watched_at = COALESCE({table}.watched_at, datetime('now'))"
        )
    } else {
        format!(
            "INSERT INTO {table} ({key}, position_secs, watched, watched_at)
             VALUES (?, NULL, 0, NULL)
             ON CONFLICT({key}) DO UPDATE SET
                position_secs = NULL, watched = 0, watched_at = NULL"
        )
    };
    sqlx::query(&query)
        .bind(id)
        .execute(&state.app_db)
        .await
        .map_err(|e| e.to_string())?;
    // Unwatching an interactive title also forgets its mid-story resume.
    if !watched {
        if let WatchTarget::Movie { entry_id } = target {
            let _ = sqlx::query("DELETE FROM interactive_resume WHERE entry_id = ?")
                .bind(entry_id)
                .execute(&state.app_db)
                .await;
        }
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct EntryWatchFlags {
    pub id: i64,
    pub watched: bool,
    pub watch_progress: Option<f64>,
    pub unwatched: bool,
    pub has_progress: bool,
}

/// Recompute the per-entry watch flags for a batch of ids — the grid bakes
/// these into cached entry lists, so the frontend refreshes them after
/// playback instead of re-fetching whole views. Mirrors the listing-time
/// flag pass in commands.rs (movies join movie_watch; shows roll up their
/// episodes; shows keep watched=false for parity with that pass).
#[tauri::command]
pub async fn get_watch_flags(
    state: State<'_, AppState>,
    entry_ids: Vec<i64>,
) -> Result<Vec<EntryWatchFlags>, String> {
    let pool = &state.app_db;
    let mut out: Vec<EntryWatchFlags> = Vec::new();
    for chunk in entry_ids.chunks(900) {
        let placeholders = vec!["?"; chunk.len()].join(",");

        let movie_query = format!(
            "SELECT me.id,
                    COALESCE(mw.watched, 0),
                    CASE WHEN mw.position_secs IS NOT NULL AND mw.duration_secs > 0
                         THEN mw.position_secs / mw.duration_secs ELSE NULL END,
                    (mw.entry_id IS NOT NULL AND mw.watched = 0 AND mw.position_secs IS NULL),
                    (mw.position_secs IS NOT NULL)
             FROM media_entry me
             JOIN media_entry_type met ON met.id = me.entry_type_id AND met.name = 'movie'
             LEFT JOIN movie_watch mw ON mw.entry_id = me.id
             WHERE me.id IN ({placeholders})"
        );
        let mut q = sqlx::query_as::<_, (i64, i64, Option<f64>, bool, bool)>(&movie_query);
        for id in chunk {
            q = q.bind(id);
        }
        for (id, watched, watch_progress, unwatched, has_progress) in
            q.fetch_all(pool).await.map_err(|e| e.to_string())?
        {
            out.push(EntryWatchFlags { id, watched: watched != 0, watch_progress, unwatched, has_progress });
        }

        let show_query = format!(
            "SELECT me.id,
                    COUNT(e.id),
                    COALESCE(SUM(CASE WHEN ew.watched = 1 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN ew.position_secs IS NOT NULL THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN ew.episode_id IS NOT NULL
                                       AND ew.watched = 0
                                       AND ew.position_secs IS NULL
                                      THEN 1 ELSE 0 END), 0)
             FROM media_entry me
             JOIN media_entry_type met ON met.id = me.entry_type_id AND met.name = 'show'
             JOIN season s ON s.show_id = me.id
             JOIN episode e ON e.season_id = s.id
             LEFT JOIN episode_watch ew ON ew.episode_id = e.id
             WHERE me.id IN ({placeholders})
             GROUP BY me.id"
        );
        let mut q = sqlx::query_as::<_, (i64, i64, i64, i64, i64)>(&show_query);
        for id in chunk {
            q = q.bind(id);
        }
        for (id, total, watched, in_progress, explicit) in
            q.fetch_all(pool).await.map_err(|e| e.to_string())?
        {
            out.push(EntryWatchFlags {
                id,
                watched: false,
                watch_progress: None,
                unwatched: total > 0 && explicit == total,
                has_progress: (watched > 0 || in_progress > 0) && watched < total,
            });
        }
    }
    Ok(out)
}

/// Mark every episode of a show watched/unwatched at once (same explicit
/// semantics as mark_watched).
#[tauri::command]
pub async fn mark_show_watched(
    state: State<'_, AppState>,
    show_id: i64,
    watched: bool,
) -> Result<(), String> {
    // A server library's show: the server marks every episode under it.
    if crate::watch_sync::mark_show(&state.app_db, show_id, watched).await? {
        return Ok(());
    }
    let query = if watched {
        "INSERT INTO episode_watch (episode_id, position_secs, watched, watched_at, last_played_at)
         SELECT e.id, NULL, 1, datetime('now'), datetime('now')
         FROM episode e JOIN season s ON s.id = e.season_id WHERE s.show_id = ?1
         ON CONFLICT(episode_id) DO UPDATE SET
            position_secs = NULL, watched = 1,
            watched_at = COALESCE(episode_watch.watched_at, datetime('now'))"
    } else {
        "INSERT INTO episode_watch (episode_id, position_secs, watched, watched_at)
         SELECT e.id, NULL, 0, NULL
         FROM episode e JOIN season s ON s.id = e.season_id WHERE s.show_id = ?1
         ON CONFLICT(episode_id) DO UPDATE SET
            position_secs = NULL, watched = 0, watched_at = NULL"
    };
    sqlx::query(query)
        .bind(show_id)
        .execute(&state.app_db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moment_of_playback_is_judged_by_jellyfins_rules() {
        let film = 3.0 * 3600.0;
        // The first 5% leaves no resume point (9 minutes of a 3-hour film).
        assert_eq!(verdict(8.0 * 60.0, film), Verdict::Beginning);
        assert_eq!(verdict(10.0 * 60.0, film), Verdict::Resume(600.0));
        // Up to 90% is a place to come back to; past it the film is watched.
        assert_eq!(verdict(0.9 * film, film), Verdict::Resume(0.9 * film));
        assert_eq!(verdict(0.9 * film + 1.0, film), Verdict::Finished);
        // The very end counts whatever the percentages say.
        assert_eq!(verdict(film - 0.5, film), Verdict::Finished);
        // Under five minutes there is no resume point: leaving partway is
        // watching it — but brushing its start still isn't.
        assert_eq!(verdict(120.0, 240.0), Verdict::Finished);
        assert_eq!(verdict(5.0, 240.0), Verdict::Beginning);
    }

    /// A watched title watched again stays watched and gains a resume
    /// point; starting it over drops the resume point; finishing clears it.
    #[tokio::test]
    async fn watching_again_keeps_a_title_watched() {
        let dir = std::env::temp_dir().join(format!("wr-watch-rules-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::db::create_app_pool(&dir.join("t.db")).await.unwrap();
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
            sqlx::query_as::<_, (Option<f64>, i64)>("SELECT position_secs, watched FROM movie_watch WHERE entry_id = 7")
                .fetch_optional(&pool)
                .await
                .unwrap()
        };
        let film = 7200.0;

        // Brushing past it leaves no trace.
        record_progress(&pool, movie, 60.0, film).await;
        assert_eq!(row().await, None);
        // Partway: a resume point.
        record_progress(&pool, movie, 3000.0, film).await;
        assert_eq!(row().await, Some((Some(3000.0), 0)));
        // To the end: watched, the resume point gone.
        record_progress(&pool, movie, 7000.0, film).await;
        assert_eq!(row().await, Some((None, 1)));
        // Watched again partway: still watched, with a resume point.
        record_progress(&pool, movie, 1800.0, film).await;
        assert_eq!(row().await, Some((Some(1800.0), 1)));
        // Started over: the resume point goes, the mark stays.
        record_progress(&pool, movie, 30.0, film).await;
        assert_eq!(row().await, Some((None, 1)));

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
