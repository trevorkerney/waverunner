//! Tag writing — pushing waverunner's RESOLVED values (user > MusicBrainz >
//! tags) down into the audio files, Picard-style. Never automatic: a
//! per-library opt-in (library_setting 'tag_writing' = "on"), an explicit
//! action per album / track / artist, and a preview of every per-file
//! change before a byte is touched.
//!
//! The fields are the registry's (tag_fields): every file-backed field a
//! track carries in the tag layer is written from its effective value, the
//! file's own frames named by the registry. App-only fields (release
//! membership, identity tokens) have no frame and are never written.
//!
//! The tiered store is what tells a waverunner write apart from an external
//! retag. Every written file is re-read, and what it NOW says is stored at
//! the tag tier without the retag invalidation (set_tag_tier_quiet), so the
//! next rescan finds file and tier equal and leaves the upper tiers alone.
//! An external editor leaves them unequal — that still fires the usual
//! per-field invalidation. Edits the file now carries are dropped only where
//! MusicBrainz doesn't disagree (drop_redundant_user_edits): mb outranks
//! tag, so an edit that differs from MB must survive or MB would paint over
//! the value that's now in the file.
//!
//! The album's own title (the card's — a rename, or MusicBrainz's group
//! title) goes to the DEFAULT release's files only, and only when a tier
//! above the tags disagrees with them (other releases keep their own —
//! that's what makes them releases); the release-group id likewise to every
//! release, the pinned release id to its own folder. Stacked ID3v2 files are
//! refused — editors and the reader see different blocks, and which one
//! lofty rewrites is untested.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use lofty::file::TaggedFileExt;
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, ItemValue, Tag, TagItem};
use serde::Serialize;
use sqlx::SqlitePool;
use tauri::State;

use crate::music::{ScannedAlbum, ScannedRelease, ScannedTrack};
use crate::tag_fields::{self, Shape};
use crate::AppState;

/// Whether the user has opted this library into tag writing. Absent = off:
/// touching files is the choice that has to be recorded.
pub(crate) async fn library_tag_writing(pool: &SqlitePool, library_id: &str) -> Result<bool, String> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT value FROM library_setting WHERE library_id = ? AND key = 'tag_writing'",
    )
    .bind(library_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.map(|(v,)| v == "on").unwrap_or(false))
}

// ---------------------------------------------------------------------------
// Plan shapes (what the dialog shows)
// ---------------------------------------------------------------------------

#[derive(Serialize, Clone)]
pub struct TagChange {
    pub field: String,
    pub label: String,
    /// What the file says now ("" = nothing).
    pub from: String,
    /// What it will say.
    pub to: String,
}

#[derive(Serialize)]
pub struct TagFilePlan {
    pub track_id: i64,
    pub file_name: String,
    /// Release folder leaf — groups the list for multi-release albums.
    pub folder: String,
    pub changes: Vec<TagChange>,
    /// Set = this file won't be written, and why.
    pub refused: Option<String>,
}

#[derive(Serialize)]
pub struct TagWritePlan {
    pub title: String,
    pub files: Vec<TagFilePlan>,
    pub notes: Vec<String>,
    pub writable: usize,
    pub unchanged: usize,
    pub refused: usize,
}

#[derive(Serialize, Default)]
pub struct TagWriteOutcome {
    pub written: usize,
    pub unchanged: usize,
    /// "file — reason"
    pub failed: Vec<String>,
    /// "file: field" — written, but the file reads back differently (the
    /// reader parses it another way). Stored as read back, edit kept.
    pub mismatched: Vec<String>,
    /// User edits that became redundant (the file now says the same and
    /// MusicBrainz doesn't disagree) and were dropped.
    pub edits_dropped: usize,
}

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Val {
    Text(Option<String>),
    List(Vec<String>),
}

impl Val {
    fn text(s: &str) -> Val {
        let s = s.trim();
        Val::Text(if s.is_empty() { None } else { Some(s.to_string()) })
    }
    fn opt(s: Option<&str>) -> Val {
        Val::text(s.unwrap_or_default())
    }
    /// From a field's stored form, by its registry shape.
    fn from_stored(key: &str, stored: &str) -> Val {
        match tag_fields::field(key).map(|d| d.shape) {
            Some(Shape::List) => Val::List(tag_fields::stored_to_list(stored)),
            _ => Val::text(stored),
        }
    }
    fn display(&self) -> String {
        match self {
            Val::Text(t) => t.clone().unwrap_or_default(),
            Val::List(l) => l.join("; "),
        }
    }
}

fn same(key: &str, a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Text(x), Val::Text(y)) => x == y,
        (Val::List(x), Val::List(y)) => {
            if key == "genres" {
                let norm = |v: &Vec<String>| {
                    let mut s: Vec<String> = v.iter().map(|g| g.trim().to_lowercase()).collect();
                    s.sort();
                    s.dedup();
                    s
                };
                norm(x) == norm(y)
            } else {
                x.len() == y.len()
                    && x.iter().zip(y).all(|(p, q)| p.trim().to_lowercase() == q.trim().to_lowercase())
            }
        }
        _ => false,
    }
}

/// The writer's two extra keys beside the registry: artist ids the scanner
/// doesn't carry on ScannedTrack.
const MB_ARTIST_KEY: &str = "mb_artist";
const MB_ALBUM_ARTIST_KEY: &str = "mb_album_artist";

fn label(key: &str) -> String {
    match key {
        MB_ARTIST_KEY => "MusicBrainz artist id".to_string(),
        MB_ALBUM_ARTIST_KEY => "MusicBrainz album artist id".to_string(),
        other => tag_fields::field(other).map(|d| d.label.to_string()).unwrap_or_else(|| "Field".to_string()),
    }
}

/// The two ids the scanner doesn't carry on ScannedTrack.
type ExtraIds = (Option<String>, Option<String>);

struct FileRead {
    track: ScannedTrack,
    extra: ExtraIds,
}

fn read_one(abs: &Path, rel: &str) -> Result<FileRead, String> {
    let track = crate::music::read_track_in_place(abs, rel)?;
    let extra = (|| {
        let tagged = Probe::open(abs).ok()?.read().ok()?;
        let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
        let grab = |k: &ItemKey| {
            tag.get_string(k).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
        };
        Some((grab(&ItemKey::MusicBrainzArtistId), grab(&ItemKey::MusicBrainzReleaseArtistId)))
    })()
    .unwrap_or((None, None));
    Ok(FileRead { track, extra })
}

/// What the file currently says for one of the writer's fields, from the
/// SPLIT-APPLIED read (directives and the ';' convention applied, exactly
/// as the scanner sees it).
fn current(key: &str, t: &ScannedTrack, extra: &ExtraIds) -> Val {
    match key {
        MB_ARTIST_KEY => Val::opt(extra.0.as_deref()),
        MB_ALBUM_ARTIST_KEY => Val::opt(extra.1.as_deref()),
        other => Val::from_stored(other, &tag_fields::get(t, other)),
    }
}

// ---------------------------------------------------------------------------
// Preparation: what to write, per file
// ---------------------------------------------------------------------------

struct ReleaseMeta {
    label: Option<String>,
    folder_rel: String,
    folder_abs: PathBuf,
    /// Pinned MusicBrainz release id, when the release has one.
    pin: Option<String>,
}

struct AlbumMeta {
    album_id: i64,
    folder_rel: String,
    folder_abs: PathBuf,
    releases: Vec<ReleaseMeta>,
    default_release: usize,
}

