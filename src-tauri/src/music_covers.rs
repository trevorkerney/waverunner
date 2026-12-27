//! The covers of a music entry: which pictures it pools, in what order, and
//! the copies of them in the app's cache.
//!
//! An album's pictures come from two places in the (read-only) media
//! folders: image files, and the pictures in its files' tags. Both reach the
//! covers menu; the FIRST of them is what the album shows until the user
//! picks one. That order (cover_place) is worked out here, at scan time,
//! where a picture's folder, release and tag label are known. A filename
//! alone doesn't say: "Back.jpg" sorts before "Front.jpg".

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use lofty::file::{TaggedFile, TaggedFileExt};
use lofty::picture::PictureType;
use lofty::probe::Probe;
use sqlx::SqlitePool;

use crate::music::{album_artist_of, album_title_of, image_files_in, ScannedAlbum};

// ---------------------------------------------------------------------------
// Pictures in tags
// ---------------------------------------------------------------------------

/// What a picture in a file's tags is of, by its own label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PictureKind {
    Front,
    /// Artist, band, illustration, or not said.
    Other,
    /// Back cover, booklet page, the disc itself, a file icon.
    Back,
}

/// One picture in a file's tags, as the scan notes it. The bytes stay in the
/// file: the hash finds them again, and makes one picture of the copy every
/// track of an album usually carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagPicture {
    pub hash: u64,
    pub len: usize,
    pub kind: PictureKind,
    pub ext: &'static str,
}

fn picture_hash(bytes: &[u8]) -> u64 {
    xxhash_rust::xxh3::xxh3_64(bytes)
}

/// The cache file's extension for a picture's bytes. None = not a picture
/// (a tag can hold a link in place of one).
fn picture_ext(bytes: &[u8]) -> Option<&'static str> {
    use image::ImageFormat::*;
    match image::guess_format(bytes).ok()? {
        Jpeg => Some("jpg"),
        Png => Some("png"),
        Gif => Some("gif"),
        WebP => Some("webp"),
        Bmp => Some("bmp"),
        Tiff => Some("tiff"),
        Avif => Some("avif"),
        _ => None,
    }
}

