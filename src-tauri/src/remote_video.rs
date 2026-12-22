//! Movies and shows from a Jellyfin server — the video half of a server
//! library's sync (remote.rs has the servers, the sign-ins and the music).
//!
//! The server's own item types decide what lands where: a Movie becomes a
//! movie, a Series a show with its Seasons and Episodes. That is also how
//! a "mixed movies and shows" library works — nothing is guessed from
//! folders or names. Anything the server labels neither (a plain video
//! file it couldn't classify) is left out and counted for the person.
//!
//! Rows are matched to the server by its item ids, so a refresh rewrites
//! what changed IN PLACE: a movie or show keeps its row (`remote_entry`
//! holds its server id), an episode keeps its row by its locator, and with
//! the rows go the watch history and everything else that hangs off them.
//! What the server no longer has is swept — but only after the whole
//! catalogue was read; any failed request ends the sync with the library
//! as it was.
//!
//! Nothing has a file here. `folder_path` is `srv-<item id>` (it names the
//! entry's picture cache, as a folder does for a local entry); an
//! episode's `file_path` is a locator (see remote.rs).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt;
use sqlx::SqlitePool;

use crate::jellyfin::{self, Item};
use crate::remote::{image_extension, locator, safe_name, PARALLEL};

/// Longest side asked of the server for posters and backdrops.
const POSTER_SIZE: u32 = 1500;
const BACKDROP_SIZE: u32 = 1920;
/// What is asked for beyond the basics, per item type.
const ENTRY_FIELDS: &str = "ProviderIds,Genres,Overview,Taglines,People,Studios";
const EPISODE_FIELDS: &str = "Overview";
/// Part of every entry's stamp: raise it when what is stored from an item
/// changes, and the next refresh rewrites every entry once.
const STAMP_VERSION: u32 = 1;

/// Progress as (label, phase, done, total) — the scan-progress beacon in
/// the app, nothing in tests.
pub(crate) type Progress<'a> = &'a (dyn Fn(&str, &str, usize, usize) + Sync);

fn text(s: &Option<String>) -> Option<String> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn push_unique(out: &mut Vec<String>, name: String) {
    if !out.contains(&name) {
        out.push(name);
    }
}

/// What is stored from a movie or a series.
#[derive(Debug, Default, Clone, PartialEq)]
struct Details {
    title: String,
    release_date: Option<String>,
    plot: Option<String>,
    tagline: Option<String>,
    /// Minutes, as everywhere else in the app.
    runtime: Option<i64>,
    tmdb_id: Option<String>,
    imdb_id: Option<String>,
    rating: Option<String>,
    genres: Vec<String>,
    studios: Vec<String>,
    directors: Vec<String>,
    creators: Vec<String>,
    composers: Vec<String>,
    /// (name, role) in the server's billing order.
    cast: Vec<(String, Option<String>)>,
}

fn minutes(item: &Item) -> Option<i64> {
    let ticks = item.run_time_ticks.filter(|t| *t > 0)?;
    Some(((ticks as f64) / (jellyfin::TICKS_PER_SECOND as f64 * 60.0)).round().max(1.0) as i64)
}

fn details(item: &Item) -> Details {
    let mut d = Details {
        title: text(&item.name).unwrap_or_else(|| "Untitled".to_string()),
        release_date: item.date(),
        plot: text(&item.overview),
        tagline: item.taglines.iter().map(|t| t.trim()).find(|t| !t.is_empty()).map(str::to_string),
        runtime: minutes(item),
        tmdb_id: item.provider("Tmdb"),
        imdb_id: item.provider("Imdb"),
        rating: text(&item.official_rating),
        ..Default::default()
    };
    for g in &item.genres {
        let g = g.trim();
        if !g.is_empty() {
            push_unique(&mut d.genres, g.to_string());
        }
    }
    for s in &item.studios {
        if let Some(name) = text(&s.name) {
            push_unique(&mut d.studios, name);
        }
    }
    for p in &item.people {
        let Some(name) = text(&p.name) else { continue };
        match p.kind.as_deref().unwrap_or("") {
            "Actor" | "GuestStar" => {
                let role = text(&p.role);
                match d.cast.iter_mut().find(|(n, _)| *n == name) {
                    // One person, two parts: one cast line with both.
                    Some((_, had)) => match (had.as_mut(), role) {
                        (Some(had), Some(role)) => {
                            if !had.split(" / ").any(|r| r == role) {
                                had.push_str(" / ");
                                had.push_str(&role);
                            }
                        }
                        (None, Some(role)) => *had = Some(role),
                        _ => {}
                    },
                    None => d.cast.push((name, role)),
                }
            }
            "Director" => push_unique(&mut d.directors, name),
            "Composer" => push_unique(&mut d.composers, name),
            "Creator" => push_unique(&mut d.creators, name),
            _ => {}
        }
    }
    d
}

/// One of an entry's two pictures.
#[derive(Debug, Clone, PartialEq)]
enum Picture {
    /// The server has none.
    None,
    /// In this library's cache.
    Have { name: String, path: PathBuf },
    /// The server has one that isn't here — not fetched yet, or the fetch
    /// failed (what is cached from before then stays as it is).
    Wanted { stem: String },
}

/// The picture already fetched under a stem, if any (the picture's real
/// format decides the extension, so every candidate is tried).
fn cached_picture(dir: &Path, stem: &str) -> Option<(String, PathBuf)> {
    ["jpg", "png", "webp", "gif"].iter().find_map(|ext| {
        let name = format!("{stem}.{ext}");
        let path = dir.join(&name);
        path.is_file().then_some((name, path))
    })
}

fn picture(cache_base: &Path, folder: &str, dir: &str, tag: Option<String>) -> Picture {
    let Some(tag) = tag else { return Picture::None };
    // Named by the picture's tag: new art on the server is a new file.
    let stem = safe_name(&tag);
    match cached_picture(&cache_base.join(folder).join(dir), &stem) {
        Some((name, path)) => Picture::Have { name, path },
        None => Picture::Wanted { stem },
    }
}

/// A movie or a show as it will be written.
#[derive(Debug, Clone)]
struct Entry {
    remote_id: String,
    is_show: bool,
    /// `srv-<item id>`: the entry's `folder_path` and its picture cache.
    folder: String,
    details: Details,
    poster: Picture,
    backdrop: Picture,
    /// A digest of everything stored from the item: an unchanged stamp
    /// means nothing to rewrite.
    stamp: String,
}

fn entry(cache_base: &Path, item: &Item, is_show: bool) -> Entry {
    let folder = format!("srv-{}", safe_name(&item.id));
    let details = details(item);
    let poster_tag = item.image_tag("Primary");
    let backdrop_tag = item.backdrop_image_tags.iter().find(|t| !t.is_empty()).cloned();
    let stamp = format!(
        "{:016x}",
        xxhash_rust::xxh3::xxh3_64(format!("{STAMP_VERSION}|{details:?}|{poster_tag:?}|{backdrop_tag:?}").as_bytes())
    );
    Entry {
        remote_id: item.id.clone(),
        is_show,
        poster: picture(cache_base, &folder, "covers", poster_tag),
        backdrop: picture(cache_base, &folder, "backdrops", backdrop_tag),
        folder,
        details,
        stamp,
    }
}