struct PreparedFile {
    track_id: i64,
    rel: String,
    abs: PathBuf,
    file_name: String,
    folder_leaf: String,
    release_idx: usize,
    intents: Vec<(&'static str, Val)>,
    changes: Vec<TagChange>,
    refused: Option<String>,
    /// false = read for the album's sake only, not to be written.
    listed: bool,
}

struct Job {
    /// None = loose tracks (no album-level fields, no album tier to sync).
    meta: Option<AlbumMeta>,
    /// Album-level fields are in play (album/artist scope; not a lone track).
    album_fields: bool,
    files: Vec<PreparedFile>,
    /// Raw reads (pre-split), by track id. Refreshed after each write.
    reads: HashMap<i64, ScannedTrack>,
    extras: HashMap<i64, ExtraIds>,
    notes: Vec<String>,
}

async fn library_of(pool: &SqlitePool, entity_id: i64) -> Result<String, String> {
    let row: Option<(String,)> = sqlx::query_as("SELECT library_id FROM media_entry WHERE id = ?")
        .bind(entity_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
    row.map(|(l,)| l).ok_or_else(|| "Not found".to_string())
}

/// Library bases (music and sounds), for resolving relative paths.
async fn library_bases(pool: &SqlitePool, library_id: &str) -> Result<Vec<PathBuf>, String> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT path FROM library_path WHERE library_id = ? AND kind IN ('music', 'sounds')
         ORDER BY sort_order, id",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows.into_iter().map(|(p,)| PathBuf::from(p)).collect())
}

fn resolve_in(bases: &[PathBuf], rel: &str) -> PathBuf {
    for b in bases {
        let abs = b.join(rel);
        if abs.exists() {
            return abs;
        }
    }
    bases.first().map(|b| b.join(rel)).unwrap_or_else(|| PathBuf::from(rel))
}

fn leaf(rel: &str) -> String {
    Path::new(rel)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| rel.to_string())
}

async fn mb_artist_of(pool: &SqlitePool, artist_id: Option<i64>) -> Result<Option<String>, String> {
    let Some(id) = artist_id else { return Ok(None) };
    Ok(crate::music_mb::mb_id(pool, id, crate::music_mb::MB_ARTIST).await?.map(|(v, _)| v))
}

struct Ctx {
    library_id: String,
    bases: Vec<PathBuf>,
    splits: crate::music::ArtistSplits,
}

async fn context(pool: &SqlitePool, library_id: &str) -> Result<Ctx, String> {
    Ok(Ctx {
        library_id: library_id.to_string(),
        bases: library_bases(pool, library_id).await?,
        splits: crate::music::load_artist_splits(pool, library_id).await?,
    })
}

/// Read a batch of files off the async runtime.
async fn read_batch(paths: Vec<(i64, PathBuf, String)>) -> Result<Vec<(i64, Result<FileRead, String>)>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        paths
            .into_iter()
            .map(|(id, abs, rel)| (id, read_one(&abs, &rel)))
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|e| e.to_string())
}

fn refusal(abs: &Path, read: &Result<FileRead, String>) -> Option<String> {
    match read {
        Err(e) => Some(format!("Unreadable: {e}")),
        Ok(r) if r.track.stacked_tags => Some(
            "Two stacked ID3v2 tags — editors and waverunner read different blocks. Rewrite the tag at the source first.".to_string(),
        ),
        Ok(_) => match std::fs::metadata(abs) {
            Ok(m) if m.permissions().readonly() => Some("File is read-only".to_string()),
            Err(e) => Some(format!("Unreadable: {e}")),
            _ => None,
        },
    }
}

/// Rebuild the scanner's album shape from the reads, then run the split
/// directives over it — the view every comparison and every tier sync uses.
fn assemble(meta: &AlbumMeta, files: &[PreparedFile], reads: &HashMap<i64, ScannedTrack>, splits: &crate::music::ArtistSplits) -> ScannedAlbum {
    let mut releases: Vec<ScannedRelease> = meta
        .releases
        .iter()
        .map(|r| ScannedRelease {
            label: r.label.clone(),
            folder_rel: r.folder_rel.clone(),
            folder_abs: r.folder_abs.clone(),
            tracks: Vec::new(),
            // Tag writing never touches cue sheets or the flag.
            cue_pre_emphasis: false,
        })
        .collect();
    for f in files {
        if let Some(t) = reads.get(&f.track_id) {
            releases[f.release_idx].tracks.push(t.clone());
        }
    }
    let album = ScannedAlbum {
        folder_rel: meta.folder_rel.clone(),
        folder_abs: meta.folder_abs.clone(),
        releases,
        default_release: meta.default_release,
        key: String::new(),
        cover_files: None,
    };
    let mut out = crate::music::apply_artist_splits(splits, vec![album], &mut []);
    out.pop().expect("one album in, one out")
}

fn tracks_by_rel(album: &ScannedAlbum) -> HashMap<String, &ScannedTrack> {
    album
        .releases
        .iter()
        .flat_map(|r| r.tracks.iter())
        .map(|t| (t.rel.clone(), t))
        .collect()
}

