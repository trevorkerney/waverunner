//! What has to be done before a library's matching pass may run, and the
//! pass that waits for it (their call, 2026-12-22):
//!
//! 1. every track fingerprinted (tried, that is — acoustid.rs). A pass
//!    without the prints decides on titles alone, and worse;
//! 2. every combine suggestion combined or dismissed, and no combine still
//!    running. What belongs together is matched as one album.
//!
//! A pass can be queued instead: it starts by itself the moment nothing is
//! left to wait for, and stays queued over a restart of the app. Both ways
//! of starting one — the button (music_mb::music_match_begin) and the queue
//! — go through `ensure_ready`, so no page can start one early.

use std::time::Duration;

use serde::Serialize;
use sqlx::SqlitePool;
use tauri::{Manager, State};

use crate::AppState;

/// library_setting key: a pass the person queued. Gone when a pass of the
/// library starts, when they unqueue it, and when they cancel the
/// fingerprinting it waits for.
const QUEUED_KEY: &str = "mb_pass_queued";

/// Where a library stands before its pass.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct PassSteps {
    /// Tracks never fingerprinted.
    pub tracks_left: i64,
    /// The fingerprint job is on.
    pub fingerprinting: bool,
    /// Combine suggestions neither combined nor dismissed.
    pub combines: i64,
    /// A combine is running, or waiting its turn.
    pub combining: bool,
    /// A pass is queued.
    pub queued: bool,
    /// What a pass waits for, worded (their wording) to follow "can't be run
    /// until" or "starts by itself once". None = nothing: it can run.
    pub waiting_for: Option<String>,
}

pub(crate) async fn steps(pool: &SqlitePool, library_id: &str) -> Result<PassSteps, String> {
    let tracks_left = crate::acoustid::tracks_left(pool, library_id).await?;
    let fingerprinting = crate::acoustid::is_running(library_id);
    let combines = crate::music_shape::open_count(pool, library_id).await?;
    // Only a combine holds albums (jobs.rs).
    let combining = crate::jobs::snapshot()
        .iter()
        .any(|j| j.library_id.as_deref() == Some(library_id) && !j.album_ids.is_empty());
    Ok(PassSteps {
        tracks_left,
        fingerprinting,
        combines,
        combining,
        queued: is_queued(pool, library_id).await?,
        waiting_for: waiting_for(tracks_left > 0 || fingerprinting, combines, combining),
    })
}

fn waiting_for(fingerprints: bool, combines: i64, combining: bool) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if fingerprints {
        parts.push("fingerprinting finishes".to_string());
    }
    match combines {
        0 if combining => parts.push("the running combine is done".to_string()),
        0 => {}
        1 => parts.push("the suggestion is answered".to_string()),
        n => parts.push(format!("the {n} suggestions are answered")),
    }
    (!parts.is_empty()).then(|| parts.join(" and "))
}

/// May a pass of this library start right now? Err says, as a sentence, what
/// stands in the way.
pub(crate) async fn ensure_ready(pool: &SqlitePool, library_id: &str) -> Result<(), String> {
    // The per-library opt-out: the UI hides every entry point, but no pass
    // should ever reach MusicBrainz against a recorded "off".
    if !crate::commands::library_online_metadata(pool, library_id).await? {
        return Err("Online metadata is turned off for this library".to_string());
    }
    if crate::commands::is_scanning(library_id) {
        return Err("The matching pass can't run while the library is being scanned.".to_string());
    }
    match steps(pool, library_id).await?.waiting_for {
        Some(what) => Err(format!("The matching pass can't be run until {what}.")),
        None => Ok(()),
    }
}

async fn is_queued(pool: &SqlitePool, library_id: &str) -> Result<bool, String> {
    let value: Option<String> =
        sqlx::query_scalar("SELECT value FROM library_setting WHERE library_id = ? AND key = ?")
            .bind(library_id)
            .bind(QUEUED_KEY)
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?;
    Ok(value.as_deref() == Some("1"))
}

pub(crate) async fn set_queued(pool: &SqlitePool, library_id: &str, queued: bool) -> Result<(), String> {
    let sql = if queued {
        "INSERT OR REPLACE INTO library_setting (library_id, key, value) VALUES (?, ?, '1')"
    } else {
        "DELETE FROM library_setting WHERE library_id = ? AND key = ?"
    };
    sqlx::query(sql)
        .bind(library_id)
        .bind(QUEUED_KEY)
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Start a queued pass that has nothing left to wait for. Called wherever
/// the last thing in its way may just have gone: the fingerprint job's end,
/// a suggestion answered, a combine's end, a scan's end, another pass's end.
/// A moment later rather than at once — the caller is usually still putting
/// things away.
pub(crate) fn check_queued() {
    let Some(app) = crate::music_mb::app_handle() else { return }; // a test
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let pool = app.state::<AppState>().app_db.clone();
        let queued: Vec<String> = match sqlx::query_scalar(
            "SELECT library_id FROM library_setting WHERE key = ? AND value = '1' ORDER BY library_id",
        )
        .bind(QUEUED_KEY)
        .fetch_all(&pool)
        .await
        {
            Ok(rows) => rows,
            Err(e) => {
                eprintln!("[pass] reading the queue: {e}");
                return;
            }
        };
        // One at a time: the end of this pass asks again for the next.
        for library_id in queued {
            if ensure_ready(&pool, &library_id).await.is_ok()
                && crate::music_mb::spawn_enrich(app.clone(), library_id)
            {
                break;
            }
        }
    });
}