#[derive(Debug, Clone, PartialEq)]
struct WantedEpisode {
    locator: String,
    title: String,
    number: Option<i64>,
    number_end: Option<i64>,
    release_date: Option<String>,
    plot: Option<String>,
    runtime: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
struct WantedSeason {
    number: Option<i64>,
    title: String,
    plot: Option<String>,
    /// The season row's `folder_path` (it has no folder; this is its key
    /// when it has no number).
    folder: String,
    episodes: Vec<WantedEpisode>,
}

fn season_title(number: Option<i64>) -> String {
    match number {
        Some(0) => "Specials".to_string(),
        Some(n) => format!("Season {n}"),
        None => "Unknown season".to_string(),
    }
}

/// Each show's seasons and episodes as they will be written, keyed by the
/// series' server id. An episode is filed under the season number the
/// server gives the episode itself; without one, under the season item the
/// server has it in; else under an "Unknown season". The episode's own
/// number comes first because a season item can be nothing but a folder:
/// a show kept in a folder called "old" is one unnumbered "season" on the
/// server holding every episode, each still knowing its real season.
/// A show holds one season per number (the table says so). A season may
/// hold two episodes with one number — the server lists a second file for
/// an episode as an episode of its own, and so does this: both are kept,
/// the one the server also files under that season first.
fn plan_shows(
    library_id: &str,
    series: &[&Item],
    seasons: &[&Item],
    episodes: &[&Item],
    warnings: &mut Vec<String>,
) -> HashMap<String, Vec<WantedSeason>> {
    #[derive(Clone, PartialEq, Eq, Hash)]
    enum Key {
        Number(i64),
        Item(String),
        Unknown,
    }
    struct Show<'a> {
        order: Vec<Key>,
        seasons: HashMap<Key, WantedSeason>,
        /// A season item's id → the season it was folded into.
        by_item: HashMap<&'a str, Key>,
        /// Each season's episodes; `true` = the server has it in some other
        /// season item (or none) than the one it is filed under here.
        members: HashMap<Key, Vec<(&'a Item, bool)>>,
    }
    let mut shows: HashMap<&str, Show> = series
        .iter()
        .map(|s| {
            (
                s.id.as_str(),
                Show {
                    order: Vec::new(),
                    seasons: HashMap::new(),
                    by_item: HashMap::new(),
                    members: HashMap::new(),
                },
            )
        })
        .collect();

    for &season in seasons {
        let Some(show) = season.series_id.as_deref().and_then(|id| shows.get_mut(id)) else { continue };
        let key = match season.index_number {
            Some(n) => Key::Number(n),
            None => Key::Item(season.id.clone()),
        };
        show.by_item.insert(season.id.as_str(), key.clone());
        // Two season items with one number are one season here; the first
        // names it.
        if show.seasons.contains_key(&key) {
            continue;
        }
        show.order.push(key.clone());
        show.seasons.insert(
            key,
            WantedSeason {
                number: season.index_number,
                title: text(&season.name).unwrap_or_else(|| season_title(season.index_number)),
                plot: text(&season.overview),
                folder: format!("srv-{}", safe_name(&season.id)),
                episodes: Vec::new(),
            },
        );
    }

    let mut homeless = 0usize;
    for &episode in episodes {
        let Some((series_id, show)) = episode
            .series_id
            .as_deref()
            .and_then(|id| shows.get_mut(id).map(|show| (id, show)))
        else {
            homeless += 1;
            continue;
        };
        let filed = episode.season_id.as_deref().and_then(|id| show.by_item.get(id).cloned());
        let key = episode
            .parent_index_number
            .map(Key::Number)
            .or_else(|| filed.clone())
            .unwrap_or(Key::Unknown);
        let elsewhere = filed.as_ref() != Some(&key);
        if !show.seasons.contains_key(&key) {
            let (number, folder) = match &key {
                Key::Number(n) => (Some(*n), format!("srv-{}-s{n}", safe_name(series_id))),
                _ => (None, format!("srv-{}-unknown", safe_name(series_id))),
            };
            show.order.push(key.clone());
            show.seasons.insert(
                key.clone(),
                WantedSeason { number, title: season_title(number), plot: None, folder, episodes: Vec::new() },
            );
        }
        show.members.entry(key).or_default().push((episode, elsewhere));
    }
    if homeless > 0 {
        warnings.push(format!(
            "{homeless} episode{} on the server belong{} to no show there, so {} left out.",
            if homeless == 1 { "" } else { "s" },
            if homeless == 1 { "s" } else { "" },
            if homeless == 1 { "it was" } else { "they were" },
        ));
    }

    let mut out: HashMap<String, Vec<WantedSeason>> = HashMap::new();
    for (series_id, mut show) in shows {
        let mut planned: Vec<WantedSeason> = Vec::new();
        for key in &show.order {
            let Some(mut season) = show.seasons.remove(key) else { continue };
            let mut members = show.members.remove(key).unwrap_or_default();
            // A season with nothing to play (every episode "missing" on the
            // server) isn't shown.
            if members.is_empty() {
                continue;
            }
            members.sort_by(|a, b| {
                let pos = |(e, elsewhere): &(&Item, bool)| {
                    (
                        e.index_number.is_none(),
                        e.index_number.unwrap_or(0),
                        *elsewhere,
                        e.name.clone().unwrap_or_default().to_lowercase(),
                        e.id.clone(),
                    )
                };
                pos(a).cmp(&pos(b))
            });
            for (episode, _) in members {
                let title = text(&episode.name).unwrap_or_else(|| match episode.index_number {
                    Some(n) => format!("Episode {n}"),
                    None => "Episode".to_string(),
                });
                season.episodes.push(WantedEpisode {
                    locator: locator(library_id, &episode.id),
                    title,
                    number: episode.index_number,
                    number_end: episode.index_number_end.filter(|end| Some(*end) > episode.index_number),
                    release_date: episode.date(),
                    plot: text(&episode.overview),
                    runtime: minutes(episode),
                });
            }
            planned.push(season);
        }
        planned.sort_by_key(|s| (s.number.is_none(), s.number.unwrap_or(0)));
        out.insert(series_id.to_string(), planned);
    }
    out
}

/// A library's movies and shows as they will be written.
struct Plan {
    entries: Vec<Entry>,
    /// Series id → its seasons.
    shows: HashMap<String, Vec<WantedSeason>>,
}

/// Sort what was read into movies and shows. Placeholders the server
/// keeps for things it has no file for are not library content.
fn plan(library_id: &str, cache_base: &Path, items: &[Item], warnings: &mut Vec<String>) -> Plan {
    let of = |kind: &str| -> Vec<&Item> { items.iter().filter(|i| i.kind.as_deref() == Some(kind)).collect() };
    let movies: Vec<&Item> = of("Movie").into_iter().filter(|i| !i.is_virtual()).collect();
    let series = of("Series");
    let seasons = of("Season");
    let episodes: Vec<&Item> = of("Episode").into_iter().filter(|i| !i.is_virtual()).collect();
    let shows = plan_shows(library_id, &series, &seasons, &episodes, warnings);
    let mut entries: Vec<Entry> = Vec::with_capacity(movies.len() + series.len());
    entries.extend(movies.iter().map(|m| entry(cache_base, m, false)));
    entries.extend(series.iter().map(|s| entry(cache_base, s, true)));
    Plan { entries, shows }
}

/// Fetch one picture into an entry's cache, with its grid thumbnail.
async fn save_picture(
    client: &jellyfin::Client,
    item_id: &str,
    kind: &str,
    max: u32,
    dir: PathBuf,
    stem: String,
) -> Option<(String, PathBuf)> {
    let bytes = client.image(item_id, kind, max).await?;
    tokio::task::spawn_blocking(move || {
        let name = format!("{stem}.{}", image_extension(&bytes));
        let thumb_dir = dir.parent()?.join(format!("{}_thumb", dir.file_name()?.to_string_lossy()));
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::create_dir_all(&thumb_dir).ok()?;
        let path = dir.join(&name);
        std::fs::write(&path, &bytes).ok()?;
        // The grid loads <dir>_thumb/<file> directly; a picture the image
        // crate can't re-encode is copied there as it is.
        let thumbed = image::load_from_memory(&bytes)
            .ok()
            .and_then(|img| img.thumbnail(600, 900).save(thumb_dir.join(&name)).ok())
            .is_some();
        if !thumbed {
            let _ = std::fs::copy(&path, thumb_dir.join(&name));
        }
        Some((name, path))
    })
    .await
    .ok()
    .flatten()
}

/// Fetch every poster and backdrop that isn't cached yet.
async fn fetch_pictures(
    report: Progress<'_>,
    client: &jellyfin::Client,
    cache_base: &Path,
    cancel: &AtomicBool,
    entries: &mut [Entry],
) -> Result<(), String> {
    // (entry, is the backdrop, stem)
    let mut wanted: Vec<(usize, bool, String)> = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        if let Picture::Wanted { stem } = &e.poster {
            wanted.push((i, false, stem.clone()));
        }
        if let Picture::Wanted { stem } = &e.backdrop {
            wanted.push((i, true, stem.clone()));
        }
    }
    let total = wanted.len();
    if total == 0 {
        return Ok(());
    }
    report("", "covers", 0, total);
    let jobs: Vec<_> = wanted
        .into_iter()
        .map(|(i, backdrop, stem)| {
            let e = &entries[i];
            let dir = cache_base.join(&e.folder).join(if backdrop { "backdrops" } else { "covers" });
            let item_id = e.remote_id.clone();
            async move {
                let (kind, max) = if backdrop { ("Backdrop", BACKDROP_SIZE) } else { ("Primary", POSTER_SIZE) };
                (i, backdrop, save_picture(client, &item_id, kind, max, dir, stem).await)
            }
        })
        .collect();
    let mut stream = futures::stream::iter(jobs).buffer_unordered(PARALLEL);
    let mut done = 0usize;
    let mut saved: Vec<(usize, bool, (String, PathBuf))> = Vec::new();
    while let Some((i, backdrop, got)) = stream.next().await {
        if cancel.load(Ordering::SeqCst) {
            return Err("Sync cancelled".to_string());
        }
        done += 1;
        report(&entries[i].details.title, "covers", done, total);
        if let Some(found) = got {
            saved.push((i, backdrop, found));
        }
    }
    drop(stream);
    for (i, backdrop, (name, path)) in saved {
        let slot = if backdrop { &mut entries[i].backdrop } else { &mut entries[i].poster };
        *slot = Picture::Have { name, path };
    }
    Ok(())
}