/// The album-level intents that apply to a file, given the album's resolved
/// values and where they're written.
#[derive(Default)]
struct AlbumIntents {
    default_only: Vec<(&'static str, Val)>,
    all: Vec<(&'static str, Val)>,
}

/// What the store holds about an album that its files can carry.
struct AlbumFacts {
    /// The title the library shows.
    title: String,
    /// The title its files gave it, as last scanned or written.
    tag_title: Option<String>,
    /// A tier above the tags names the album (an edit, a match).
    title_held: bool,
    group: Option<String>,
    /// Another album of the library is matched to the same group.
    group_shared: bool,
}

/// The album-level values that belong in its files. The title goes in when
/// a tier above the tags holds one, or the files say something else;
/// a missing tag tier = unknown = push, and the per-file diff decides.
fn album_values(a: &AlbumFacts) -> AlbumIntents {
    let mut out = AlbumIntents::default();
    if a.title_held || a.tag_title.as_deref() != Some(a.title.as_str()) {
        out.default_only.push(("album", Val::text(&a.title)));
    }
    if let (Some(group), false) = (&a.group, a.group_shared) {
        out.all.push(("mb_release_group_id", Val::text(group)));
    }
    out
}

/// Put a value among a file's intents. One value per field: an album-level
/// one takes the place of what the track itself said.
fn put(intents: &mut Vec<(&'static str, Val)>, key: &'static str, val: Val) {
    match intents.iter_mut().find(|(k, _)| *k == key) {
        Some(slot) => slot.1 = val,
        None => intents.push((key, val)),
    }
}

/// The album's share of one file's intents.
fn put_album_values(
    intents: &mut Vec<(&'static str, Val)>,
    album: &AlbumIntents,
    in_default_release: bool,
    pin: Option<&str>,
) {
    if in_default_release {
        for (k, v) in &album.default_only {
            put(intents, k, v.clone());
        }
    }
    for (k, v) in &album.all {
        put(intents, k, v.clone());
    }
    if let Some(pin) = pin {
        put(intents, "mb_release_id", Val::text(pin));
    }
}

async fn album_intents(pool: &SqlitePool, ctx: &Ctx, album_id: i64, notes: &mut Vec<String>) -> Result<AlbumIntents, String> {
    let (title,): (String,) = sqlx::query_as("SELECT title FROM album WHERE id = ?")
        .bind(album_id)
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())?;
    let first_artist: Option<i64> = sqlx::query_scalar::<_, Option<i64>>(
        "SELECT artist_id FROM album_artist_credit WHERE album_id = ? ORDER BY position LIMIT 1",
    )
    .bind(album_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?
    .flatten();

    let tiers = crate::music_edit::all_tiers(pool, album_id).await?;
    let titles = tiers.get("title").cloned().unwrap_or_default();
    let held = |v: &Option<String>| v.as_deref().is_some_and(|s| !s.is_empty());
    let mut facts = AlbumFacts {
        title,
        tag_title: titles.0.clone(),
        title_held: held(&titles.1) || held(&titles.2) || held(&titles.3),
        group: None,
        group_shared: false,
    };
    if tiers.get("album_type").is_some_and(|t| crate::music_edit::person_value(t).is_some()) {
        notes.push("Album type has no tag — it stays in waverunner.".to_string());
    }

    // Ids: written whenever waverunner holds one, never removed.
    if let Some((group, _)) = crate::music_mb::mb_id(pool, album_id, crate::music_mb::MB_RELEASE_GROUP).await? {
        let (shared,): (i64,) = sqlx::query_as(
            "SELECT COUNT(DISTINCT fo.entity_id) FROM field_override fo
             JOIN media_entry me ON me.id = fo.entity_id
             JOIN album al ON al.id = fo.entity_id
             WHERE me.library_id = ? AND fo.field = 'mb_release_group_id' AND fo.value = ?
               AND fo.tier IN ('user', 'mb') AND fo.entity_id <> ?",
        )
        .bind(&ctx.library_id)
        .bind(&group)
        .bind(album_id)
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())?;
        if shared > 0 {
            notes.push(
                "Release-group id not written: another album in this library is matched to the same group, and a rescan folds albums whose files share one.".to_string(),
            );
        }
        facts.group = Some(group);
        facts.group_shared = shared > 0;
    }
    let mut out = album_values(&facts);
    if let Some(id) = mb_artist_of(pool, first_artist).await? {
        out.all.push((MB_ALBUM_ARTIST_KEY, Val::text(&id)));
    }
    Ok(out)
}

/// A track's own values as its file should carry them: every file-backed
/// registry field's effective value (user > mb > tag, from the stored
/// tiers). `credits` = the names it credits, in order, AS CREDITED: renaming
/// an artist changes their page, not what their records say.
fn track_values(
    tiers: &HashMap<String, crate::music_edit::Tiers>,
    credits: Vec<String>,
) -> Vec<(&'static str, Val)> {
    let mut out: Vec<(&'static str, Val)> = Vec::new();
    for def in tag_fields::FIELDS {
        if def.app_only || matches!(def.key, "mb_release_group_id" | "mb_release_id") {
            continue; // the album-level intents carry the ids with their guards
        }
        let t = tiers.get(def.key).cloned().unwrap_or_default();
        // A field no tier says anything about is left alone — only an
        // explicit value (even an explicit "") is an intent.
        if t.0.is_none() && t.1.is_none() && t.2.is_none() && t.3.is_none() {
            continue;
        }
        let eff = crate::music_edit::effective(&t);
        out.push((def.key, Val::from_stored(def.key, &eff)));
    }
    if let Some(slot) = out.iter_mut().find(|(k, _)| *k == "credits") {
        slot.1 = Val::List(credits);
    } else if !credits.is_empty() {
        out.push(("credits", Val::List(credits)));
    }
    out
}

/// One track's intents: its values, plus its artist's id.
async fn track_intents(pool: &SqlitePool, track_id: i64) -> Result<Vec<(&'static str, Val)>, String> {
    let tiers = crate::music_edit::all_tiers(pool, track_id).await?;
    let credit_rows: Vec<(String, Option<i64>)> = sqlx::query_as(
        "SELECT name, artist_id FROM track_credit WHERE track_id = ? ORDER BY position",
    )
    .bind(track_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let first_artist = credit_rows.first().and_then(|(_, id)| *id);
    let mut out = track_values(&tiers, credit_rows.into_iter().map(|(name, _)| name).collect());
    if let Some(id) = mb_artist_of(pool, first_artist).await? {
        out.push((MB_ARTIST_KEY, Val::text(&id)));
    }
    Ok(out)
}

fn diff(intents: &[(&'static str, Val)], t: &ScannedTrack, extra: &ExtraIds) -> Vec<TagChange> {
    intents
        .iter()
        .filter_map(|(key, to)| {
            let from = current(key, t, extra);
            (!same(key, &from, to)).then(|| TagChange {
                field: key.to_string(),
                label: label(key),
                from: from.display(),
                to: to.display(),
            })
        })
        .collect()
}

/// Which of an album's files a write is for.
#[derive(Clone, Copy)]
enum Pick<'a> {
    All,
    /// One track on its own: the album-level values stay out of it.
    Track(i64),
    /// These tracks, album-level values included. The album's other files
    /// are read too (its own tag tier is a vote over all of them) but not
    /// written.
    Listed(&'a HashSet<i64>),
}

async fn prepare_album(pool: &SqlitePool, ctx: &Ctx, album_id: i64, pick: Pick<'_>) -> Result<Job, String> {
    let mut notes = Vec::new();
    let (folder_rel,): (String,) = sqlx::query_as("SELECT folder_path FROM album WHERE id = ?")
        .bind(album_id)
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())?;
    let release_rows: Vec<(i64, Option<String>, String, i64)> = sqlx::query_as(
        "SELECT id, label, folder_path, is_default FROM album_release WHERE album_id = ?
         ORDER BY is_default DESC, id",
    )
    .bind(album_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    if release_rows.is_empty() {
        return Err("Album has no releases".to_string());
    }
    let pins: HashMap<String, String> = sqlx::query_as::<_, (String, String)>(
        "SELECT folder_path, mb_release_id FROM release_match WHERE album_id = ? AND mb_release_id <> ''",
    )
    .bind(album_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?
    .into_iter()
    .collect();
    let default_release = release_rows.iter().position(|r| r.3 != 0).unwrap_or(0);
    let meta = AlbumMeta {
        album_id,
        folder_abs: resolve_in(&ctx.bases, &folder_rel),
        folder_rel,
        releases: release_rows
            .iter()
            .map(|(_, label, folder, _)| ReleaseMeta {
                label: label.clone(),
                folder_abs: resolve_in(&ctx.bases, folder),
                pin: pins.get(folder).cloned(),
                folder_rel: folder.clone(),
            })
            .collect(),
        default_release,
    };

    // Files, in list order, with the release each belongs to.
    let mut track_rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT t.id, t.file_path, tr.release_id FROM track t
         JOIN track_release tr ON tr.track_id = t.id
         JOIN media_entry me ON me.id = t.id
         WHERE me.parent_id = ? ORDER BY t.sort_order, t.id",
    )
    .bind(album_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    if let Pick::Track(tid) = pick {
        track_rows.retain(|(id, _, _)| *id == tid);
        if track_rows.is_empty() {
            return Err("Track not found".to_string());
        }
    }
    let release_idx_of: HashMap<i64, usize> =
        release_rows.iter().enumerate().map(|(i, r)| (r.0, i)).collect();

    let paths: Vec<(i64, PathBuf, String)> = track_rows
        .iter()
        .map(|(id, rel, _)| (*id, resolve_in(&ctx.bases, rel), rel.clone()))
        .collect();
    let reads = read_batch(paths.clone()).await?;

    let mut files = Vec::new();
    let mut raw: HashMap<i64, ScannedTrack> = HashMap::new();
    let mut extras: HashMap<i64, ExtraIds> = HashMap::new();
    for ((id, rel, release_id), (_, read)) in track_rows.iter().zip(reads) {
        let abs = resolve_in(&ctx.bases, rel);
        let refused = refusal(&abs, &read);
        if let Ok(r) = read {
            raw.insert(*id, r.track);
            extras.insert(*id, r.extra);
        }
        let release_idx = release_idx_of.get(release_id).copied().unwrap_or(0);
        files.push(PreparedFile {
            track_id: *id,
            file_name: leaf(rel),
            folder_leaf: leaf(&meta.releases[release_idx].folder_rel),
            rel: rel.clone(),
            abs,
            release_idx,
            intents: Vec::new(),
            changes: Vec::new(),
            refused,
            listed: match pick {
                Pick::Listed(ids) => ids.contains(id),
                _ => true,
            },
        });
    }

    let album_fields = !matches!(pick, Pick::Track(_));
    let album = assemble(&meta, &files, &raw, &ctx.splits);
    let by_rel = tracks_by_rel(&album);
    let album_int = if album_fields {
        Some(album_intents(pool, ctx, album_id, &mut notes).await?)
    } else {
        None
    };

    for f in files.iter_mut() {
        let mut intents = track_intents(pool, f.track_id).await?;
        if let Some(ai) = &album_int {
            let pin = meta.releases[f.release_idx].pin.as_deref();
            put_album_values(&mut intents, ai, f.release_idx == meta.default_release, pin);
        }
        if let (Some(t), Some(extra)) = (by_rel.get(&f.rel), extras.get(&f.track_id)) {
            f.changes = diff(&intents, t, extra);
        }
        f.intents = intents;
    }

    Ok(Job {
        meta: Some(meta),
        album_fields,
        files,
        reads: raw,
        extras,
        notes,
    })
}

async fn prepare_loose(pool: &SqlitePool, ctx: &Ctx, track_ids: &[i64]) -> Result<Job, String> {
    let mut rows: Vec<(i64, String)> = Vec::new();
    for id in track_ids {
        let (rel,): (String,) = sqlx::query_as("SELECT file_path FROM track WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .map_err(|e| e.to_string())?;
        rows.push((*id, rel));
    }
    let paths: Vec<(i64, PathBuf, String)> = rows
        .iter()
        .map(|(id, rel)| (*id, resolve_in(&ctx.bases, rel), rel.clone()))
        .collect();
    let reads = read_batch(paths).await?;
    let mut files = Vec::new();
    let mut raw = HashMap::new();
    let mut extras = HashMap::new();
    for ((id, rel), (_, read)) in rows.iter().zip(reads) {
        let abs = resolve_in(&ctx.bases, rel);
        let refused = refusal(&abs, &read);
        if let Ok(r) = read {
            raw.insert(*id, r.track);
            extras.insert(*id, r.extra);
        }
        files.push(PreparedFile {
            track_id: *id,
            file_name: leaf(rel),
            folder_leaf: Path::new(rel)
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            rel: rel.clone(),
            abs,
            release_idx: 0,
            intents: Vec::new(),
            changes: Vec::new(),
            refused,
            listed: true,
        });
    }
    // Split-apply the loose reads the way the scanner does.
    let mut loose: Vec<ScannedTrack> = files.iter().filter_map(|f| raw.get(&f.track_id).cloned()).collect();
    crate::music::apply_artist_splits(&ctx.splits, Vec::new(), &mut loose);
    let by_rel: HashMap<String, ScannedTrack> = loose.into_iter().map(|t| (t.rel.clone(), t)).collect();
    for f in files.iter_mut() {
        let intents = track_intents(pool, f.track_id).await?;
        if let (Some(t), Some(extra)) = (by_rel.get(&f.rel), extras.get(&f.track_id)) {
            f.changes = diff(&intents, t, extra);
        }
        f.intents = intents;
    }
    Ok(Job {
        meta: None,
        album_fields: false,
        files,
        reads: raw,
        extras,
        notes: Vec::new(),
    })
}

async fn is_loose_container(pool: &SqlitePool, album_id: i64) -> Result<bool, String> {
    let row: Option<(i64,)> = sqlx::query_as("SELECT 1 FROM loose_album WHERE album_id = ?")
        .bind(album_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(row.is_some())
}

/// Resolve a scope to its jobs.
async fn prepare(pool: &SqlitePool, scope: &str, id: i64) -> Result<(String, Vec<Job>, Vec<String>), String> {
    let library_id = library_of(pool, id).await?;
    if !library_tag_writing(pool, &library_id).await? {
        return Err("Tag writing is off for this library — turn it on in the library's settings.".to_string());
    }
    let ctx = context(pool, &library_id).await?;
    let notes = Vec::new();
    match scope {
        "album" => {
            let (title,): (String,) = sqlx::query_as("SELECT title FROM album WHERE id = ?")
                .bind(id)
                .fetch_one(pool)
                .await
                .map_err(|e| e.to_string())?;
            Ok((title, vec![prepare_album(pool, &ctx, id, Pick::All).await?], notes))
        }
        "track" => {
            let (title, parent): (String, Option<i64>) = sqlx::query_as(
                "SELECT t.title, me.parent_id FROM track t JOIN media_entry me ON me.id = t.id WHERE t.id = ?",
            )
            .bind(id)
            .fetch_one(pool)
            .await
            .map_err(|e| e.to_string())?;
            let parent = parent.ok_or_else(|| "Track has no container".to_string())?;
            let job = if is_loose_container(pool, parent).await? {
                prepare_loose(pool, &ctx, &[id]).await?
            } else {
                prepare_album(pool, &ctx, parent, Pick::Track(id)).await?
            };
            let title = if title.is_empty() { job.files.first().map(|f| f.file_name.clone()).unwrap_or_default() } else { title };
            Ok((title, vec![job], notes))
        }
        "artist" => {
            let (title,): (String,) = sqlx::query_as("SELECT title FROM artist WHERE id = ?")
                .bind(id)
                .fetch_one(pool)
                .await
                .map_err(|e| e.to_string())?;
            let album_ids: Vec<(i64, String)> = sqlx::query_as(
                "SELECT DISTINCT a.id, a.title FROM album_artist_credit aac
                 JOIN album a ON a.id = aac.album_id
                 JOIN media_entry me ON me.id = a.id
                 WHERE aac.artist_id = ? AND me.library_id = ?
                   AND NOT EXISTS (SELECT 1 FROM loose_album la WHERE la.album_id = a.id)
                 ORDER BY a.sort_title, a.id",
            )
            .bind(id)
            .bind(&library_id)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
            let mut jobs = Vec::new();
            for (album_id, _album_title) in album_ids {
                jobs.push(prepare_album(pool, &ctx, album_id, Pick::All).await?);
            }
            let loose: Vec<i64> = sqlx::query_as::<_, (i64,)>(
                "SELECT t.id FROM track t
                 JOIN media_entry me ON me.id = t.id
                 JOIN loose_album la ON la.album_id = me.parent_id
                 JOIN media_entry pm ON pm.id = la.album_id
                 WHERE pm.parent_id = ? ORDER BY t.sort_order, t.id",
            )
            .bind(id)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|(t,)| t)
            .collect();
            if !loose.is_empty() {
                jobs.push(prepare_loose(pool, &ctx, &loose).await?);
            }
            Ok((title, jobs, notes))
        }
        other => Err(format!("Unknown scope {other}")),
    }
}

fn plan_of(title: String, jobs: &[Job], mut notes: Vec<String>) -> TagWritePlan {
    let mut files = Vec::new();
    let (mut writable, mut unchanged, mut refused) = (0, 0, 0);
    for job in jobs {
        notes.extend(job.notes.iter().cloned());
        for f in &job.files {
            if f.refused.is_some() {
                refused += 1;
            } else if f.changes.is_empty() {
                unchanged += 1;
            } else {
                writable += 1;
            }
            files.push(TagFilePlan {
                track_id: f.track_id,
                file_name: f.file_name.clone(),
                folder: f.folder_leaf.clone(),
                changes: f.changes.clone(),
                refused: f.refused.clone(),
            });
        }
    }
    notes.dedup();
    TagWritePlan { title, files, notes, writable, unchanged, refused }
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

fn apply_intents(tag: &mut Tag, intents: &[(&'static str, Val)]) {
    for (key, val) in intents {
        match (*key, val) {
            ("title", Val::Text(t)) => match t {
                Some(s) => tag.set_title(s.clone()),
                None => tag.remove_key(&ItemKey::TrackTitle),
            },
            ("album", Val::Text(t)) => match t {
                Some(s) => tag.set_album(s.clone()),
                None => tag.remove_key(&ItemKey::AlbumTitle),
            },
            ("track_number", Val::Text(t)) => match t.as_deref().and_then(|s| s.parse::<u32>().ok()) {
                Some(n) => tag.set_track(n),
                None => tag.remove_key(&ItemKey::TrackNumber),
            },
            ("disc_number", Val::Text(t)) => match t.as_deref().and_then(|s| s.parse::<u32>().ok()) {
                Some(n) => tag.set_disk(n),
                None => tag.remove_key(&ItemKey::DiscNumber),
            },
            // Display string in the ';' multi-value convention the reader
            // splits on, plus the per-artist ARTISTS frames Picard writes.
            ("credits", Val::List(names)) => {
                tag.remove_key(&ItemKey::TrackArtists);
                if names.is_empty() {
                    tag.remove_key(&ItemKey::TrackArtist);
                } else {
                    tag.set_artist(names.join("; "));
                    for n in names {
                        tag.push(TagItem::new(ItemKey::TrackArtists, ItemValue::Text(n.clone())));
                    }
                }
            }
            (MB_ARTIST_KEY, Val::Text(t)) => write_text(tag, ItemKey::MusicBrainzArtistId, t.as_deref()),
            (MB_ALBUM_ARTIST_KEY, Val::Text(t)) => {
                write_text(tag, ItemKey::MusicBrainzReleaseArtistId, t.as_deref())
            }
            (k, v) => {
                let Some(def) = tag_fields::field(k) else { continue };
                match (&def.write, v) {
                    (tag_fields::Write::Text(ik), Val::Text(t)) => write_text(tag, ik.clone(), t.as_deref()),
                    (tag_fields::Write::Int(ik), Val::Text(t)) => write_text(tag, ik.clone(), t.as_deref()),
                    (tag_fields::Write::List(ik), Val::List(items)) => {
                        tag.remove_key(ik);
                        if !items.is_empty() {
                            tag.insert_text(ik.clone(), items.join("; "));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn write_text(tag: &mut Tag, key: ItemKey, value: Option<&str>) {
    match value {
        // Unchecked: the checked insert refuses the recording id for ID3
        // tags (it has a frame of its own there, not in lofty's key table),
        // and the value would quietly never reach an MP3.
        Some(s) => tag.insert_unchecked(TagItem::new(key, ItemValue::Text(s.to_string()))),
        None => tag.remove_key(&key),
    }
}

fn write_file(abs: &Path, intents: &[(&'static str, Val)]) -> Result<(), String> {
    crate::tag_file::edit_tags(abs, |tag| apply_intents(tag, intents))
}

/// Store what the file now says at the track's tag tier (no invalidation),
/// drop edits it made redundant, and mirror the tag-side recording id.
async fn sync_track_tier(pool: &SqlitePool, track_id: i64, t: &ScannedTrack) -> Result<usize, String> {
    crate::music_edit::set_tag_tier_quiet(pool, track_id, &t.tag_tier).await?;
    let keys: Vec<&str> = tag_fields::tag_keys().collect();
    let dropped = crate::music_edit::drop_redundant_user_edits(pool, track_id, &keys).await?;
    sqlx::query("UPDATE track_meta SET mb_recording_id = ? WHERE track_id = ?")
        .bind(&t.mb_recording_id)
        .bind(track_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(dropped.len())
}

/// An album whose files now disagree about its title: some were written, the
/// rest weren't (not listed, in use, another release). The scan files by that
/// title and would split them up, so the ones that shared the old title get
/// the new one as an edit. The library shows it already; the files that
/// don't have it stay listed as behind.
async fn keep_together(
    pool: &SqlitePool,
    job: &Job,
    written: &HashSet<i64>,
    went_by: &HashMap<i64, String>,
) -> Result<(), String> {
    let mut renamed: HashMap<String, String> = HashMap::new();
    for f in job.files.iter().filter(|f| written.contains(&f.track_id)) {
        let to = f.intents.iter().find_map(|(k, v)| match v {
            Val::Text(Some(to)) if *k == "album" => Some(to.clone()),
            _ => None,
        });
        if let (Some(to), Some(old)) = (to, went_by.get(&f.track_id)) {
            if !old.is_empty() && old.to_lowercase() != to.to_lowercase() {
                renamed.insert(old.to_lowercase(), to);
            }
        }
    }
    for f in job.files.iter().filter(|f| !written.contains(&f.track_id)) {
        let Some(to) = went_by.get(&f.track_id).and_then(|old| renamed.get(&old.to_lowercase())) else { continue };
        let tier = crate::music_edit::edit_tier(pool, f.track_id, "album").await?;
        crate::music_edit::delete_override(pool, f.track_id, "album").await?;
        crate::music_mb::set_mb_id(pool, f.track_id, "album", to, tier).await?;
    }
    Ok(())
}

/// Write one job's files, then bring the store in step with them. `watch` =
/// the background job this is part of (its handle, the files done before
/// this one, the total): it is told of each file, and a cancel stops
/// between files — what was written by then is still recorded.
async fn execute(
    pool: &SqlitePool,
    ctx: &Ctx,
    job: &mut Job,
    out: &mut TagWriteOutcome,
    watch: Option<(&crate::jobs::JobHandle, usize, usize)>,
) -> Result<(), String> {
    // The album title each file goes by now, for keep_together.
    let mut went_by: HashMap<i64, String> = HashMap::new();
    if job.meta.is_some() && job.files.iter().any(|f| f.listed && f.changes.iter().any(|c| c.field == "album")) {
        for f in &job.files {
            let tiers = crate::music_edit::all_tiers(pool, f.track_id).await?;
            if let Some(t) = tiers.get("album") {
                went_by.insert(f.track_id, crate::music_edit::effective(t));
            }
        }
    }
    let mut written: HashSet<i64> = HashSet::new();
    let mut seen = 0usize;
    for f in job.files.iter_mut() {
        if !f.listed {
            continue;
        }
        if let Some((handle, before, total)) = watch {
            if handle.cancelled() {
                break;
            }
            handle.progress(before + seen, total, Some(f.file_name.clone()));
        }
        seen += 1;
        if f.refused.is_some() {
            continue;
        }
        if f.changes.is_empty() {
            out.unchanged += 1;
            continue;
        }
        let abs = f.abs.clone();
        let rel = f.rel.clone();
        // Only what the preview listed: a field that already matches keeps
        // the file's own way of putting it ("A & B" with both artists named).
        let intents: Vec<(&'static str, Val)> = f
            .intents
            .iter()
            .filter(|(key, _)| f.changes.iter().any(|c| c.field == *key))
            .cloned()
            .collect();
        let res = tauri::async_runtime::spawn_blocking(move || {
            write_file(&abs, &intents)?;
            read_one(&abs, &rel)
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        match res {
            Ok(read) => {
                job.reads.insert(f.track_id, read.track);
                job.extras.insert(f.track_id, read.extra);
                written.insert(f.track_id);
                out.written += 1;
            }
            Err(e) => out.failed.push(format!("{} — {e}", f.file_name)),
        }
    }
    if written.is_empty() {
        return Ok(());
    }

    // What the files say now, through the scanner's eyes.
    let by_rel: HashMap<String, ScannedTrack> = match &job.meta {
        Some(meta) => {
            let album = assemble(meta, &job.files, &job.reads, &ctx.splits);
            tracks_by_rel(&album).into_iter().map(|(k, v)| (k, v.clone())).collect()
        }
        None => {
            let mut loose: Vec<ScannedTrack> = job.files.iter().filter_map(|f| job.reads.get(&f.track_id).cloned()).collect();
            crate::music::apply_artist_splits(&ctx.splits, Vec::new(), &mut loose);
            loose.into_iter().map(|t| (t.rel.clone(), t)).collect()
        }
    };
    for f in &job.files {
        if !written.contains(&f.track_id) {
            continue;
        }
        let Some(t) = by_rel.get(&f.rel) else { continue };
        // Read-back check: a field the reader parses differently from what
        // was written is reported; the stored tag tier is the read-back.
        if let Some(extra) = job.extras.get(&f.track_id) {
            for (key, to) in &f.intents {
                if !same(key, &current(key, t, extra), to) {
                    out.mismatched.push(format!("{}: {}", f.file_name, label(key)));
                }
            }
        }
        out.edits_dropped += sync_track_tier(pool, f.track_id, t).await?;
    }
    keep_together(pool, job, &written, &went_by).await?;

    if let (Some(meta), true) = (&job.meta, job.album_fields) {
        // Album tier only from a complete picture: an unread file would
        // skew the majority votes the derivation makes.
        let complete = job.files.iter().all(|f| job.reads.contains_key(&f.track_id));
        if complete {
            // Derived the way the next scan will: from the files with the
            // tiers above them put on. With a file left out (refused, or
            // not listed) the bare tags would say something else, and that
            // scan would read the difference as a retag and drop the match.
            let mut seen = job.reads.clone();
            for (id, t) in seen.iter_mut() {
                let mut layer = tag_fields::PathLayer { track_id: *id, ..Default::default() };
                for (field, (tag, mb, user, prematch)) in crate::music_edit::all_tiers(pool, *id).await? {
                    if let Some(v) = tag {
                        layer.tag.insert(field.clone(), v);
                    }
                    if let Some(v) = mb {
                        layer.mb.insert(field.clone(), v);
                    }
                    if let Some(v) = user {
                        layer.user.insert(field.clone(), v);
                    }
                    if let Some(v) = prematch {
                        layer.prematch.insert(field, v);
                    }
                }
                tag_fields::overlay(t, &layer);
            }
            let album = assemble(meta, &job.files, &seen, &ctx.splits);
            let values = crate::music::album_tag_values(&album)?;
            crate::music_edit::set_tag_tier_quiet(pool, meta.album_id, &values).await?;
            // The album's edits go only once every file has them: the vote
            // can already say the new title while some files don't, and the
            // edit is what still marks those as behind.
            let all_in = job.files.iter().all(|f| written.contains(&f.track_id) || (f.refused.is_none() && f.changes.is_empty()));
            if all_in {
                out.edits_dropped += crate::music_edit::drop_redundant_user_edits(pool, meta.album_id, crate::music_edit::album_fields())
                    .await?
                    .len();
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The whole library: what isn't in the files yet, and writing a list of it
// ---------------------------------------------------------------------------

/// One track whose file doesn't carry what the library shows.
struct Unwritten {
    track_id: i64,
    rel: String,
    /// The release folder's leaf (a loose track's own folder).
    folder: String,
    changes: Vec<TagChange>,
}

/// Every track of a library whose file is behind the library, worked out
/// from the STORED tag tier — what the files said when last scanned or
/// written — by the same rules a write goes by (track_values,
/// album_values). No file is opened, so the Sources page can ask on every
/// visit. The two artist ids are the one thing it can't see: no tier says
/// whether a file has them, so they go in with whatever else is written.
async fn unwritten(pool: &SqlitePool, ctx: &Ctx) -> Result<Vec<Unwritten>, String> {
    let lib = &ctx.library_id;
    type TrackRow = (i64, String, i64, Option<String>, Option<i64>, i64);
    let tracks: Vec<TrackRow> = sqlx::query_as(
        "SELECT t.id, t.file_path, me.parent_id, ar.folder_path, ar.is_default,
                EXISTS (SELECT 1 FROM loose_album la WHERE la.album_id = me.parent_id)
         FROM track t
         JOIN media_entry me ON me.id = t.id
         LEFT JOIN track_release tr ON tr.track_id = t.id
         LEFT JOIN album_release ar ON ar.id = tr.release_id
         WHERE me.library_id = ? AND me.parent_id IS NOT NULL
         ORDER BY t.file_path",
    )
    .bind(lib)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;

    // The upper tiers, and the tag tier of the fields they cover plus the
    // ones an album or a credit can change without any tier of the
    // track's own. A field left out here has only its tag, which is what
    // the file says already.
    let tier_rows: Vec<(i64, String, String, Option<String>)> = sqlx::query_as(
        "SELECT f.entity_id, f.field, f.tier, f.value
         FROM field_override f
         JOIN track t ON t.id = f.entity_id
         JOIN media_entry me ON me.id = t.id
         WHERE me.library_id = ?
           AND (f.tier IN ('user', 'mb', 'prematch')
                OR (f.tier = 'tag'
                    AND (f.field IN ('credits', 'album_artists', 'album', 'mb_release_id', 'mb_release_group_id')
                         OR EXISTS (SELECT 1 FROM field_override u
                                    WHERE u.entity_id = f.entity_id AND u.field = f.field
                                      AND u.tier IN ('user', 'mb', 'prematch')))))",
    )
    .bind(lib)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut tiers: HashMap<i64, HashMap<String, crate::music_edit::Tiers>> = HashMap::new();
    for (id, field, tier, value) in tier_rows {
        let slot = tiers.entry(id).or_default().entry(field).or_default();
        let v = Some(value.unwrap_or_default());
        match tier.as_str() {
            "tag" => slot.0 = v,
            "mb" => slot.1 = v,
            "user" => slot.2 = v,
            "prematch" => slot.3 = v,
            _ => {}
        }
    }

    let credit_rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT c.track_id, c.name FROM track_credit c
         JOIN media_entry me ON me.id = c.track_id
         WHERE me.library_id = ? ORDER BY c.track_id, c.position",
    )
    .bind(lib)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut credits: HashMap<i64, Vec<String>> = HashMap::new();
    for (id, name) in credit_rows {
        credits.entry(id).or_default().push(name);
    }

    // Albums: the title and the group, as album_intents reads them.
    let titles: Vec<(i64, String)> = sqlx::query_as(
        "SELECT al.id, al.title FROM album al JOIN media_entry me ON me.id = al.id
         WHERE me.library_id = ?",
    )
    .bind(lib)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let album_tiers: Vec<(i64, String, String, String)> = sqlx::query_as(
        "SELECT f.entity_id, f.field, f.tier, f.value FROM field_override f
         JOIN album al ON al.id = f.entity_id
         JOIN media_entry me ON me.id = al.id
         WHERE me.library_id = ? AND f.value IS NOT NULL AND f.value <> ''
           AND f.field IN ('title', 'mb_release_group_id')
         ORDER BY CASE f.tier WHEN 'user' THEN 0 WHEN 'mb' THEN 1 ELSE 2 END",
    )
    .bind(lib)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut albums: HashMap<i64, AlbumFacts> = titles
        .into_iter()
        .map(|(id, title)| {
            (id, AlbumFacts { title, tag_title: None, title_held: false, group: None, group_shared: false })
        })
        .collect();
    let mut in_group: HashMap<String, HashSet<i64>> = HashMap::new();
    for (id, field, tier, value) in album_tiers {
        let Some(a) = albums.get_mut(&id) else { continue };
        if field == "title" {
            if tier == "tag" {
                a.tag_title = Some(value);
            } else {
                a.title_held = true;
            }
        } else {
            if tier == "user" || tier == "mb" {
                in_group.entry(value.clone()).or_default().insert(id);
            }
            a.group.get_or_insert(value); // strongest tier first
        }
    }
    for (id, a) in albums.iter_mut() {
        a.group_shared = a
            .group
            .as_ref()
            .and_then(|g| in_group.get(g))
            .is_some_and(|ids| ids.iter().any(|other| other != id));
    }
    let album_vals: HashMap<i64, AlbumIntents> = albums.iter().map(|(id, a)| (*id, album_values(a))).collect();
    let pins: HashMap<(i64, String), String> = sqlx::query_as::<_, (i64, String, String)>(
        "SELECT rm.album_id, rm.folder_path, rm.mb_release_id FROM release_match rm
         JOIN media_entry me ON me.id = rm.album_id
         WHERE me.library_id = ? AND rm.mb_release_id <> ''",
    )
    .bind(lib)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?
    .into_iter()
    .map(|(id, folder, pin)| ((id, folder), pin))
    .collect();

    let mut out = Vec::new();
    for (id, rel, album_id, release_folder, is_default, loose) in tracks {
        // Never scanned into the layer (a library from before it): nothing
        // is known about the file, so nothing can be said to be missing.
        let Some(t) = tiers.get(&id) else { continue };
        let mut intents = track_values(t, credits.remove(&id).unwrap_or_default());
        if loose == 0 {
            if let Some(vals) = album_vals.get(&album_id) {
                let pin = release_folder.as_ref().and_then(|f| pins.get(&(album_id, f.clone())));
                put_album_values(&mut intents, vals, is_default == Some(1), pin.map(|s| s.as_str()));
            }
        }
        // The file as last seen, through the reader's own eyes: the stored
        // tags on an empty track, artist splits applied.
        let mut file = ScannedTrack { rel: rel.clone(), disc_number: 1, ..Default::default() };
        for (field, v) in t {
            if let Some(stored) = &v.0 {
                tag_fields::set(&mut file, field, stored);
            }
        }
        crate::music::apply_artist_splits(&ctx.splits, Vec::new(), std::slice::from_mut(&mut file));
        let changes = diff(&intents, &file, &(None, None));
        if changes.is_empty() {
            continue;
        }
        let folder = match release_folder.filter(|f| loose == 0 && !f.is_empty()) {
            Some(f) => leaf(&f),
            None => Path::new(&rel)
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
        };
        out.push(Unwritten { track_id: id, rel, folder, changes });
    }
    Ok(out)
}

/// The fields each track's file is behind on: track id → field keys. The
/// Sources page's "Not in the files yet". Asked whether or not the library
/// allows writing — knowing is free, only writing is the opt-in. A server
/// library has no files here.
#[tauri::command]
pub async fn get_unwritten_fields(
    state: State<'_, AppState>,
    library_id: String,
) -> Result<HashMap<i64, Vec<String>>, String> {
    let pool = &state.app_db;
    if crate::remote::is_remote(pool, &library_id).await {
        return Ok(HashMap::new());
    }
    let ctx = context(pool, &library_id).await?;
    Ok(unwritten(pool, &ctx)
        .await?
        .into_iter()
        .map(|u| (u.track_id, u.changes.into_iter().map(|c| c.field).collect()))
        .collect())
}

/// Preview of a listed write: the changes as of the last scan. Opening
/// thousands of files to show a list isn't worth the wait; the write opens
/// each one anyway, and leaves alone any that changed since (see run_listed).
#[tauri::command]
pub async fn get_listed_write_plan(
    state: State<'_, AppState>,
    library_id: String,
    track_ids: Vec<i64>,
) -> Result<TagWritePlan, String> {
    let pool = &state.app_db;
    if !library_tag_writing(pool, &library_id).await? {
        return Err("Tag writing is off for this library — turn it on in the library's settings.".to_string());
    }
    let ctx = context(pool, &library_id).await?;
    let listed: HashSet<i64> = track_ids.into_iter().collect();
    let files: Vec<TagFilePlan> = unwritten(pool, &ctx)
        .await?
        .into_iter()
        .filter(|u| listed.contains(&u.track_id))
        .map(|u| TagFilePlan {
            track_id: u.track_id,
            file_name: leaf(&u.rel),
            folder: u.folder,
            changes: u.changes,
            refused: None,
        })
        .collect();
    let writable = files.len();
    Ok(TagWritePlan {
        title: format!("{writable} {}", if writable == 1 { "file" } else { "files" }),
        files,
        notes: Vec::new(),
        writable,
        unchanged: 0,
        refused: 0,
    })
}

pub(crate) const JOB_KIND: &str = "tag-write";

/// Write the listed tracks' files in the background, album by album.
/// `tags-written` says how it went.
#[tauri::command]
pub async fn start_tag_write(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    library_id: String,
    track_ids: Vec<i64>,
) -> Result<(), String> {
    use tauri::Emitter;
    let pool = state.app_db.clone();
    if !library_tag_writing(&pool, &library_id).await? {
        return Err("Tag writing is off for this library — turn it on in the library's settings.".to_string());
    }
    crate::music_mb::ensure_not_matching(&pool, &library_id).await?;
    let listed: HashSet<i64> = track_ids.into_iter().collect();
    let Some(job) = crate::jobs::start(
        &app,
        format!("{JOB_KIND}:{library_id}"),
        JOB_KIND,
        "writing tags to files",
        Some(library_id.clone()),
        listed.len(),
    ) else {
        return Err("Tags are already being written in this library.".to_string());
    };
    tauri::async_runtime::spawn(async move {
        let mut out = TagWriteOutcome::default();
        let stopped = run_listed(&pool, &library_id, &listed, Some(&job), &mut out).await.err();
        let cancelled = job.cancelled();
        job.finish();
        let _ = app.emit(
            "tags-written",
            serde_json::json!({
                "libraryId": library_id,
                "outcome": out,
                "cancelled": cancelled,
                "stopped": stopped,
            }),
        );
    });
    Ok(())
}

/// The walk behind start_tag_write. Err = it had to stop; what was written
/// up to there is in `out` and stands.
async fn run_listed(
    pool: &SqlitePool,
    library_id: &str,
    listed: &HashSet<i64>,
    job: Option<&crate::jobs::JobHandle>,
    out: &mut TagWriteOutcome,
) -> Result<(), String> {
    let rows: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT t.id, me.parent_id, al.title FROM track t
         JOIN media_entry me ON me.id = t.id
         JOIN album al ON al.id = me.parent_id
         WHERE me.library_id = ? ORDER BY t.file_path",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut order: Vec<(i64, String)> = Vec::new();
    let mut of_album: HashMap<i64, Vec<i64>> = HashMap::new();
    for (track_id, album_id, title) in rows {
        if !listed.contains(&track_id) {
            continue;
        }
        let ids = of_album.entry(album_id).or_default();
        if ids.is_empty() {
            order.push((album_id, title));
        }
        ids.push(track_id);
    }

    let total = listed.len();
    let mut done = 0usize;
    for (album_id, title) in order {
        if job.is_some_and(|j| j.cancelled()) {
            break;
        }
        crate::music_mb::ensure_not_matching(pool, library_id).await?;
        let ids = &of_album[&album_id];
        let before = done;
        done += ids.len();
        if let Some(j) = job {
            j.progress(before, total, Some(title.clone()));
        }
        if let Err(e) = crate::music_mb::ensure_not_held(pool, album_id).await {
            out.failed.push(e);
            continue;
        }
        // Its turn, album by album: an edit made meanwhile gets in between.
        let lock = crate::music_edit::scan_lock(library_id);
        let _turn = lock.lock().await;
        let ctx = context(pool, library_id).await?;
        let prepared = if is_loose_container(pool, album_id).await? {
            prepare_loose(pool, &ctx, ids).await
        } else {
            prepare_album(pool, &ctx, album_id, Pick::Listed(listed)).await
        };
        let mut album = match prepared {
            Ok(j) => j,
            Err(e) => {
                out.failed.push(format!("{title} — {e}"));
                continue;
            }
        };
        for f in album.files.iter_mut().filter(|f| f.listed) {
            if f.refused.is_none() {
                // The preview was made from the stored tags. A file that has
                // changed since would lose that change unseen: the store
                // still holds the old value as the one to write.
                let stored = crate::music_edit::tier_values(pool, f.track_id, crate::music_edit::TIER_TAG).await?;
                let moved = album.reads.get(&f.track_id).is_some_and(|t| {
                    t.tag_tier.iter().any(|(k, v)| stored.get(*k).map(|s| s.as_str()).unwrap_or("") != v)
                });
                if moved {
                    f.refused = Some("Its tags changed since the last scan. Rescan first.".to_string());
                }
            }
            if let Some(reason) = &f.refused {
                out.failed.push(format!("{} — {reason}", f.file_name));
            }
        }
        execute(pool, &ctx, &mut album, out, job.map(|j| (j, before, total))).await?;
    }
    if let Some(j) = job {
        j.progress(done, total, None);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// Preview: every file the scope covers, with the exact per-field changes a
/// write would make. Nothing is touched.
#[tauri::command]
pub async fn get_tag_write_plan(state: State<'_, AppState>, scope: String, id: i64) -> Result<TagWritePlan, String> {
    let pool = &state.app_db;
    let (title, jobs, notes) = prepare(pool, &scope, id).await?;
    Ok(plan_of(title, &jobs, notes))
}

/// Write. The plan is rebuilt from the files as they are right now (the
/// preview may be stale), then every file with changes is written, re-read,
/// and its tiers brought in step.
#[tauri::command]
pub async fn apply_tag_write(state: State<'_, AppState>, scope: String, id: i64) -> Result<TagWriteOutcome, String> {
    crate::music_mb::ensure_entity_not_matching(&state.app_db, id).await?;
    let pool = &state.app_db;
    let library_id = library_of(pool, id).await?;
    // One writer at a time per library: a scan, an edit's regrouping and
    // the background write (start_tag_write) take the same turn.
    let lock = crate::music_edit::scan_lock(&library_id);
    let _turn = lock.lock().await;
    let (_, mut jobs, _) = prepare(pool, &scope, id).await?;
    let ctx = context(pool, &library_id).await?;
    let mut out = TagWriteOutcome::default();
    for job in jobs.iter_mut() {
        execute(pool, &ctx, job, &mut out, None).await?;
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::music_mb::{set_mb_id, MB_RECORDING, MB_RELEASE_GROUP, TIER_MB, TIER_USER};

    /// A second of silence as an MP3: enough for a reader to call it audio.
    fn silent_mp3() -> Vec<u8> {
        let mut frame = vec![0xFF, 0xFB, 0x90, 0x00]; // MPEG-1 layer III, 128 kbps, 44.1 kHz
        frame.resize(417, 0);
        frame.repeat(38)
    }

    /// A FLAC with its stream info and nothing else.
    fn empty_flac() -> Vec<u8> {
        let mut out = b"fLaC".to_vec();
        out.extend([0x80, 0, 0, 34]); // last block, STREAMINFO, 34 bytes
        out.extend([0x10, 0x00, 0x10, 0x00, 0, 0, 0, 0, 0, 0]);
        // 44100 Hz, 2 channels, 16 bits, 44100 samples.
        out.extend([0x0A, 0xC4, 0x42, 0xF0, 0x00, 0x00, 0xAC, 0x44]);
        out.extend([0u8; 16]);
        out
    }

    fn make_file(path: &Path, tags: &[(&'static str, Val)]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mp3 = path.extension().is_some_and(|e| e == "mp3");
        std::fs::write(path, if mp3 { silent_mp3() } else { empty_flac() }).unwrap();
        if !tags.is_empty() {
            write_file(path, tags).unwrap();
        }
    }

    fn song(title: &str, album: &str, n: &str) -> Vec<(&'static str, Val)> {
        vec![
            ("title", Val::text(title)),
            ("credits", Val::List(vec!["Someone".into()])),
            ("album_artists", Val::List(vec!["Someone".into()])),
            ("album", Val::text(album)),
            ("track_number", Val::text(n)),
        ]
    }

    /// Song number `n` of an album credited to these artists, as a file.
    pub(crate) fn song_by(path: &Path, album: &str, artists: &[&str], n: i64) {
        let mut tags = song(&format!("{album} {n}"), album, &n.to_string());
        tags.retain(|(field, _)| *field != "album_artists");
        tags.push(("album_artists", Val::List(artists.iter().map(|a| a.to_string()).collect())));
        make_file(path, &tags);
    }

    pub(crate) async fn rescan(pool: &SqlitePool, base: &Path, cache: &Path) {
        crate::music::rescan_music_library(
            crate::music::RescanReport::Silent,
            pool,
            "lib1",
            &[(base.to_path_buf(), false)],
            cache,
            &std::sync::atomic::AtomicBool::new(false),
            None,
        )
        .await
        .unwrap();
    }

    async fn track(pool: &SqlitePool, file: &str) -> i64 {
        sqlx::query_scalar::<_, i64>("SELECT id FROM track WHERE file_path LIKE '%' || ?")
            .bind(file)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// file name → the fields it is behind on, sorted.
    async fn behind(pool: &SqlitePool) -> Vec<(String, Vec<String>)> {
        let ctx = context(pool, "lib1").await.unwrap();
        unwritten(pool, &ctx)
            .await
            .unwrap()
            .into_iter()
            .map(|u| {
                let mut fields: Vec<String> = u.changes.into_iter().map(|c| c.field).collect();
                fields.sort();
                (leaf(&u.rel), fields)
            })
            .collect()
    }

    async fn write(pool: &SqlitePool, ids: &[i64]) -> TagWriteOutcome {
        let mut out = TagWriteOutcome::default();
        run_listed(pool, "lib1", &ids.iter().copied().collect(), None, &mut out).await.unwrap();
        out
    }

    /// The whole way round, on real files: what a scan leaves clean, what
    /// edits and a match put on the list, writing part of an album and then
    /// the rest, and the scan after each finding nothing to undo.
    async fn list_and_write_agree(ext: &str) {
        let dir = std::env::temp_dir().join(format!("wr-tagwrite-{ext}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (base, cache) = (dir.join("lib"), dir.join("cache"));
        std::fs::create_dir_all(&cache).unwrap();
        let (one, two) = (format!("1.{ext}"), format!("2.{ext}"));
        let folder = base.join("Someone").join("Old");
        make_file(&folder.join(&one), &song("One", "Old", "1"));
        make_file(&folder.join(&two), &song("Two", "Old", "2"));
        make_file(&base.join(format!("stray.{ext}")), &[]);

        let pool = crate::db::create_app_pool(&dir.join("t.db")).await.unwrap();
        sqlx::query("INSERT INTO library (id, name, format) VALUES ('lib1', 'L', 'music')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO library_path (library_id, path, kind, sort_order) VALUES ('lib1', ?, 'music', 0)")
            .bind(base.to_string_lossy().to_string())
            .execute(&pool)
            .await
            .unwrap();
        rescan(&pool, &base, &cache).await;
        assert_eq!(behind(&pool).await, vec![], "a fresh scan is what the files say");

        let (t1, t2) = (track(&pool, &one).await, track(&pool, &two).await);
        let album: i64 = sqlx::query_scalar("SELECT parent_id FROM media_entry WHERE id = ?")
            .bind(t1)
            .fetch_one(&pool)
            .await
            .unwrap();
        let group = "11111111-1111-1111-1111-111111111111";
        set_mb_id(&pool, album, MB_RELEASE_GROUP, group, TIER_MB).await.unwrap();
        set_mb_id(&pool, album, "title", "New", TIER_USER).await.unwrap();
        set_mb_id(&pool, t1, MB_RECORDING, "22222222-2222-2222-2222-222222222222", TIER_MB).await.unwrap();
        // The file has no disc name at all: the tiers don't "disagree", and
        // the file is behind all the same.
        set_mb_id(&pool, t1, "disc_subtitle", "Side one", TIER_USER).await.unwrap();
        rescan(&pool, &base, &cache).await;
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            behind(&pool).await,
            vec![
                (one.clone(), s(&["album", "disc_subtitle", "mb_recording_id", "mb_release_group_id"])),
                (two.clone(), s(&["album", "mb_release_group_id"])),
            ]
        );

        // Only the first file. The other isn't touched, and stays listed.
        let two_before = std::fs::read(folder.join(&two)).unwrap();
        let out = write(&pool, &[t1]).await;
        assert_eq!((out.written, out.failed.len(), out.mismatched.len()), (1, 0, 0), "{:?} {:?}", out.failed, out.mismatched);
        assert_eq!(std::fs::read(folder.join(&two)).unwrap(), two_before);
        assert_eq!(behind(&pool).await, vec![(two.clone(), s(&["album", "mb_release_group_id"]))]);
        let read = read_one(&folder.join(&one), "x").unwrap().track;
        assert_eq!((read.title.as_str(), read.album.as_str(), read.disc_subtitle.as_deref()), ("One", "New", Some("Side one")));
        assert_eq!(read.mb_release_group_id.as_deref(), Some(group));

        // The scan after it must not take half-written tags for a retag.
        let still = |pool: SqlitePool| async move {
            let (title,): (String,) =
                sqlx::query_as("SELECT title FROM album WHERE id = ?").bind(album).fetch_one(&pool).await.unwrap();
            let id = crate::music_mb::mb_id(&pool, album, MB_RELEASE_GROUP).await.unwrap().map(|(v, _)| v);
            (title, id)
        };
        rescan(&pool, &base, &cache).await;
        assert_eq!(still(pool.clone()).await, ("New".to_string(), Some(group.to_string())));

        // Retagged elsewhere since that scan: left alone, and said so.
        write_file(&folder.join(&two), &[("title", Val::text("Two, live"))]).unwrap();
        let out = write(&pool, &[t2]).await;
        assert_eq!((out.written, out.failed.len()), (0, 1));
        assert!(out.failed[0].contains("changed since the last scan"), "{:?}", out.failed);
        assert_eq!(read_one(&folder.join(&two), "x").unwrap().track.title, "Two, live");

        rescan(&pool, &base, &cache).await;
        let out = write(&pool, &[t2]).await;
        assert_eq!((out.written, out.failed.len()), (1, 0), "{:?}", out.failed);
        assert_eq!(behind(&pool).await, vec![], "nothing left to write");
        rescan(&pool, &base, &cache).await;
        assert_eq!(behind(&pool).await, vec![], "and the next scan agrees");
        assert_eq!(still(pool.clone()).await, ("New".to_string(), Some(group.to_string())));
        let left: Vec<String> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with(".wr-"))
            .collect();
        assert!(left.is_empty(), "no working copies left behind: {left:?}");
        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_list_and_the_writer_agree_on_flac() {
        list_and_write_agree("flac").await;
    }

    #[tokio::test]
    async fn the_list_and_the_writer_agree_on_mp3() {
        list_and_write_agree("mp3").await;
    }

    /// What a real library's list looks like, on a COPY of its database:
    /// WR_DB_COPY=<file> WR_LIB=<name> cargo test --lib live_unwritten -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn live_unwritten() {
        let pool = crate::db::create_app_pool(Path::new(&std::env::var("WR_DB_COPY").unwrap())).await.unwrap();
        let (lib,): (String,) = sqlx::query_as("SELECT id FROM library WHERE name = ?")
            .bind(std::env::var("WR_LIB").unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
        let start = std::time::Instant::now();
        let ctx = context(&pool, &lib).await.unwrap();
        let list = unwritten(&pool, &ctx).await.unwrap();
        println!("{} files behind, in {:?}", list.len(), start.elapsed());
        let mut by_field: HashMap<String, (usize, Vec<String>)> = HashMap::new();
        for c in list.iter().flat_map(|u| u.changes.iter()) {
            let slot = by_field.entry(c.field.clone()).or_default();
            slot.0 += 1;
            let example = format!("{:?} -> {:?}", c.from, c.to);
            if slot.1.len() < 4 && !slot.1.contains(&example) {
                slot.1.push(example);
            }
        }
        for (field, (n, examples)) in by_field {
            println!("{field}: {n}  {examples:#?}");
        }
    }
}