/// Where the library stands, for the Metadata page and the strip on the
/// other pages.
#[tauri::command]
pub async fn music_pass_steps(state: State<'_, AppState>, library_id: String) -> Result<PassSteps, String> {
    steps(&state.app_db, &library_id).await
}

/// Queue the library's pass, or take it off the queue. Queued with nothing
/// left to wait for (the last step finished as they clicked), it starts now.
#[tauri::command]
pub async fn music_queue_pass(
    state: State<'_, AppState>,
    library_id: String,
    queued: bool,
) -> Result<(), String> {
    if queued && !crate::commands::library_online_metadata(&state.app_db, &library_id).await? {
        return Err("Online metadata is turned off for this library".to_string());
    }
    set_queued(&state.app_db, &library_id, queued).await?;
    if queued {
        check_queued();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acoustid::tests::album_of;
    use crate::music::tests::names_library;

    /// A stored suggestion, with the detector marked as having run (the
    /// first read would otherwise recompute, and clear it).
    async fn suggest(pool: &SqlitePool, key: &str, members: &[i64]) {
        sqlx::query(
            "INSERT OR REPLACE INTO library_setting (library_id, key, value) VALUES ('lib1', 'shape_hints_computed', ?)",
        )
        .bind(crate::music_shape::DETECTOR_VERSION.to_string())
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO album_shape_hint (library_id, key, kind, mode, confidence, reason, member_ids)
             VALUES ('lib1', ?, 'k', 'merge', 'high', '', ?)",
        )
        .bind(key)
        .bind(serde_json::to_string(members).unwrap())
        .execute(pool)
        .await
        .unwrap();
    }

    async fn dismiss(pool: &SqlitePool, key: &str) {
        sqlx::query("INSERT INTO album_shape_dismiss (library_id, key) VALUES ('lib1', ?)")
            .bind(key)
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_pass_waits_for_the_fingerprints_and_the_combines() {
        let (dir, pool) = names_library("pass-gate").await;
        let mut ids = Vec::new();
        for (title, hash) in [("One", "h1"), ("Two", "h2"), ("Three", "h3")] {
            ids.push(album_of(&pool, title, &[hash]).await);
        }
        suggest(&pool, "a", &ids[..2]).await;
        suggest(&pool, "b", &ids[1..]).await;
        // One of its two albums is gone: the page doesn't list it, so there
        // is no answering it.
        suggest(&pool, "c", &[ids[0], 9999]).await;

        let s = steps(&pool, "lib1").await.unwrap();
        assert_eq!((s.tracks_left, s.fingerprinting, s.combines, s.combining, s.queued), (3, false, 2, false, false));
        assert_eq!(
            s.waiting_for.as_deref(),
            Some("fingerprinting finishes and the 2 suggestions are answered")
        );
        assert_eq!(
            ensure_ready(&pool, "lib1").await.unwrap_err(),
            "The matching pass can't be run until fingerprinting finishes and the 2 suggestions are answered."
        );

        // The tracks tried, whatever came of it.
        for h in ["h1", "h2", "h3"] {
            sqlx::query("INSERT INTO audio_fingerprint (audio_hash, status, version) VALUES (?, 'undecodable', ?)")
                .bind(h)
                .bind(crate::acoustid::FINGERPRINT_VERSION)
                .execute(&pool)
                .await
                .unwrap();
        }
        dismiss(&pool, "a").await;
        let s = steps(&pool, "lib1").await.unwrap();
        assert_eq!((s.tracks_left, s.combines), (0, 1));
        assert_eq!(s.waiting_for.as_deref(), Some("the suggestion is answered"));

        dismiss(&pool, "b").await;
        assert_eq!(steps(&pool, "lib1").await.unwrap().waiting_for, None);
        ensure_ready(&pool, "lib1").await.unwrap();

        // Whatever is done, a library that is offline has no pass.
        sqlx::query("INSERT INTO library_setting (library_id, key, value) VALUES ('lib1', 'online_metadata', 'off')")
            .execute(&pool)
            .await
            .unwrap();
        ensure_ready(&pool, "lib1").await.unwrap_err();

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_a_pass_waits_for_reads_as_a_sentence() {
        assert_eq!(waiting_for(false, 0, false), None);
        assert_eq!(waiting_for(false, 0, true).as_deref(), Some("the running combine is done"));
        // Combines still open say it already.
        assert_eq!(waiting_for(false, 3, true).as_deref(), Some("the 3 suggestions are answered"));
        assert_eq!(
            waiting_for(true, 0, true).as_deref(),
            Some("fingerprinting finishes and the running combine is done")
        );
    }

    #[tokio::test]
    async fn a_queued_pass_is_remembered_until_it_is_taken_off() {
        let (dir, pool) = names_library("pass-queue").await;
        assert!(!is_queued(&pool, "lib1").await.unwrap());
        set_queued(&pool, "lib1", true).await.unwrap();
        set_queued(&pool, "lib1", true).await.unwrap();
        assert!(steps(&pool, "lib1").await.unwrap().queued);
        set_queued(&pool, "lib1", false).await.unwrap();
        assert!(!steps(&pool, "lib1").await.unwrap().queued);
        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