/// The person rows for these names, made where missing. People are one
/// list for the whole app, found by name — the same rule a hand-typed
/// cast entry follows.
async fn people_ids(pool: &SqlitePool, known: &mut HashMap<String, i64>, names: &[&str]) -> Result<(), String> {
    for name in names {
        if known.contains_key(*name) {
            continue;
        }
        let id = sqlx::query("INSERT INTO person (name) VALUES (?)")
            .bind(name)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?
            .last_insert_rowid();
        known.insert(name.to_string(), id);
    }
    Ok(())
}

/// Write one movie or show: its row (made when `existing` is None), its
/// genres, studios and people, and its stamp. All or nothing.
async fn write_entry(
    pool: &SqlitePool,
    library_id: &str,
    type_id: i64,
    existing: Option<i64>,
    new_sort_order: i64,
    e: &Entry,
    people: &mut HashMap<String, i64>,
) -> Result<i64, String> {
    let d = &e.details;
    let names: Vec<&str> = d
        .cast
        .iter()
        .map(|(n, _)| n.as_str())
        .chain(d.directors.iter().map(String::as_str))
        .chain(d.creators.iter().map(String::as_str))
        .chain(d.composers.iter().map(String::as_str))
        .collect();
    people_ids(pool, people, &names).await?;

    let table = if e.is_show { "show" } else { "movie" };
    let sort_title = crate::commands::generate_sort_title(&d.title, "en");
    let err = |e: sqlx::Error| e.to_string();
    let mut tx = pool.begin().await.map_err(err)?;
    let id = match existing {
        Some(id) => id,
        None => {
            let id = sqlx::query("INSERT INTO media_entry (library_id, parent_id, entry_type_id) VALUES (?, NULL, ?)")
                .bind(library_id)
                .bind(type_id)
                .execute(&mut *tx)
                .await
                .map_err(err)?
                .last_insert_rowid();
            sqlx::query(&format!("INSERT INTO {table} (id, title, folder_path, sort_title, sort_order) VALUES (?, ?, ?, ?, ?)"))
                .bind(id)
                .bind(&d.title)
                .bind(&e.folder)
                .bind(&sort_title)
                .bind(new_sort_order)
                .execute(&mut *tx)
                .await
                .map_err(err)?;
            id
        }
    };
    let rating_id: Option<i64> = match &d.rating {
        Some(name) => {
            sqlx::query("INSERT OR IGNORE INTO maturity_rating (name) VALUES (?)")
                .bind(name)
                .execute(&mut *tx)
                .await
                .map_err(err)?;
            sqlx::query_scalar("SELECT id FROM maturity_rating WHERE name = ?")
                .bind(name)
                .fetch_optional(&mut *tx)
                .await
                .map_err(err)?
        }
        None => None,
    };
    if e.is_show {
        sqlx::query(
            "UPDATE show SET title = ?, sort_title = ?, tmdb_id = ?, imdb_id = ?, plot = ?, tagline = ?,
                    maturity_rating_id = ? WHERE id = ?",
        )
        .bind(&d.title)
        .bind(&sort_title)
        .bind(&d.tmdb_id)
        .bind(&d.imdb_id)
        .bind(&d.plot)
        .bind(&d.tagline)
        .bind(rating_id)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(err)?;
    } else {
        sqlx::query(
            "UPDATE movie SET title = ?, sort_title = ?, release_date = ?, tmdb_id = ?, imdb_id = ?, plot = ?,
                    tagline = ?, runtime = ?, maturity_rating_id = ? WHERE id = ?",
        )
        .bind(&d.title)
        .bind(&sort_title)
        .bind(&d.release_date)
        .bind(&d.tmdb_id)
        .bind(&d.imdb_id)
        .bind(&d.plot)
        .bind(&d.tagline)
        .bind(d.runtime)
        .bind(rating_id)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(err)?;
    }

    for (link, lookup, values) in [("genre", "genre", &d.genres), ("studio", "studio", &d.studios)] {
        sqlx::query(&format!("DELETE FROM {table}_{link} WHERE {table}_id = ?"))
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(err)?;
        for name in values {
            sqlx::query(&format!("INSERT OR IGNORE INTO {lookup} (name) VALUES (?)"))
                .bind(name)
                .execute(&mut *tx)
                .await
                .map_err(err)?;
            sqlx::query(&format!(
                "INSERT OR IGNORE INTO {table}_{link} ({table}_id, {link}_id) VALUES (?, (SELECT id FROM {lookup} WHERE name = ?))"
            ))
            .bind(id)
            .bind(name)
            .execute(&mut *tx)
            .await
            .map_err(err)?;
        }
    }

    sqlx::query(&format!("DELETE FROM {table}_cast WHERE {table}_id = ?"))
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(err)?;
    for (i, (name, role)) in d.cast.iter().enumerate() {
        let Some(person) = people.get(name) else { continue };
        sqlx::query(&format!(
            "INSERT OR IGNORE INTO {table}_cast ({table}_id, person_id, role, sort_order) VALUES (?, ?, ?, ?)"
        ))
        .bind(id)
        .bind(person)
        .bind(role)
        .bind(i as i64)
        .execute(&mut *tx)
        .await
        .map_err(err)?;
    }
    // A show has creators where a movie has directors.
    let (crew_link, crew) = if e.is_show { ("creator", &d.creators) } else { ("director", &d.directors) };
    for (link, names, ignore) in [(crew_link, crew, ""), ("composer", &d.composers, "OR IGNORE ")] {
        sqlx::query(&format!("DELETE FROM {table}_{link} WHERE {table}_id = ?"))
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(err)?;
        for name in names {
            let Some(person) = people.get(name) else { continue };
            sqlx::query(&format!("INSERT {ignore}INTO {table}_{link} ({table}_id, person_id) VALUES (?, ?)"))
                .bind(id)
                .bind(person)
                .execute(&mut *tx)
                .await
                .map_err(err)?;
        }
    }

    sqlx::query(
        "INSERT INTO remote_entry (entry_id, remote_id, stamp) VALUES (?, ?, ?)
         ON CONFLICT(entry_id) DO UPDATE SET remote_id = excluded.remote_id, stamp = excluded.stamp",
    )
    .bind(id)
    .bind(&e.remote_id)
    .bind(&e.stamp)
    .execute(&mut *tx)
    .await
    .map_err(err)?;
    tx.commit().await.map_err(err)?;
    Ok(id)
}