/// Every different picture in a file's tags.
pub fn tag_pictures(tagged: &TaggedFile) -> Vec<TagPicture> {
    let mut out: Vec<TagPicture> = Vec::new();
    // Whether the first picture says what it is of.
    let mut labelled = false;
    for pic in tagged.tags().iter().flat_map(|t| t.pictures()) {
        let Some(ext) = picture_ext(pic.data()) else { continue };
        let hash = picture_hash(pic.data());
        if out.iter().any(|p| p.hash == hash) {
            continue;
        }
        let kind = match pic.pic_type() {
            PictureType::CoverFront => PictureKind::Front,
            PictureType::CoverBack
            | PictureType::Leaflet
            | PictureType::Media
            | PictureType::Icon
            | PictureType::OtherIcon => PictureKind::Back,
            _ => PictureKind::Other,
        };
        if out.is_empty() {
            labelled = !matches!(pic.pic_type(), PictureType::Other | PictureType::Undefined(_));
        }
        out.push(TagPicture { hash, len: pic.data().len(), kind, ext });
    }
    // Plenty of taggers never label the one picture they write.
    if let [only] = out.as_mut_slice() {
        if !labelled {
            only.kind = PictureKind::Front;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// What an entry pools, and in what order
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum CoverSource {
    File(PathBuf),
    /// A picture in this audio file's tags.
    Tag { audio: PathBuf, picture: TagPicture },
}

/// How likely a picture is to be the cover; the lowest is shown first.
const NAMED_FRONT: u8 = 0;
const TAG_FRONT: u8 = 1;
const OTHER_FILE: u8 = 2;
const TAG_OTHER: u8 = 3;
const NOT_THE_FRONT: u8 = 4;

/// One picture an entry pools. The list's order is the order they are shown.
#[derive(Debug, Clone)]
pub(crate) struct PooledCover {
    /// Its name in the cache, which also says whose it is: another release's
    /// is prefixed with that release's folder name.
    name: String,
    src: CoverSource,
    rank: u8,
    /// The release it belongs to. None = art from a folder above the album,
    /// or not an album's at all.
    release: Option<usize>,
}

impl PooledCover {
    fn from_tags(&self) -> bool {
        matches!(self.src, CoverSource::Tag { .. })
    }
}

/// Lowercase words: split at anything that isn't a letter or a digit, where
/// letters meet digits, and at the capitals of "FrontCover".
fn words(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut prev: Option<char> = None;
    for c in s.chars() {
        if c.is_alphanumeric() {
            let joined = prev.is_some_and(|p| {
                p.is_alphanumeric()
                    && p.is_numeric() == c.is_numeric()
                    && !(p.is_lowercase() && c.is_uppercase())
            });
            if !joined {
                out.push(String::new());
            }
            if let Some(word) = out.last_mut() {
                word.extend(c.to_lowercase());
            }
        }
        prev = Some(c);
    }
    out
}

/// Drop every run of two or more words the name shares with `known`.
fn drop_shared(mut name: Vec<String>, known: &[String]) -> Vec<String> {
    loop {
        let mut best = (0, 0);
        for i in 0..name.len() {
            for j in 0..known.len() {
                let run = name[i..].iter().zip(&known[j..]).take_while(|(a, b)| a == b).count();
                if run > best.1 {
                    best = (i, run);
                }
            }
        }
        if best.1 < 2 {
            return name;
        }
        name.drain(best.0..best.0 + best.1);
    }
}

/// How likely an image file is to be the front, by its name. `known` is what
/// the album is called (its title, artist and folder), set aside first:
/// "AC-DC - Back In Black.jpg" is no back cover. A name that is nothing BUT
/// the album's is its cover. Words for something else are checked before
/// words for the front, so "back cover" is the back it is.
fn cover_name_rank(name: &str, known: &[String]) -> u8 {
    const ELSE: [&str; 16] = [
        "booklet", "scan", "back", "rear", "reverse", "inlay", "tray", "obi", "foto", "photo",
        "page", "matrix", "inside", "digipak", "digipack", "leaflet",
    ];
    const FRONT: [&str; 4] = ["cover", "front", "folder", "album"];
    // Run into another of these words: "backcover", "bookletpage".
    const RUN_INTO: [&str; 10] =
        ["cover", "front", "folder", "card", "tray", "inlay", "page", "booklet", "scan", "art"];

    let stem = Path::new(name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let all = words(&stem);
    let named_after = known.iter().any(|k| !all.is_empty() && words(k) == all);
    // The longest first: the title alone would leave "AC-DC … Back" sharing
    // a run with the artist and title together.
    let mut known: Vec<Vec<String>> = known.iter().map(|k| words(k)).collect();
    known.sort_by_key(|k| std::cmp::Reverse(k.len()));
    let left = known.iter().fold(all, |left, k| drop_shared(left, k));

    let is_else = left.iter().any(|w| {
        ELSE.iter().any(|e| {
            w.as_str() == *e
                || w.strip_suffix('s') == Some(*e)
                || (w.contains(e) && RUN_INTO.iter().any(|r| r != e && w.contains(r)))
        })
    });
    if named_after {
        return NAMED_FRONT;
    }
    if is_else {
        return NOT_THE_FRONT;
    }
    // Windows Media Player's 75-pixel copies.
    if left.iter().any(|w| w.contains("small") || w.starts_with("thumb")) {
        return OTHER_FILE;
    }
    if left.iter().any(|w| FRONT.iter().any(|f| w.starts_with(f) || w.ends_with(f))) {
        return NAMED_FRONT;
    }
    let only_a_year =
        |w: &String| w.len() == 4 && w.parse::<u16>().is_ok_and(|y| (1900..2100).contains(&y));
    if left.iter().all(only_a_year) {
        return NAMED_FRONT;
    }
    OTHER_FILE
}

/// Loose images in `dir` PLUS anything in its `covers/` subfolder (the same
/// convention video entries use; matched case-insensitively so "Covers"
/// works on case-sensitive filesystems too), first filename occurrence wins.
fn folder_cover_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let covers_dirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .map(|n| n.to_string_lossy().eq_ignore_ascii_case("covers"))
                    .unwrap_or(false)
        })
        .collect();

    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for p in image_files_in(dir)
        .into_iter()
        .chain(covers_dirs.iter().flat_map(|d| image_files_in(d)))
    {
        if let Some(name) = p.file_name().map(|n| n.to_string_lossy().to_string()) {
            if !out.iter().any(|(existing, _)| *existing == name) {
                out.push((name, p));
            }
        }
    }
    out
}

fn leaf_of(dir: &Path) -> Option<String> {
    dir.file_name().map(|n| n.to_string_lossy().to_string())
}

/// The image files of one folder, as pooled covers.
fn files_of(dir: &Path, prefix: Option<&str>, known: &[String], release: Option<usize>) -> Vec<PooledCover> {
    folder_cover_files(dir)
        .into_iter()
        .map(|(name, path)| PooledCover {
            rank: cover_name_rank(&name, known),
            name: match prefix {
                Some(p) => format!("{p}_{name}"),
                None => name,
            },
            src: CoverSource::File(path),
            release,
        })
        .collect()
}

fn add(out: &mut Vec<PooledCover>, cover: PooledCover) {
    if !out.iter().any(|c| c.name == cover.name) {
        out.push(cover);
    }
}

/// Cap the FILES a card pools (and therefore decodes + thumbnails at build
/// time): a rip shipping its whole booklet as 148 numbered scans took minutes
/// to build and buried the cover. Sort by rank (stable, so the
/// default-release-first folder order breaks ties), keep every file named as
/// the front no matter what, and fill to the cap with the rest in order — a
/// folder of nothing but booklet scans still yields its first pages rather
/// than a blank card. Files past the cap stay on disk untouched; they're
/// just not cached. Pictures from tags are few, and all kept.
const MAX_POOLED_FILES: usize = 12;
fn rank_and_cap(mut list: Vec<PooledCover>) -> Vec<PooledCover> {
    list.sort_by_key(|c| c.rank);
    let mut files = 0;
    list.retain(|c| {
        if c.from_tags() {
            return true;
        }
        let keep = c.rank == NAMED_FRONT || files < MAX_POOLED_FILES;
        files += usize::from(keep);
        keep
    });
    list
}

/// The covers of a folder that is no album's: an artist's.
pub(crate) fn folder_covers(folder_abs: &Path) -> Vec<PooledCover> {
    let known: Vec<String> = leaf_of(folder_abs).into_iter().collect();
    rank_and_cap(files_of(folder_abs, None, &known, None))
}

/// The covers an album's card pools: what its folders and its files' tags
/// hold, or — for an album synced from a server — exactly the pictures the
/// sync fetched.
pub(crate) fn album_covers(album: &ScannedAlbum) -> Vec<PooledCover> {
    if let Some(files) = &album.cover_files {
        return files
            .iter()
            .map(|(name, path)| PooledCover {
                name: name.clone(),
                src: CoverSource::File(path.clone()),
                rank: NAMED_FRONT,
                release: None,
            })
            .collect();
    }
    let folder_abs = album.folder_abs.as_path();
    let title = album_title_of(album);
    let called = [title.clone(), format!("{} {title}", album_artist_of(album))];
    let known_in = |dir: &Path| -> Vec<String> {
        called.iter().cloned().chain(leaf_of(folder_abs)).chain(leaf_of(dir)).collect()
    };

    // Every release pools its art into the card, default release first so its
    // bare (unprefixed) names keep matching cover rows cached by earlier
    // builds. Art is looked for in each release's own folder AND every folder
    // its tracks actually live in — disc subfolders (CD1/CD2 rips) and
    // merged/combined-in source folders both surface through the track paths,
    // which a release-folder-only walk would miss.
    let mut order: Vec<usize> = (0..album.releases.len()).collect();
    if album.default_release < order.len() {
        let d = order.remove(album.default_release);
        order.insert(0, d);
    }
    let mut out = files_of(folder_abs, None, &known_in(folder_abs), order.first().copied());
    for idx in order {
        let release = &album.releases[idx];
        let mut folders: Vec<PathBuf> = vec![release.folder_abs.clone()];
        for t in &release.tracks {
            if let Some(parent) = t.abs.parent() {
                if !folders.iter().any(|f| f.as_path() == parent) {
                    folders.push(parent.to_path_buf());
                }
            }
        }
        for folder in &folders {
            // The album root and the default release's folder keep bare
            // filenames; everything else is prefixed with its folder name so
            // same-named art (folder.jpg everywhere) coexists in the picker
            // instead of deduping away.
            let bare = folder.as_path() == folder_abs
                || (idx == album.default_release && folder == &release.folder_abs);
            let prefix = if bare { None } else { leaf_of(folder) };
            for cover in files_of(folder, prefix.as_deref(), &known_in(folder), Some(idx)) {
                add(&mut out, cover);
            }
        }

        // Every different picture in this release's tags, once. Most albums
        // carry one, in all their tracks; where tracks have their own, the
        // one the most tracks carry comes first.
        let mut pictures: Vec<(&TagPicture, &PathBuf, usize)> = Vec::new();
        for t in &release.tracks {
            for p in &t.pictures {
                match pictures.iter_mut().find(|(q, _, _)| q.hash == p.hash) {
                    Some((q, _, count)) => {
                        *count += 1;
                        if p.kind < q.kind {
                            *q = p;
                        }
                    }
                    None => pictures.push((p, &t.abs, 1)),
                }
            }
        }
        pictures.sort_by_key(|(_, _, count)| std::cmp::Reverse(*count));
        let prefix = if idx == album.default_release { None } else { leaf_of(&release.folder_abs) };
        for (picture, audio, _) in pictures {
            let name = format!("embedded-{:016x}.{}", picture.hash, picture.ext);
            add(
                &mut out,
                PooledCover {
                    name: match &prefix {
                        Some(p) => format!("{p}_{name}"),
                        None => name,
                    },
                    src: CoverSource::Tag { audio: audio.clone(), picture: picture.clone() },
                    rank: match picture.kind {
                        PictureKind::Front => TAG_FRONT,
                        PictureKind::Other => TAG_OTHER,
                        PictureKind::Back => NOT_THE_FRONT,
                    },
                    release: Some(idx),
                },
            );
        }
    }
    let mut out = rank_and_cap(out);

    // Art ABOVE the album reaches it too (user rule: a cover applies to
    // everything beside and below it, folder-wise) — a box-set folder whose
    // front.jpg sits over per-disc album folders, or art kept at the artist
    // level. Walked nearest-first up to (not including) the library base,
    // keyed by the folder's leaf so it can't collide with the album's own
    // names, and appended AFTER the album's own art so nothing above ever
    // outranks a cover that lives with the files. Fills only the room left
    // under the cap.
    let depth = Path::new(&album.folder_rel).components().count();
    let mut above: Vec<PooledCover> = Vec::new();
    let mut ancestor = album.folder_abs.parent();
    for _ in 1..depth {
        let Some(dir) = ancestor else { break };
        let leaf = leaf_of(dir).unwrap_or_default();
        for cover in files_of(dir, Some(&leaf), &known_in(dir), None) {
            if !out.iter().any(|c| c.name == cover.name) {
                add(&mut above, cover);
            }
        }
        ancestor = dir.parent();
    }
    let room = MAX_POOLED_FILES.saturating_sub(out.iter().filter(|c| !c.from_tags()).count());
    out.extend(rank_and_cap(above).into_iter().take(room));
    out
}

// ---------------------------------------------------------------------------
// The cache
// ---------------------------------------------------------------------------

fn produce_cover_bytes(src: &CoverSource) -> Option<Vec<u8>> {
    match src {
        CoverSource::File(p) => std::fs::read(p).ok(),
        CoverSource::Tag { audio, picture } => {
            let tagged = Probe::open(audio).ok()?.read().ok()?;
            let found = tagged
                .tags()
                .iter()
                .flat_map(|t| t.pictures())
                .find(|p| p.data().len() == picture.len && picture_hash(p.data()) == picture.hash)?;
            Some(found.data().to_vec())
        }
    }
}

/// Leave out a picture from the tags that is byte for byte an image file of
/// the same release: one tile, not two. The file stays (it is the one a user
/// can see in the folder) and takes the better of the two places. Compared
/// against the cached copies, so nothing is read from the media folders.
fn drop_twins(covers: &mut Vec<PooledCover>, cache_dir: &Path) {
    let mut hashes: HashMap<String, u64> = HashMap::new();
    let mut i = 0;
    while i < covers.len() {
        let CoverSource::Tag { picture, .. } = &covers[i].src else {
            i += 1;
            continue;
        };
        let (len, hash) = (picture.len as u64, picture.hash);
        let twin = covers.iter().position(|c| {
            if c.from_tags() || c.release != covers[i].release {
                return false;
            }
            let path = cache_dir.join(&c.name);
            if std::fs::metadata(&path).map(|m| m.len()).ok() != Some(len) {
                return false;
            }
            let known = hashes.get(&c.name).copied().or_else(|| {
                let h = picture_hash(&std::fs::read(&path).ok()?);
                hashes.insert(c.name.clone(), h);
                Some(h)
            });
            known == Some(hash)
        });
        match twin {
            Some(j) if j > i => {
                let file = covers.remove(j);
                covers[i] = file;
                i += 1;
            }
            Some(_) => {
                covers.remove(i);
            }
            None => i += 1,
        }
    }
}

async fn drop_cached(
    pool: &SqlitePool,
    library_id: &str,
    entry_rel: &str,
    thumb_dir: &Path,
    filename: &str,
    cached_path: &str,
) -> Result<(), String> {
    let _ = std::fs::remove_file(cached_path);
    let _ = std::fs::remove_file(thumb_dir.join(filename));
    sqlx::query(
        "DELETE FROM cached_images WHERE library_id = ? AND entry_folder_path = ?
         AND image_type = 'cover' AND source_filename = ? AND origin = 'library'",
    )
    .bind(library_id)
    .bind(entry_rel)
    .bind(filename)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Copy one picture into the cache, with its thumbnail and its row.
async fn cache_cover(
    pool: &SqlitePool,
    library_id: &str,
    entry_rel: &str,
    cache_dir: &Path,
    thumb_dir: &Path,
    cover: &PooledCover,
) -> Result<(), String> {
    let Some(bytes) = produce_cover_bytes(&cover.src) else { return Ok(()) };
    let cached = cache_dir.join(&cover.name);
    if std::fs::write(&cached, &bytes).is_err() {
        return Ok(());
    }
    // Same undecodable-format fallback as the video pipeline (AVIF et al).
    let thumbed = image::load_from_memory(&bytes)
        .ok()
        .and_then(|img| img.thumbnail(600, 900).save(thumb_dir.join(&cover.name)).ok())
        .is_some();
    if !thumbed {
        let _ = std::fs::copy(&cached, thumb_dir.join(&cover.name));
    }
    sqlx::query(
        "INSERT OR REPLACE INTO cached_images
            (library_id, entry_folder_path, image_type, source_filename, cached_path, origin)
         VALUES (?, ?, 'cover', ?, ?, 'library')",
    )
    .bind(library_id)
    .bind(entry_rel)
    .bind(&cover.name)
    .bind(cached.to_string_lossy().to_string())
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Diff-aware cover sync for one music entry folder (mirrors the video
/// sync_cached_images_for_entry conventions: cache under <rel>/covers/ with a
/// covers_thumb/ sibling the grid loads directly).
pub(crate) async fn sync_music_covers(
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    entry_rel: &str,
    mut desired: Vec<PooledCover>,
) -> Result<(), String> {
    let cache_dir = cache_base.join(entry_rel).join("covers");
    let thumb_dir = cache_base.join(entry_rel).join("covers_thumb");

    let mut cached: HashMap<String, String> = sqlx::query_as::<_, (String, String)>(
        "SELECT source_filename, cached_path FROM cached_images
         WHERE library_id = ? AND entry_folder_path = ? AND image_type = 'cover' AND origin = 'library'",
    )
    .bind(library_id)
    .bind(entry_rel)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?
    .into_iter()
    .collect();

    let want: HashSet<&str> = desired.iter().map(|c| c.name.as_str()).collect();
    let gone: Vec<String> = cached.keys().filter(|n| !want.contains(n.as_str())).cloned().collect();
    for name in gone {
        if let Some(path) = cached.remove(&name) {
            drop_cached(pool, library_id, entry_rel, &thumb_dir, &name, &path).await?;
        }
    }

    let _ = std::fs::create_dir_all(&cache_dir);
    let _ = std::fs::create_dir_all(&thumb_dir);
    // The files first: a picture from the tags is compared to them.
    for cover in desired.iter().filter(|c| !c.from_tags() && !cached.contains_key(&c.name)) {
        cache_cover(pool, library_id, entry_rel, &cache_dir, &thumb_dir, cover).await?;
    }
    drop_twins(&mut desired, &cache_dir);
    let kept: HashSet<&str> = desired.iter().map(|c| c.name.as_str()).collect();
    for (name, path) in cached.iter().filter(|(n, _)| !kept.contains(n.as_str())) {
        drop_cached(pool, library_id, entry_rel, &thumb_dir, name, path).await?;
    }
    for cover in desired.iter().filter(|c| c.from_tags() && !cached.contains_key(&c.name)) {
        cache_cover(pool, library_id, entry_rel, &cache_dir, &thumb_dir, cover).await?;
    }

    write_places(pool, library_id, entry_rel, &desired).await
}

/// Record the order (and which pictures are from tags), writing only the
/// rows that differ.
async fn write_places(
    pool: &SqlitePool,
    library_id: &str,
    entry_rel: &str,
    covers: &[PooledCover],
) -> Result<(), String> {
    let rows: HashMap<String, (i64, Option<i64>, Option<i64>)> =
        sqlx::query_as::<_, (String, i64, Option<i64>, Option<i64>)>(
            "SELECT ci.source_filename, ci.id, cp.place, cp.from_tags
             FROM cached_images ci LEFT JOIN cover_place cp ON cp.image_id = ci.id
             WHERE ci.library_id = ? AND ci.entry_folder_path = ? AND ci.image_type = 'cover'
               AND ci.origin = 'library'",
        )
        .bind(library_id)
        .bind(entry_rel)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(name, id, place, from_tags)| (name, (id, place, from_tags)))
        .collect();
    for (i, cover) in covers.iter().enumerate() {
        // No row = the picture couldn't be read just now.
        let Some((id, place, from_tags)) = rows.get(&cover.name) else { continue };
        let now = (Some(i as i64), Some(i64::from(cover.from_tags())));
        if (*place, *from_tags) == now {
            continue;
        }
        sqlx::query(
            "INSERT INTO cover_place (image_id, place, from_tags) VALUES (?, ?, ?)
             ON CONFLICT(image_id) DO UPDATE SET place = excluded.place, from_tags = excluded.from_tags",
        )
        .bind(id)
        .bind(now.0)
        .bind(now.1)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// One cached cover of an entry.
pub(crate) struct CoverRow {
    pub filename: String,
    pub path: String,
    /// 'library', 'app' or 'fetched' as stored, or 'tags' for a picture that
    /// comes from the files' tags.
    pub origin: String,
}

/// An entry's covers in the order they are shown (every reader's one way to
/// ask). A picture with no recorded place (one added in the app, a video
/// entry's) goes by its filename, after those that have one.
pub(crate) async fn cover_rows(
    pool: &SqlitePool,
    library_id: &str,
    entry_rel: &str,
) -> Result<Vec<CoverRow>, String> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT ci.source_filename, ci.cached_path,
                CASE WHEN cp.from_tags = 1 THEN 'tags' ELSE ci.origin END
         FROM cached_images ci LEFT JOIN cover_place cp ON cp.image_id = ci.id
         WHERE ci.library_id = ? AND ci.entry_folder_path = ? AND ci.image_type = 'cover'
         ORDER BY cp.place IS NULL, cp.place, ci.source_filename",
    )
    .bind(library_id)
    .bind(entry_rel)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(filename, path, origin)| CoverRow { filename, path, origin })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music::{ScannedRelease, ScannedTrack};

    fn rank(name: &str) -> u8 {
        cover_name_rank(name, &[])
    }

    fn file(name: &str) -> PooledCover {
        PooledCover {
            name: name.to_string(),
            src: CoverSource::File(PathBuf::from(name)),
            rank: rank(name),
            release: Some(0),
        }
    }

    #[test]
    fn names_say_which_image_is_the_front() {
        for front in [
            "cover.jpg", "Folder.png", "Front.jpg", "_front.jpg", "00-cover.jpg", "FrontCover.jpg", "coverart.png",
            "cover_front.jpg", "CD - Front (Outside).jpg", "00-DJ Khaled-Major Key-2016-Front.jpg", "folder.jpg.jpg",
        ] {
            assert_eq!(rank(front), NAMED_FRONT, "{front}");
        }
        for not in [
            "back.jpg", "_back.jpg", "Back Cover.jpg", "backcover.jpg", "backfolder.jpg", "cover_reverse.jpg", "back_card.jpg", "back-in.jpg",
            "00-cover-back.jpg", "cover_back.jpg", "booklet-1.png", "Bad-25-Booklet-JP-06.jpg", "Scans01.jpg",
            "00-Future-DS2-Back-400dpi.jpg", "Front (Inside).jpg",
        ] {
            assert_eq!(rank(not), NOT_THE_FRONT, "{not}");
        }
        for unsaid in ["IMG_4412.jpg", "Photograph.jpg", "AlbumArtSmall.jpg", "thumb.jpg"] {
            assert_eq!(rank(unsaid), OTHER_FILE, "{unsaid}");
        }
    }

    /// The album's own name is set aside before its words are read.
    #[test]
    fn an_album_called_back_in_black_has_a_front() {
        let known = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let bib = known(&["Back in Black", "AC/DC Back in Black", "Back In Black (1980)"]);
        assert_eq!(cover_name_rank("AC-DC - Back In Black.jpg", &bib), NAMED_FRONT);
        assert_eq!(cover_name_rank("AC-DC - Back In Black (1980).jpg", &bib), NAMED_FRONT);
        assert_eq!(cover_name_rank("Back.jpg", &bib), NOT_THE_FRONT);
        assert_eq!(cover_name_rank("AC-DC - Back In Black - Back.jpg", &bib), NOT_THE_FRONT);
        assert_eq!(cover_name_rank("AC-DC - Back In Black 03.jpg", &bib), OTHER_FILE, "a numbered scan");
        let want = known(&["WANT", "3OH!3 WANT"]);
        assert_eq!(cover_name_rank("Want.jpg", &want), NAMED_FRONT);
    }

    /// Booklet-scan dumps must not bury the cover or blow up the build: a
    /// file named as the front always survives, the rest sort last, and the
    /// pool caps out — but a folder of ONLY scans still yields its first
    /// pages instead of a blank card.
    #[test]
    fn cover_pool_ranks_and_caps() {
        let mut list: Vec<PooledCover> = (1..=30).map(|i| file(&format!("Booklet-{i:02}.jpg"))).collect();
        list.push(file("cover.jpg"));
        let out = rank_and_cap(list);
        assert_eq!(out[0].name, "cover.jpg");
        assert_eq!(out.len(), MAX_POOLED_FILES);
        let out = rank_and_cap((1..=148).map(|i| file(&format!("Booklet-{i:03}.jpg"))).collect());
        assert_eq!(out.len(), MAX_POOLED_FILES);
        assert_eq!(out[0].name, "Booklet-001.jpg");
    }

    /// A folder of its own under the system's temp folder, gone afterwards.
    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("wr-covers-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn png(shade: u8) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(4, 4, image::Rgb([shade, shade, shade]))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    /// A silent WAV with these pictures in its tags.
    fn audio(path: &Path, pictures: &[(PictureType, Vec<u8>)]) {
        use lofty::config::WriteOptions;
        use lofty::picture::Picture;
        use lofty::tag::{Tag, TagExt, TagType};
        let data = vec![0u8; 3200];
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + data.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        for v in [1u16, 1] {
            wav.extend(v.to_le_bytes());
        }
        wav.extend(8000u32.to_le_bytes());
        wav.extend(16000u32.to_le_bytes());
        for v in [2u16, 16] {
            wav.extend(v.to_le_bytes());
        }
        wav.extend(b"data");
        wav.extend((data.len() as u32).to_le_bytes());
        wav.extend(data);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, wav).unwrap();
        let mut tag = Tag::new(TagType::Id3v2);
        for (kind, bytes) in pictures {
            tag.push_picture(Picture::from_reader(&mut bytes.as_slice()).map(|mut p| {
                p.set_pic_type(*kind);
                p
            }).unwrap());
        }
        tag.save_to_path(path, WriteOptions::default()).unwrap();
    }

    fn track(abs: PathBuf) -> ScannedTrack {
        let tagged = Probe::open(&abs).unwrap().read().unwrap();
        ScannedTrack { pictures: tag_pictures(&tagged), abs, album: "First Light".into(), ..Default::default() }
    }

    fn album(base: &Path, releases: &[(&str, Vec<PathBuf>)]) -> ScannedAlbum {
        ScannedAlbum {
            folder_rel: releases[0].0.to_string(),
            folder_abs: base.join(releases[0].0),
            releases: releases
                .iter()
                .map(|(rel, files)| ScannedRelease {
                    folder_rel: rel.to_string(),
                    folder_abs: base.join(rel),
                    tracks: files.iter().cloned().map(track).collect(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn names(covers: &[PooledCover]) -> Vec<&str> {
        covers.iter().map(|c| c.name.as_str()).collect()
    }
    fn tag_name(bytes: &[u8]) -> String {
        format!("embedded-{:016x}.png", picture_hash(bytes))
    }

    #[test]
    fn pictures_in_tags_are_pooled_once_and_placed() {
        let temp = TempDir::new("pool");
        let base = temp.0.as_path();
        let (shared, own, back) = (png(10), png(20), png(30));
        let dir = base.join("First Light");
        // Track 1 has none, track 2 its own, 3 and 4 the album's.
        audio(&dir.join("1.wav"), &[]);
        audio(&dir.join("2.wav"), &[(PictureType::CoverFront, own.clone())]);
        for n in [3, 4] {
            audio(
                &dir.join(format!("{n}.wav")),
                &[(PictureType::CoverBack, back.clone()), (PictureType::CoverFront, shared.clone())],
            );
        }
        std::fs::write(dir.join("Back.jpg"), b"b").unwrap();
        let files: Vec<PathBuf> = (1..=4).map(|n| dir.join(format!("{n}.wav"))).collect();
        let a = album(base, &[("First Light", files.clone())]);
        assert_eq!(
            names(&album_covers(&a)),
            vec![tag_name(&shared), tag_name(&own), "Back.jpg".into(), tag_name(&back)],
            "the front most tracks carry, then the rest; backs last"
        );

        // A file named as the front is shown before the tags' front.
        std::fs::write(dir.join("Front.jpg"), b"f").unwrap();
        assert_eq!(names(&album_covers(&a))[..2], ["Front.jpg".to_string(), tag_name(&shared)]);
    }

    #[test]
    fn an_unlabelled_lone_picture_is_the_front() {
        let temp = TempDir::new("label");
        let one = temp.0.join("1.wav");
        audio(&one, &[(PictureType::Other, png(1))]);
        assert_eq!(track(one).pictures[0].kind, PictureKind::Front);
        let two = temp.0.join("2.wav");
        audio(&two, &[(PictureType::Artist, png(1))]);
        assert_eq!(track(two).pictures[0].kind, PictureKind::Other);
    }

    async fn db() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for q in [
            "PRAGMA foreign_keys = ON",
            "CREATE TABLE cached_images (id INTEGER PRIMARY KEY AUTOINCREMENT, library_id TEXT NOT NULL,
                entry_folder_path TEXT NOT NULL, image_type TEXT NOT NULL, source_filename TEXT NOT NULL,
                cached_path TEXT NOT NULL, origin TEXT NOT NULL DEFAULT 'library',
                UNIQUE(library_id, entry_folder_path, image_type, source_filename))",
            crate::db::COVER_PLACE_TABLE,
        ] {
            sqlx::query(q).execute(&pool).await.unwrap();
        }
        pool
    }

    #[tokio::test]
    async fn the_menu_reads_them_in_order_and_says_which_are_from_tags() {
        let (media, app) = (TempDir::new("media"), TempDir::new("cache"));
        let (base, cache) = (media.0.as_path(), app.0.as_path());
        let pool = db().await;
        let (art, second) = (png(10), png(20));
        audio(&base.join("First Light").join("1.wav"), &[(PictureType::CoverFront, art.clone())]);
        audio(&base.join("First Light (Remaster)").join("1.wav"), &[(PictureType::CoverFront, second.clone())]);
        std::fs::write(base.join("First Light").join("Back.png"), png(99)).unwrap();
        let a = album(
            base,
            &[
                ("First Light", vec![base.join("First Light").join("1.wav")]),
                ("First Light (Remaster)", vec![base.join("First Light (Remaster)").join("1.wav")]),
            ],
        );
        let read = || async {
            cover_rows(&pool, "lib", "First Light")
                .await
                .unwrap()
                .into_iter()
                .map(|r| (r.filename, r.origin))
                .collect::<Vec<_>>()
        };
        let s = |x: &str| x.to_string();
        sync_music_covers(&pool, "lib", cache, "First Light", album_covers(&a)).await.unwrap();
        let other = format!("First Light (Remaster)_{}", tag_name(&second));
        assert_eq!(
            read().await,
            vec![(tag_name(&art), s("tags")), (other.clone(), s("tags")), (s("Back.png"), s("library"))],
            "each release's own, the other's under its folder's name"
        );
        let cached = cache.join("First Light").join("covers").join(tag_name(&art));
        assert_eq!(std::fs::read(&cached).unwrap(), art, "the picture itself");

        // The same picture as a file in the folder: the file is the one kept.
        std::fs::write(base.join("First Light").join("IMG_1.png"), &art).unwrap();
        sync_music_covers(&pool, "lib", cache, "First Light", album_covers(&a)).await.unwrap();
        assert_eq!(
            read().await,
            vec![(s("IMG_1.png"), s("library")), (other, s("tags")), (s("Back.png"), s("library"))],
        );
        assert!(!cached.exists());
        // Its place goes with it when the file does, and the tags' is back.
        std::fs::remove_file(base.join("First Light").join("IMG_1.png")).unwrap();
        sync_music_covers(&pool, "lib", cache, "First Light", album_covers(&a)).await.unwrap();
        assert_eq!(read().await[0], (tag_name(&art), s("tags")));
        let places: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cover_place").fetch_one(&pool).await.unwrap();
        assert_eq!(places, 3, "no place outlives its picture");
    }

    /// What real album folders would show, read only: COVERS_LIST names a
    /// file with one folder a line. Prints each one's covers in order.
    #[test]
    #[ignore]
    fn real_folders_in_order() {
        let list = std::fs::read_to_string(std::env::var("COVERS_LIST").unwrap()).unwrap();
        let dirs: Vec<PathBuf> = list.lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..6 {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(dir) = dirs.get(i) else { break };
                    let mut files = Vec::new();
                    crate::music::walk_audio(dir, dir, &mut files);
                    let a = ScannedAlbum {
                        folder_abs: dir.clone(),
                        releases: vec![crate::music::ScannedRelease {
                            folder_abs: dir.clone(),
                            tracks: files
                                .iter()
                                .filter_map(|(abs, rel, _)| crate::music::read_track_in_place(abs, rel).ok())
                                .collect(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    };
                    let covers: Vec<String> = album_covers(&a)
                        .iter()
                        .map(|c| format!("{}:{}", c.rank, if c.from_tags() { "TAG" } else { &c.name }))
                        .collect();
                    println!("COVERS\t{}\t{}\t{}", files.len(), dir.display(), covers.join(" | "));
                });
            }
        });
    }
}