struct SeasonRow {
    id: i64,
    number: Option<i64>,
    folder: String,
    title: String,
    plot: Option<String>,
    sort_order: i64,
}

struct EpisodeRow {
    id: i64,
    season_id: i64,
    title: String,
    number: Option<i64>,
    number_end: Option<i64>,
    locator: String,
    release_date: Option<String>,
    plot: Option<String>,
    runtime: Option<i64>,
    sort_order: i64,
}

/// Bring one show's seasons and episodes in line with the server's, in
/// place: rows that are still wanted keep their ids. All or nothing.
async fn write_seasons(
    pool: &SqlitePool,
    show_id: i64,
    wanted: &[WantedSeason],
    have_seasons: &[SeasonRow],
    have_episodes: &[EpisodeRow],
) -> Result<(), String> {
    let err = |e: sqlx::Error| e.to_string();
    let mut tx = pool.begin().await.map_err(err)?;

    // Seasons: one per number, so a numbered season is found by its number
    // (which then never changes on a kept row); an unnumbered one by its key.
    let mut kept: HashSet<i64> = HashSet::new();
    let mut season_ids: Vec<i64> = Vec::with_capacity(wanted.len());
    for (i, w) in wanted.iter().enumerate() {
        let found = have_seasons.iter().find(|s| {
            !kept.contains(&s.id)
                && match w.number {
                    Some(n) => s.number == Some(n),
                    None => s.number.is_none() && s.folder == w.folder,
                }
        });
        let id = match found {
            Some(s) => {
                kept.insert(s.id);
                if s.title != w.title || s.plot != w.plot || s.folder != w.folder || s.sort_order != i as i64 {
                    sqlx::query("UPDATE season SET title = ?, plot = ?, folder_path = ?, sort_order = ? WHERE id = ?")
                        .bind(&w.title)
                        .bind(&w.plot)
                        .bind(&w.folder)
                        .bind(i as i64)
                        .bind(s.id)
                        .execute(&mut *tx)
                        .await
                        .map_err(err)?;
                }
                s.id
            }
            None => sqlx::query(
                "INSERT INTO season (show_id, title, season_number, folder_path, plot, sort_order) VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(show_id)
            .bind(&w.title)
            .bind(w.number)
            .bind(&w.folder)
            .bind(&w.plot)
            .bind(i as i64)
            .execute(&mut *tx)
            .await
            .map_err(err)?
            .last_insert_rowid(),
        };
        season_ids.push(id);
    }

    // Episodes: found by locator anywhere in the show, so one the server
    // moved to another season moves here too.
    let wanted_locators: HashSet<&str> =
        wanted.iter().flat_map(|w| w.episodes.iter().map(|e| e.locator.as_str())).collect();
    let mut by_locator: HashMap<&str, &EpisodeRow> = HashMap::new();
    for row in have_episodes {
        if wanted_locators.contains(row.locator.as_str()) && !by_locator.contains_key(row.locator.as_str()) {
            by_locator.insert(row.locator.as_str(), row);
        } else {
            sqlx::query("DELETE FROM episode WHERE id = ?")
                .bind(row.id)
                .execute(&mut *tx)
                .await
                .map_err(err)?;
        }
    }
    for (w, season_id) in wanted.iter().zip(&season_ids) {
        for (i, e) in w.episodes.iter().enumerate() {
            match by_locator.get(e.locator.as_str()) {
                Some(row) => {
                    let same = row.season_id == *season_id
                        && row.number == e.number
                        && row.title == e.title
                        && row.number_end == e.number_end
                        && row.release_date == e.release_date
                        && row.plot == e.plot
                        && row.runtime == e.runtime
                        && row.sort_order == i as i64;
                    if same {
                        continue;
                    }
                    sqlx::query(
                        "UPDATE episode SET season_id = ?, title = ?, episode_number = ?, episode_number_end = ?,
                                release_date = ?, plot = ?, runtime = ?, sort_order = ? WHERE id = ?",
                    )
                    .bind(season_id)
                    .bind(&e.title)
                    .bind(e.number)
                    .bind(e.number_end)
                    .bind(&e.release_date)
                    .bind(&e.plot)
                    .bind(e.runtime)
                    .bind(i as i64)
                    .bind(row.id)
                    .execute(&mut *tx)
                    .await
                    .map_err(err)?;
                }
                None => {
                    sqlx::query(
                        "INSERT INTO episode (season_id, title, episode_number, episode_number_end, file_path,
                                release_date, plot, runtime, sort_order) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    )
                    .bind(season_id)
                    .bind(&e.title)
                    .bind(e.number)
                    .bind(e.number_end)
                    .bind(&e.locator)
                    .bind(&e.release_date)
                    .bind(&e.plot)
                    .bind(e.runtime)
                    .bind(i as i64)
                    .execute(&mut *tx)
                    .await
                    .map_err(err)?;
                }
            }
        }
    }
    for s in have_seasons {
        if !kept.contains(&s.id) {
            sqlx::query("DELETE FROM season WHERE id = ?")
                .bind(s.id)
                .execute(&mut *tx)
                .await
                .map_err(err)?;
        }
    }
    tx.commit().await.map_err(err)
}

/// Make an entry's cached-picture rows say what its cache holds.
async fn write_pictures(
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    e: &Entry,
    have: &[(String, String, String)],
) -> Result<(), String> {
    for (kind, dir, picture) in [("cover", "covers", &e.poster), ("backdrop", "backdrops", &e.backdrop)] {
        let keep: Option<&str> = match picture {
            // The fetch failed: what is here from before stays.
            Picture::Wanted { .. } => continue,
            Picture::None => None,
            Picture::Have { name, .. } => Some(name.as_str()),
        };
        for (_, name, path) in have.iter().filter(|(k, _, _)| k == kind) {
            if Some(name.as_str()) == keep {
                continue;
            }
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_file(cache_base.join(&e.folder).join(format!("{dir}_thumb")).join(name));
            sqlx::query(
                "DELETE FROM cached_images WHERE library_id = ? AND entry_folder_path = ? AND image_type = ?
                 AND source_filename = ? AND origin = 'library'",
            )
            .bind(library_id)
            .bind(&e.folder)
            .bind(kind)
            .bind(name)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        }
        if let Picture::Have { name, path } = picture {
            if !have.iter().any(|(k, n, _)| k == kind && n == name) {
                sqlx::query(
                    "INSERT OR REPLACE INTO cached_images (library_id, entry_folder_path, image_type, source_filename, cached_path, origin)
                     VALUES (?, ?, ?, ?, ?, 'library')",
                )
                .bind(library_id)
                .bind(&e.folder)
                .bind(kind)
                .bind(name)
                .bind(path.to_string_lossy().to_string())
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

/// Write a plan into the library's tables and sweep what it no longer
/// holds.
async fn build(
    report: Progress<'_>,
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    cancel: &AtomicBool,
    plan: &Plan,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    let err = |e: sqlx::Error| e.to_string();
    let type_id = |name: &'static str| async move {
        sqlx::query_scalar::<_, i64>("SELECT id FROM media_entry_type WHERE name = ?")
            .bind(name)
            .fetch_one(pool)
            .await
            .map_err(|e| e.to_string())
    };
    let (movie_type, show_type) = (type_id("movie").await?, type_id("show").await?);

    // What is here now: (id, is a show, folder, server id, stamp).
    let rows: Vec<(i64, String, String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT mef.id, mef.entry_type, mef.folder_path, re.remote_id, re.stamp
         FROM media_entry_full mef LEFT JOIN remote_entry re ON re.entry_id = mef.id
         WHERE mef.library_id = ? AND mef.entry_type IN ('movie', 'show')",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(err)?;
    let mut here: HashMap<(bool, String), (i64, Option<String>)> = HashMap::new();
    let mut stale: Vec<(i64, String)> = Vec::new();
    for (id, kind, folder, remote_id, stamp) in rows {
        let key = remote_id.map(|r| (kind == "show", r));
        match key {
            Some(key) if !here.contains_key(&key) => {
                here.insert(key, (id, stamp));
            }
            // No server id (a write that never finished), or a second row
            // for one: not something the server has.
            _ => stale.push((id, folder)),
        }
    }

    let season_rows: Vec<(i64, i64, Option<i64>, String, String, Option<String>, i64)> = sqlx::query_as(
        "SELECT s.id, s.show_id, s.season_number, s.folder_path, s.title, s.plot, s.sort_order
         FROM season s JOIN media_entry me ON me.id = s.show_id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(err)?;
    let mut seasons_of: HashMap<i64, Vec<SeasonRow>> = HashMap::new();
    for (id, show_id, number, folder, title, plot, sort_order) in season_rows {
        seasons_of.entry(show_id).or_default().push(SeasonRow { id, number, folder, title, plot, sort_order });
    }
    #[allow(clippy::type_complexity)]
    let episode_rows: Vec<(i64, i64, i64, String, Option<i64>, Option<i64>, String, Option<String>, Option<String>, Option<i64>, i64)> =
        sqlx::query_as(
            "SELECT e.id, s.show_id, e.season_id, e.title, e.episode_number, e.episode_number_end, e.file_path,
                    e.release_date, e.plot, e.runtime, e.sort_order
             FROM episode e JOIN season s ON s.id = e.season_id JOIN media_entry me ON me.id = s.show_id
             WHERE me.library_id = ?",
        )
        .bind(library_id)
        .fetch_all(pool)
        .await
        .map_err(err)?;
    let mut episodes_of: HashMap<i64, Vec<EpisodeRow>> = HashMap::new();
    for (id, show_id, season_id, title, number, number_end, locator, release_date, plot, runtime, sort_order) in episode_rows {
        episodes_of.entry(show_id).or_default().push(EpisodeRow {
            id,
            season_id,
            title,
            number,
            number_end,
            locator,
            release_date,
            plot,
            runtime,
            sort_order,
        });
    }

    let picture_rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT entry_folder_path, image_type, source_filename, cached_path FROM cached_images
         WHERE library_id = ? AND origin = 'library'",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(err)?;
    let mut pictures_of: HashMap<String, Vec<(String, String, String)>> = HashMap::new();
    for (folder, kind, name, path) in picture_rows {
        pictures_of.entry(folder).or_default().push((kind, name, path));
    }

    let person_rows: Vec<(i64, String)> = sqlx::query_as("SELECT id, name FROM person ORDER BY id")
        .fetch_all(pool)
        .await
        .map_err(err)?;
    let mut people: HashMap<String, i64> = HashMap::new();
    for (id, name) in person_rows {
        people.entry(name).or_insert(id);
    }

    let mut next_order: i64 = sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(sort_order), -1) FROM media_entry_full WHERE parent_id IS NULL AND library_id = ?",
    )
    .bind(library_id)
    .fetch_one(pool)
    .await
    .map_err(err)?
        + 1;

    let total = plan.entries.len();
    let mut seen: HashSet<(bool, String)> = HashSet::new();
    for (i, e) in plan.entries.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err("Sync cancelled".to_string());
        }
        report(&e.details.title, "build", i + 1, total);
        let key = (e.is_show, e.remote_id.clone());
        if !seen.insert(key.clone()) {
            continue;
        }
        let existing = here.get(&key).cloned();
        // One entry that can't be written is named and skipped; the rest
        // of the library still lands.
        let written: Result<(), String> = async {
            let id = match &existing {
                Some((id, stamp)) if stamp.as_deref() == Some(e.stamp.as_str()) => *id,
                _ => {
                    let type_id = if e.is_show { show_type } else { movie_type };
                    let id =
                        write_entry(pool, library_id, type_id, existing.as_ref().map(|(id, _)| *id), next_order, e, &mut people)
                            .await?;
                    if existing.is_none() {
                        next_order += 1;
                    }
                    id
                }
            };
            let have = pictures_of.get(&e.folder).map(Vec::as_slice).unwrap_or(&[]);
            write_pictures(pool, library_id, cache_base, e, have).await?;
            if e.is_show {
                let wanted = plan.shows.get(&e.remote_id).map(Vec::as_slice).unwrap_or(&[]);
                let seasons = seasons_of.get(&id).map(Vec::as_slice).unwrap_or(&[]);
                let episodes = episodes_of.get(&id).map(Vec::as_slice).unwrap_or(&[]);
                write_seasons(pool, id, wanted, seasons, episodes).await?;
            }
            Ok(())
        }
        .await;
        if let Err(problem) = written {
            warnings.push(format!("Skipped “{}”: {problem}", e.details.title));
        }
    }

    // What the server no longer has. (Its own stage: the screen used to
    // sit on the last title through this and the playlists after it.)
    report("Removing what is no longer there", "finish", 0, 0);
    stale.extend(
        here.into_iter()
            .filter(|(key, _)| !seen.contains(key))
            .map(|((_, remote_id), (id, _))| (id, format!("srv-{}", safe_name(&remote_id)))),
    );
    for (id, folder) in stale {
        crate::commands::delete_cached_images_for_entry(pool, library_id, cache_base, &folder).await?;
        sqlx::query("DELETE FROM media_entry WHERE id = ?")
            .bind(id)
            .execute(pool)
            .await
            .map_err(err)?;
    }
    Ok(())
}

/// Copy the movies and shows of the chosen server libraries into a video
/// library — the first sync and every refresh. Returns notes for the
/// person: what was left out, and why.
pub async fn sync(
    app: &tauri::AppHandle,
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    cancel: &AtomicBool,
    client: &jellyfin::Client,
    views: &[(String, String, String)],
) -> Result<Vec<String>, String> {
    let report = |label: &str, phase: &str, done: usize, total: usize| {
        crate::commands::emit_scan_progress_phased(app, library_id, label, phase, done, total)
    };
    let warnings = sync_with(&report, pool, library_id, cache_base, cancel, client, views).await?;
    // What the account has watched comes with the catalogue. A failure
    // here doesn't undo the refresh; the marks are read again whenever the
    // library is opened.
    match crate::watch_sync::pull(pool, library_id).await {
        Ok(true) => {
            use tauri::Emitter;
            let _ = app.emit("watch-marks-changed", ());
        }
        Ok(false) => {}
        Err(e) => eprintln!("watch: marks not read after the refresh: {e}"),
    }
    Ok(warnings)
}

pub(crate) async fn sync_with(
    report: Progress<'_>,
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    cancel: &AtomicBool,
    client: &jellyfin::Client,
    views: &[(String, String, String)],
) -> Result<Vec<String>, String> {
    let cancelled = || cancel.load(Ordering::SeqCst);
    let mut warnings: Vec<String> = Vec::new();
    report("", "fetch", 0, 0);

    let mut total = 0usize;
    for (view_id, _, _) in views {
        total += client.count(view_id, "Movie,Series,Season,Episode").await?.max(0) as usize;
    }
    let mut items: Vec<Item> = Vec::new();
    let mut read = 0usize;
    let mut ids: HashSet<String> = HashSet::new();
    for (view_id, view_name, _) in views {
        for (kinds, fields) in [("Movie,Series", ENTRY_FIELDS), ("Season,Episode", EPISODE_FIELDS)] {
            let before = read;
            let page = client
                .all_items(view_id, kinds, fields, false, |done, _| {
                    report(view_name, "fetch", before + done, total.max(before + done))
                })
                .await?;
            read += page.len();
            items.extend(page.into_iter().filter(|i| !i.id.is_empty() && ids.insert(i.id.clone())));
            if cancelled() {
                return Err("Sync cancelled".to_string());
            }
        }
        // Files the server couldn't call a movie or an episode sit in the
        // library as plain videos. Nothing here guesses what they are.
        let plain = client.count(view_id, "Video").await.unwrap_or(0);
        if plain > 0 {
            warnings.push(format!(
                "{plain} video{} in “{view_name}” {} labelled neither movie nor episode on the server, so {} left out. Identify {} in Jellyfin and refresh.",
                if plain == 1 { "" } else { "s" },
                if plain == 1 { "is" } else { "are" },
                if plain == 1 { "it was" } else { "they were" },
                if plain == 1 { "it" } else { "them" },
            ));
        }
    }

    let mut plan = plan(library_id, cache_base, &items, &mut warnings);
    drop(items);

    // A server that answers with nothing (mid-restart, mid-scan, the wrong
    // account) must not read as "everything was deleted".
    if plan.entries.is_empty() {
        let have: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM media_entry_full WHERE library_id = ? AND entry_type IN ('movie', 'show')",
        )
        .bind(library_id)
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())?;
        if have > 0 {
            return Err(format!(
                "{} returned no movies or shows, so nothing was changed. If it is still scanning, try again when it finishes.",
                client.host()
            ));
        }
    }

    fetch_pictures(report, client, cache_base, cancel, &mut plan.entries).await?;
    build(report, pool, library_id, cache_base, cancel, &plan, &mut warnings).await?;
    Ok(warnings)
}

/// What plays a movie of a server library: the locator of its server item.
pub async fn movie_locator(pool: &SqlitePool, library_id: &str, entry_id: i64) -> Result<String, String> {
    let remote_id: Option<String> = sqlx::query_scalar("SELECT remote_id FROM remote_entry WHERE entry_id = ?")
        .bind(entry_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
    remote_id
        .map(|id| locator(library_id, &id))
        .ok_or_else(|| "This movie is no longer on the server. Refresh the library.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(json: serde_json::Value) -> Vec<Item> {
        serde_json::from_value(json).unwrap()
    }

    fn catalogue() -> serde_json::Value {
        serde_json::json!([
            {"Id": "m1", "Name": "Heat", "Type": "Movie", "PremiereDate": "1995-12-15T00:00:00.0000000Z",
             "RunTimeTicks": 102000000000i64, "Overview": "A crew and a cop.", "Taglines": ["A Los Angeles crime saga"],
             "OfficialRating": "R", "Genres": ["Crime", "Drama"], "Studios": [{"Name": "Regency"}],
             "ProviderIds": {"Tmdb": "949", "Imdb": "tt0113277"},
             "People": [
                {"Name": "Al Pacino", "Role": "Vincent Hanna", "Type": "Actor"},
                {"Name": "Robert De Niro", "Role": "Neil McCauley", "Type": "Actor"},
                {"Name": "Al Pacino", "Role": "Himself", "Type": "GuestStar"},
                {"Name": "Michael Mann", "Type": "Director"},
                {"Name": "Michael Mann", "Type": "Writer"},
                {"Name": "Elliot Goldenthal", "Type": "Composer"}
             ]},
            {"Id": "m2", "Name": "Missing Movie", "Type": "Movie", "LocationType": "Virtual"},
            {"Id": "sh1", "Name": "The Wire", "Type": "Series", "OfficialRating": "TV-MA", "Genres": ["Crime"],
             "People": [{"Name": "Dominic West", "Role": "McNulty", "Type": "Actor"}, {"Name": "David Simon", "Type": "Creator"}]},
            {"Id": "se1", "Name": "Season 1", "Type": "Season", "SeriesId": "sh1", "IndexNumber": 1, "Overview": "The first."},
            {"Id": "se1b", "Name": "Season 1 (again)", "Type": "Season", "SeriesId": "sh1", "IndexNumber": 1},
            {"Id": "se9", "Name": "Season 9", "Type": "Season", "SeriesId": "sh1", "IndexNumber": 9},
            {"Id": "e1", "Name": "The Target", "Type": "Episode", "SeriesId": "sh1", "SeasonId": "se1", "IndexNumber": 1,
             "ParentIndexNumber": 1, "RunTimeTicks": 37200000000i64, "PremiereDate": "2002-06-02T00:00:00.0000000Z"},
            {"Id": "e2", "Name": "The Detail", "Type": "Episode", "SeriesId": "sh1", "SeasonId": "se1b", "IndexNumber": 2,
             "IndexNumberEnd": 3},
            {"Id": "e2x", "Name": "The Detail (copy)", "Type": "Episode", "SeriesId": "sh1", "SeasonId": "se1", "IndexNumber": 2},
            {"Id": "e3", "Name": "Loose Special", "Type": "Episode", "SeriesId": "sh1", "ParentIndexNumber": 0, "IndexNumber": 1},
            {"Id": "e4", "Name": "Nowhere", "Type": "Episode", "SeriesId": "sh1"},
            {"Id": "e5", "Name": "Not Aired", "Type": "Episode", "SeriesId": "sh1", "SeasonId": "se9", "IndexNumber": 1,
             "LocationType": "Virtual"},
            {"Id": "e6", "Name": "Orphan", "Type": "Episode", "SeriesId": "gone"}
        ])
    }

    #[test]
    fn details_keep_what_the_app_shows() {
        let all = items(catalogue());
        let d = details(&all[0]);
        assert_eq!(d.title, "Heat");
        assert_eq!(d.release_date.as_deref(), Some("1995-12-15"));
        assert_eq!(d.runtime, Some(170));
        assert_eq!(d.tagline.as_deref(), Some("A Los Angeles crime saga"));
        assert_eq!((d.tmdb_id.as_deref(), d.imdb_id.as_deref()), (Some("949"), Some("tt0113277")));
        assert_eq!(d.rating.as_deref(), Some("R"));
        assert_eq!(d.genres, vec!["Crime", "Drama"]);
        assert_eq!(d.studios, vec!["Regency"]);
        assert_eq!(d.directors, vec!["Michael Mann"]);
        assert_eq!(d.composers, vec!["Elliot Goldenthal"]);
        assert_eq!(
            d.cast,
            vec![
                ("Al Pacino".to_string(), Some("Vincent Hanna / Himself".to_string())),
                ("Robert De Niro".to_string(), Some("Neil McCauley".to_string())),
            ]
        );
    }

    #[test]
    fn a_show_is_filed_as_the_server_files_it() {
        let all = items(catalogue());
        let mut warnings = Vec::new();
        let plan = plan("lib", Path::new("C:/cache"), &all, &mut warnings);
        assert_eq!(plan.entries.len(), 2, "a movie the server has no file for is not library content");
        assert_eq!((plan.entries[0].folder.as_str(), plan.entries[0].is_show), ("srv-m1", false));
        assert_eq!(plan.entries[0].poster, Picture::None);
        assert!(plan.entries[1].is_show);

        let seasons = &plan.shows["sh1"];
        // Season 9 has nothing to play; the two "Season 1" items are one.
        assert_eq!(
            seasons.iter().map(|s| (s.number, s.title.as_str())).collect::<Vec<_>>(),
            vec![(Some(0), "Specials"), (Some(1), "Season 1"), (None, "Unknown season")]
        );
        let one = &seasons[1];
        assert_eq!(one.folder, "srv-se1");
        assert_eq!(one.plot.as_deref(), Some("The first."));
        // Two items with episode number 2: both are kept, side by side.
        assert_eq!(
            one.episodes.iter().map(|e| e.title.as_str()).collect::<Vec<_>>(),
            vec!["The Target", "The Detail", "The Detail (copy)"]
        );
        assert_eq!(one.episodes[0].locator, "wrsrv://lib/e1");
        assert_eq!(one.episodes[0].runtime, Some(62));
        assert_eq!(one.episodes[0].release_date.as_deref(), Some("2002-06-02"));
        assert_eq!((one.episodes[1].number, one.episodes[1].number_end), (Some(2), Some(3)));
        assert_eq!(seasons[0].folder, "srv-sh1-s0");
        assert_eq!(seasons[2].episodes[0].title, "Nowhere");
        assert_eq!((one.episodes[2].number, one.episodes[2].number_end), (Some(2), None));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].starts_with("1 episode on the server belongs to no show"));
    }

    /// A show kept in a folder the server took for a season ("old"): every
    /// episode sits in that one unnumbered season item but knows its own
    /// season. Filed by the item, the show collapsed into one season and
    /// lost every episode number it had twice.
    #[test]
    fn an_episode_is_filed_under_its_own_season_number() {
        let all = items(serde_json::json!([
            {"Id": "sh", "Name": "The Office", "Type": "Series"},
            {"Id": "old", "Name": "old", "Type": "Season", "SeriesId": "sh"},
            {"Id": "s3", "Name": "Season 3", "Type": "Season", "SeriesId": "sh", "IndexNumber": 3, "Overview": "Third."},
            {"Id": "a", "Name": "Gay Witch Hunt", "Type": "Episode", "SeriesId": "sh", "SeasonId": "old",
             "ParentIndexNumber": 3, "IndexNumber": 1},
            {"Id": "b", "Name": "Gossip", "Type": "Episode", "SeriesId": "sh", "SeasonId": "old",
             "ParentIndexNumber": 6, "IndexNumber": 1},
            {"Id": "c", "Name": "A Newer Copy", "Type": "Episode", "SeriesId": "sh", "SeasonId": "s3",
             "ParentIndexNumber": 3, "IndexNumber": 1},
            {"Id": "d", "Name": "Webisode", "Type": "Episode", "SeriesId": "sh", "SeasonId": "old", "IndexNumber": 1}
        ]));
        let mut warnings = Vec::new();
        let plan = plan("lib", Path::new("C:/cache"), &all, &mut warnings);
        let seasons = &plan.shows["sh"];
        assert_eq!(
            seasons.iter().map(|s| (s.number, s.title.as_str())).collect::<Vec<_>>(),
            vec![(Some(3), "Season 3"), (Some(6), "Season 6"), (None, "old")]
        );
        // Season 3 keeps its own item's details and both episode 1s, the
        // one the server also files there first.
        assert_eq!(seasons[0].plot.as_deref(), Some("Third."));
        assert_eq!(
            seasons[0].episodes.iter().map(|e| e.title.as_str()).collect::<Vec<_>>(),
            vec!["A Newer Copy", "Gay Witch Hunt"]
        );
        assert_eq!(seasons[1].episodes[0].title, "Gossip");
        // An episode with no season number of its own stays where the server has it.
        assert_eq!(seasons[2].episodes[0].title, "Webisode");
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    /// Episodes that share a number are all kept, and nothing is said
    /// about it: the server lists them all too.
    #[test]
    fn repeated_episode_numbers_are_all_kept() {
        let mut list = vec![
            serde_json::json!({"Id": "a", "Name": "Show A", "Type": "Series"}),
            serde_json::json!({"Id": "b", "Name": "Show B", "Type": "Series"}),
        ];
        for (show, copies) in [("a", 3), ("b", 2)] {
            for copy in 0..copies {
                list.push(serde_json::json!({
                    "Id": format!("{show}{copy}"), "Name": "Pilot", "Type": "Episode", "SeriesId": show,
                    "ParentIndexNumber": 1, "IndexNumber": 1
                }));
            }
        }
        let all = items(serde_json::Value::Array(list));
        let mut warnings = Vec::new();
        let plan = plan("lib", Path::new("C:/cache"), &all, &mut warnings);
        assert_eq!(plan.shows["a"][0].episodes.len(), 3);
        assert_eq!(plan.shows["b"][0].episodes.len(), 2);
        // Same name and number: the server's id settles the order, so a
        // resync never shuffles them.
        assert_eq!(
            plan.shows["a"][0].episodes.iter().map(|e| e.locator.as_str()).collect::<Vec<_>>(),
            vec!["wrsrv://lib/a0", "wrsrv://lib/a1", "wrsrv://lib/a2"]
        );
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    /// The build against a REAL sqlite database: a catalogue lands as
    /// movies, shows, seasons, episodes, people and pictures; a second
    /// sync changes rows IN PLACE (ids survive, so watch history does),
    /// and sweeps what the server no longer has.
    #[tokio::test]
    async fn a_video_catalogue_builds_then_resyncs_in_place() {
        let dir = std::env::temp_dir().join(format!("wr-remote-video-test-{}", std::process::id()));
        let pool = crate::remote::tests::test_library(&dir, crate::remote::SOURCE_JELLYFIN, "video").await;
        let cancel = AtomicBool::new(false);
        let quiet: Progress = &|_, _, _, _| {};

        // The picture fetch puts a poster's bytes into the entry's cache.
        let covers = dir.join("srv-m1").join("covers");
        std::fs::create_dir_all(&covers).unwrap();
        image::RgbImage::new(4, 6).save(covers.join("tagA.png")).unwrap();
        let mut first = catalogue();
        first[0]["ImageTags"] = serde_json::json!({"Primary": "tagA"});

        let mut warnings = Vec::new();
        let planned = plan("lib1", &dir, &items(first.clone()), &mut warnings);
        assert!(matches!(planned.entries[0].poster, Picture::Have { .. }));
        build(quiet, &pool, "lib1", &dir, &cancel, &planned, &mut warnings).await.unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");

        let movie: (i64, String, String, Option<String>, Option<i64>, Option<String>) = sqlx::query_as(
            "SELECT m.id, m.title, m.folder_path, m.release_date, m.runtime,
                    (SELECT name FROM maturity_rating WHERE id = m.maturity_rating_id) FROM movie m",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((movie.1.as_str(), movie.2.as_str()), ("Heat", "srv-m1"));
        assert_eq!((movie.3.as_deref(), movie.4, movie.5.as_deref()), (Some("1995-12-15"), Some(170), Some("R")));
        assert_eq!(movie_locator(&pool, "lib1", movie.0).await.unwrap(), "wrsrv://lib1/m1");
        let cast: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT p.name, c.role FROM movie_cast c JOIN person p ON p.id = c.person_id ORDER BY c.sort_order",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(cast.len(), 2);
        assert_eq!(cast[0], ("Al Pacino".to_string(), Some("Vincent Hanna / Himself".to_string())));
        let count = |sql: &'static str| {
            let pool = pool.clone();
            async move { sqlx::query_scalar::<_, i64>(sql).fetch_one(&pool).await.unwrap() }
        };
        assert_eq!(count("SELECT COUNT(*) FROM movie_director").await, 1);
        assert_eq!(count("SELECT COUNT(*) FROM movie_composer").await, 1);
        assert_eq!(count("SELECT COUNT(*) FROM movie_genre").await, 2);
        assert_eq!(count("SELECT COUNT(*) FROM show_creator").await, 1);
        assert_eq!(count("SELECT COUNT(*) FROM person").await, 6);
        assert_eq!(count("SELECT COUNT(*) FROM cached_images WHERE entry_folder_path = 'srv-m1' AND image_type = 'cover'").await, 1);
        let (show_id,): (i64,) = sqlx::query_as("SELECT id FROM show WHERE title = 'The Wire'").fetch_one(&pool).await.unwrap();
        let episodes: Vec<(i64, String, Option<i64>, Option<i64>, String)> = sqlx::query_as(
            "SELECT e.id, e.title, s.season_number, e.episode_number, e.file_path FROM episode e
             JOIN season s ON s.id = e.season_id ORDER BY e.file_path",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(episodes.len(), 5);
        assert_eq!(episodes[0], (episodes[0].0, "The Target".to_string(), Some(1), Some(1), "wrsrv://lib1/e1".to_string()));
        // Season 1 holds two episode 2s, each its own row.
        assert_eq!(
            (episodes[1].2, episodes[1].3, episodes[1].4.as_str()),
            (Some(1), Some(2), "wrsrv://lib1/e2")
        );
        assert_eq!(
            (episodes[2].1.as_str(), episodes[2].2, episodes[2].3, episodes[2].4.as_str()),
            ("The Detail (copy)", Some(1), Some(2), "wrsrv://lib1/e2x")
        );
        assert_eq!(count("SELECT COUNT(*) FROM season").await, 3);

        // Second sync: the movie was retitled and lost its poster; in the
        // show, two episodes swapped numbers, one moved to a new season,
        // and the specials are gone.
        let mut second = catalogue();
        second[0]["Name"] = "Heat (Director's Cut)".into();
        second[6]["IndexNumber"] = 2.into(); // e1
        second[7]["IndexNumber"] = 1.into(); // e2
        second[7]["IndexNumberEnd"] = serde_json::Value::Null;
        second[8]["LocationType"] = "Virtual".into(); // the duplicate episode is gone
        second[9]["LocationType"] = "Virtual".into(); // so is the special
        second[10]["ParentIndexNumber"] = 2.into(); // "Nowhere" now sits in season 2
        let mut warnings = Vec::new();
        let planned = plan("lib1", &dir, &items(second), &mut warnings);
        build(quiet, &pool, "lib1", &dir, &cancel, &planned, &mut warnings).await.unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");

        let again: (i64, String) = sqlx::query_as("SELECT id, title FROM movie").fetch_one(&pool).await.unwrap();
        assert_eq!(again, (movie.0, "Heat (Director's Cut)".to_string()), "a movie keeps its row across syncs");
        assert_eq!(count("SELECT COUNT(*) FROM cached_images").await, 0, "a poster the server dropped goes");
        assert!(!covers.join("tagA.png").exists());
        assert_eq!(count("SELECT COUNT(*) FROM person").await, 6, "people are found again, not made again");
        let (show_again,): (i64,) = sqlx::query_as("SELECT id FROM show").fetch_one(&pool).await.unwrap();
        assert_eq!(show_again, show_id);
        let after: Vec<(i64, String, Option<i64>, Option<i64>, String)> = sqlx::query_as(
            "SELECT e.id, e.title, s.season_number, e.episode_number, e.file_path FROM episode e
             JOIN season s ON s.id = e.season_id ORDER BY e.file_path",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            after,
            vec![
                (episodes[0].0, "The Target".to_string(), Some(1), Some(2), "wrsrv://lib1/e1".to_string()),
                (episodes[1].0, "The Detail".to_string(), Some(1), Some(1), "wrsrv://lib1/e2".to_string()),
                (episodes[4].0, "Nowhere".to_string(), Some(2), None, "wrsrv://lib1/e4".to_string()),
            ],
            "episodes keep their rows through a renumbering and a move"
        );
        let seasons: Vec<(Option<i64>,)> =
            sqlx::query_as("SELECT season_number FROM season ORDER BY season_number").fetch_all(&pool).await.unwrap();
        assert_eq!(seasons, vec![(Some(1),), (Some(2),)]);

        // Third sync: the server has only the show now.
        let only_show: Vec<Item> = items(catalogue()).into_iter().filter(|i| i.id != "m1").collect();
        let mut warnings = Vec::new();
        let planned = plan("lib1", &dir, &only_show, &mut warnings);
        build(quiet, &pool, "lib1", &dir, &cancel, &planned, &mut warnings).await.unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM movie").await, 0);
        assert_eq!(count("SELECT COUNT(*) FROM remote_entry").await, 1);
        assert!(!dir.join("srv-m1").exists(), "a swept entry's picture cache goes with it");
        assert_eq!(count("SELECT COUNT(*) FROM show").await, 1);

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A playlist item is a movie or an EPISODE. A show or a season goes in
    /// as its episodes, in play order; what is already there is left out
    /// unless repeats are asked for; a server playlist's copy points at
    /// movies and episodes alike; an item goes when what it points at does.
    #[tokio::test]
    async fn a_playlist_holds_movies_and_episodes() {
        use crate::commands::{add_playlist_targets, PlaylistAddReport, PlaylistTarget};
        use crate::remote::LinkTarget;

        let dir = std::env::temp_dir().join(format!("wr-remote-video-playlist-test-{}", std::process::id()));
        let pool = crate::remote::tests::test_library(&dir, crate::remote::SOURCE_JELLYFIN, "video").await;
        let cancel = AtomicBool::new(false);
        let quiet: Progress = &|_, _, _, _| {};
        let mut warnings = Vec::new();
        let planned = plan("lib1", &dir, &items(catalogue()), &mut warnings);
        build(quiet, &pool, "lib1", &dir, &cancel, &planned, &mut warnings).await.unwrap();

        let (movie,): (i64,) = sqlx::query_as("SELECT id FROM movie").fetch_one(&pool).await.unwrap();
        let (show,): (i64,) = sqlx::query_as("SELECT id FROM show").fetch_one(&pool).await.unwrap();
        let (season_one,): (i64,) =
            sqlx::query_as("SELECT id FROM season WHERE season_number = 1").fetch_one(&pool).await.unwrap();
        let episode = |item: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>("SELECT id FROM episode WHERE file_path = ?")
                    .bind(format!("wrsrv://lib1/{item}"))
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        let (e1, e2, e2x, e3, e4) =
            (episode("e1").await, episode("e2").await, episode("e2x").await, episode("e3").await, episode("e4").await);

        // The server's ids: the movie is an entry, each episode an episode,
        // and the show itself is nothing a playlist holds.
        let targets = crate::remote::tests::remote_targets(&pool, "lib1").await;
        assert_eq!(targets.len(), 6, "{targets:?}");
        assert_eq!(targets["m1"], LinkTarget::Entry(movie));
        assert_eq!(targets["e2x"], LinkTarget::Episode(e2x));
        assert!(!targets.contains_key("sh1"));

        // A playlist of the app's own.
        sqlx::query("INSERT INTO media_playlist (library_id, title, sort_title, sort_order) VALUES ('lib1', 'Mine', 'mine', 1)")
            .execute(&pool)
            .await
            .unwrap();
        let (mine,): (i64,) = sqlx::query_as("SELECT id FROM media_playlist WHERE title = 'Mine'").fetch_one(&pool).await.unwrap();
        let held = |playlist: i64| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (Option<i64>, Option<i64>)>(
                    "SELECT target_entry_id, target_episode_id FROM media_link WHERE parent_playlist_id = ? ORDER BY sort_order",
                )
                .bind(playlist)
                .fetch_all(&pool)
                .await
                .unwrap()
            }
        };
        let ep = |id: i64| (None, Some(id));

        // An episode, the movie, then the whole show: the episode already
        // there is left out, the rest follow in play order — season 1 by
        // number (both episode 2s), the specials, then the unnumbered.
        let asked = [
            PlaylistTarget::Episode { id: e2 },
            PlaylistTarget::Entry { id: movie },
            PlaylistTarget::Show { id: show },
        ];
        assert_eq!(
            add_playlist_targets(&pool, mine, &asked, false).await,
            Ok(PlaylistAddReport { asked: 7, added: 6, skipped: 1 })
        );
        assert_eq!(held(mine).await, vec![ep(e2), (Some(movie), None), ep(e1), ep(e2x), ep(e3), ep(e4)]);

        // The show's entry stands for its episodes too; all are held.
        assert_eq!(
            add_playlist_targets(&pool, mine, &[PlaylistTarget::Entry { id: show }], false).await,
            Ok(PlaylistAddReport { asked: 5, added: 0, skipped: 5 })
        );
        // A season again, repeats wanted: its three go on the end.
        assert_eq!(
            add_playlist_targets(&pool, mine, &[PlaylistTarget::Season { id: season_one }], true).await,
            Ok(PlaylistAddReport { asked: 3, added: 3, skipped: 0 })
        );
        assert_eq!(held(mine).await[6..], [ep(e1), ep(e2), ep(e2x)]);
        // Nothing of another library's, and nothing that isn't there.
        assert!(add_playlist_targets(&pool, mine, &[PlaylistTarget::Episode { id: 999_999 }], false).await.is_err());

        // A server playlist's copy: a movie between two episodes, and a
        // place holding something this library doesn't have.
        let mirrored = crate::remote::tests::mirrored_playlist(
            &pool,
            "lib1",
            &[("p1", "e1"), ("p2", "M1"), ("p3", "elsewhere"), ("p4", "e2")],
        )
        .await;
        assert_eq!(held(mirrored).await, vec![ep(e1), (Some(movie), None), ep(e2)]);

        // An episode that leaves the library takes its items with it.
        sqlx::query("DELETE FROM episode WHERE id = ?").bind(e1).execute(&pool).await.unwrap();
        assert_eq!(held(mirrored).await, vec![(Some(movie), None), ep(e2)]);
        assert_eq!(held(mine).await.len(), 7);

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
