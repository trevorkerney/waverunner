//! Music library — tag-first scanner and browse queries.
//!
//! Tags are the source of truth, folders are discovery. The expected layout is
//! the industry-standard one (Picard/Lidarr/beets output; what Plex, Jellyfin,
//! and Navidrome read): `<music folder>/<Artist>/<Album>/…` where an album
//! folder holds loose audio files, optionally split across disc subfolders
//! (CD1, Disc 2, …) — exactly ONE release per folder. Editions live as SIBLING
//! album folders ("Kid A", "Kid A (2021 Remaster)"); a grouping pass merges
//! siblings into one album (with the version picker) when their embedded
//! MusicBrainz release-group ids prove they're the same album. No id → they
//! stay separate albums, which is exactly what the incumbents do. Title-based
//! merging is deliberately absent: stripping parentheses would fuse
//! "Weezer (Blue Album)" and "Weezer (Green Album)".
//! Terminology: our `album` = MusicBrainz "release group", our `album_release`
//! = MusicBrainz "release" (the table name dodges the RELEASE SQL keyword).
//!
//! Files that fail the tag bar (album artist/album/title/track number) are not
//! imported — they land in music_scan_issue for the user to fix in a real
//! tagger and rescan. No filename guessing. Audio in a non-disc subfolder of
//! an album is a layout violation and is reported, not guessed about.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey};
use serde::Serialize;
use sqlx::SqlitePool;
use tauri::State;

use crate::commands::{
    delete_cached_images_for_entry, generate_sort_title, is_image_file, is_media_file,
    is_scannable_dir, AUDIO_EXTENSIONS,
};
use crate::tag_fields;
use crate::AppState;

// ---------------------------------------------------------------------------
// Scanned (in-memory) shapes
// ---------------------------------------------------------------------------

/// One file as the scan sees it: the file's tags, with the user's own tag
/// layer (and what MusicBrainz said) put ON TOP before grouping — see
/// tag_fields::overlay. `tag_tier` keeps what the file said, for the store.
#[derive(Debug, Clone, Default)]
pub struct ScannedTrack {
    /// Path relative to the library base folder (matches track.file_path).
    pub rel: String,
    pub abs: PathBuf,
    /// Title tag; empty = untitled (the UI shows the file name as a
    /// display-only label — filenames are never parsed into metadata).
    pub title: String,
    pub artist: Option<String>,
    /// ALBUMARTIST tag, falling back to ARTIST; empty = artist-less.
    pub album_artist: String,
    /// ALBUM tag; empty = no album — the track imports as a loose track.
    pub album: String,
    /// None = untagged; such tracks order by filename within their container.
    pub track_number: Option<i64>,
    /// Disc number: tag first, disc-folder number as fallback, else 1.
    pub disc_number: i64,
    pub date: Option<String>,
    pub genres: Vec<String>,
    pub duration_secs: i64,
    pub codec: String,
    pub bitrate_kbps: Option<i64>,
    pub sample_rate_hz: Option<i64>,
    /// MP3 only: "cbr" | "vbr", read from the frame headers (mp3_frames).
    /// None for other codecs, or when too little parsed to say.
    pub bitrate_mode: Option<String>,
    /// DISCSUBTITLE/TSST tag — the disc's own name on multi-disc sets
    /// ("Jupiter" / "Mars"). Tag truth; user renames overlay it.
    pub disc_subtitle: Option<String>,
    /// MP3 only: a SECOND ID3v2 block sits behind the first. Editors update
    /// the first, this scanner reads the second — retags silently never
    /// take. Surfaced as a File-problems warning; fix is at the source.
    pub stacked_tags: bool,
    pub mb_recording_id: Option<String>,
    pub mb_release_id: Option<String>,
    pub mb_release_group_id: Option<String>,
    /// iTunes-style compilation flag (cpil/TCMP/COMPILATION).
    pub flag_compilation: bool,
    /// Ordered artist credits: main artist(s) first, then features (parsed
    /// from the artist tag, multi-value ARTISTS frames, and the title's
    /// "(feat. …)" parenthetical).
    pub credits: Vec<String>,
    /// Scanned from a sounds-typed base folder (ambient/rain/etc) — the
    /// album/container this lands in gets sound-marked and excluded from
    /// music surfaces. Set by scan_base from the base's type, not by tags.
    pub sound: bool,
    /// Set by apply_artist_splits when `album_artist` matched a split (user
    /// directive or ';' multi-value): the full ordered member list. The album
    /// these tracks form gets them as album_artist_credit rows; album_artist
    /// itself is rewritten to members[0] (the canonical parent). Empty = the
    /// album artist is a single artist, no credit rows written.
    pub album_artist_credits: Vec<String>,
    /// Audio-region content fingerprint ("a:…"), or full-file ("f:…") when
    /// the container couldn't be parsed. None = unreadable. A rescan HINT for
    /// identity migration (moves/renames), never identity itself.
    pub audio_hash: Option<String>,
    /// (size, mtime) captured at read time — the rescan gate: a file whose
    /// stamp is unchanged next scan reuses its stored hash instead of being
    /// re-read end to end. None = stat failed.
    pub content_size: Option<i64>,
    pub content_mtime: Option<i64>,
    /// Registry fields the scanner's own logic never looks at (comment,
    /// lyrics, composer, label, catalogue number, BPM), in stored form —
    /// see tag_fields. Absent = none.
    pub extra: HashMap<&'static str, String>,
    /// Tag-layer only: the release FOLDER this track belongs to, when it is
    /// not the folder it lives in (a merge poured it into another release).
    pub release_key: Option<String>,
    /// Tag-layer only: an album identity token — tracks carrying the same
    /// one form one album regardless of their tags (a combine); a token of
    /// its own sets a release apart from same-tag siblings (a separation).
    pub identity_key: Option<String>,
    /// What the FILE said for every file-backed field, in stored form,
    /// snapshotted before the overlay — the tag tier the store records.
    pub tag_tier: Vec<(&'static str, String)>,
}

#[derive(Debug, Clone, Default)]
pub struct ScannedRelease {
    /// None = the plain/unnamed version (loose files, or a version subfolder
    /// named exactly like the album folder).
    pub label: Option<String>,
    /// Folder holding this release, relative to the library base.
    pub folder_rel: String,
    /// Absolute folder, for cover lookups.
    pub folder_abs: PathBuf,
    pub tracks: Vec<ScannedTrack>,
    /// A cue sheet in the folder flags its tracks PRE — the rip kept the
    /// CD's pre-emphasis, so playback should de-emphasize.
    pub cue_pre_emphasis: bool,
}

/// Does a .cue in `dir` mark any track with the PRE flag? Cue sheets write
/// it as `FLAGS PRE` (possibly with other flags on the line: `FLAGS DCP
/// PRE`). Only the release folder itself is read — disc subfolders share
/// the parent's cue, if any.
pub(crate) fn cue_flags_pre_emphasis(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    for e in entries.flatten() {
        let p = e.path();
        let is_cue = p
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.eq_ignore_ascii_case("cue"));
        if !is_cue {
            continue;
        }
        let Ok(bytes) = std::fs::read(&p) else { continue };
        let text = String::from_utf8_lossy(&bytes);
        for line in text.lines() {
            let mut words = line.split_whitespace();
            if words.next().is_some_and(|w| w.eq_ignore_ascii_case("FLAGS"))
                && words.any(|w| w.eq_ignore_ascii_case("PRE"))
            {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone, Default)]
pub struct ScannedAlbum {
    pub folder_rel: String,
    pub folder_abs: PathBuf,
    pub releases: Vec<ScannedRelease>,
    /// Index into `releases` of the default version.
    pub default_release: usize,
    /// The grouping key the album was filed under (see album_identity):
    /// "id:<token>" (the user's identity_key), "rg:<MusicBrainz release
    /// group>" (tagged or matched), else "key:<album artist>\x1f<album>".
    pub key: String,
    /// A server library's album has no folder to look for art in: its
    /// covers are these (cache filename, where the bytes already sit) and
    /// nothing else. None = an album of files — look in its folders.
    pub cover_files: Option<Vec<(String, PathBuf)>>,
}

/// The grouping key of one release's tracks: the user's identity token
/// first (a separation or a combine says so outright), then a MusicBrainz
/// release group the tracks carry (tagged, or the mb tier of a match),
/// else nothing — the (album artist, album) tag key decides.
fn release_group_key(release: &ScannedRelease) -> Option<String> {
    if let Some(tok) =
        vote_first(release.tracks.iter().filter_map(|t| t.identity_key.as_deref()).filter(|s| !s.is_empty()))
    {
        return Some(format!("id:{tok}"));
    }
    vote_first(
        release
            .tracks
            .iter()
            .filter_map(|t| t.mb_release_group_id.as_deref())
            .filter(|s| !s.is_empty()),
    )
    .map(|rg| format!("rg:{rg}"))
}

pub struct ScanIssue {
    pub file_path: String,
    pub reason: String,
}

// ---------------------------------------------------------------------------
// Artist-credit parsing
// ---------------------------------------------------------------------------

/// A feature clause becomes ONE credit, verbatim. Nothing is split.
///
/// Every candidate separator turned out to be punctuation inside real names as
/// well as a delimiter between them. Commas: of the eight comma-bearing feature
/// clauses in a 2500-track library, six were the single artist "Tyler, The
/// Creator" — splitting them invented a person called "The Creator" who
/// collected six credits. Ampersands: "Rob Bailey & The Hustle Standard".
/// Semicolons: ";^)" and "DJ Mighty ;)" are real MusicBrainz artists, and
/// splitting those doesn't mis-split so much as silently RENAME them to "^)"
/// and ")".
///
/// So the app doesn't guess. An unsplit clause shows up as one oddly-named
/// credit in the metadata center's unidentified list, where it can be split by
/// hand; a wrong split fabricates artists that nobody notices. Prefer the
/// visible failure.
fn split_feat_list(s: &str) -> Vec<String> {
    let name = s.trim();
    if name.is_empty() {
        Vec::new()
    } else {
        vec![name.to_string()]
    }
}

/// The feature clause of a parenthetical: "… (feat. A & B) …" → "A & B".
/// ASCII-lowercase for matching keeps byte indices aligned with the original.
fn title_feat_clause(title: &str) -> Option<String> {
    paren_feat_span(title).map(|(start, end, _)| title[start..end].trim().to_string())
}

/// Locate a "(feat. …)" / "[ft. …]" segment: returns (clause start, clause
/// end, full segment span end — one past the closing bracket).
fn paren_feat_span(s: &str) -> Option<(usize, usize, (usize, usize))> {
    let lower = s.to_ascii_lowercase();
    for (open, close) in [("(", ")"), ("[", "]")] {
        for marker in ["feat. ", "feat.", "feat ", "featuring ", "ft. ", "ft "] {
            let pat = format!("{open}{marker}");
            if let Some(i) = lower.find(&pat) {
                let start = i + pat.len();
                let end = s[start..].find(close).map(|j| start + j).unwrap_or(s.len());
                if !s[start..end].trim().is_empty() {
                    let seg_end = (end + close.len()).min(s.len());
                    return Some((start, end, (i, seg_end)));
                }
            }
        }
    }
    None
}

/// Pull every parenthesized feat clause OUT of an artist display string:
/// "Frank Ocean (feat. Beyoncé)" → ("Frank Ocean", ["Beyoncé"]). Without this
/// the whole string reads as one artist name and pollutes the artist list.
fn extract_paren_feats(s: &str) -> (String, Vec<String>) {
    let mut remaining = s.to_string();
    let mut names = Vec::new();
    while let Some((start, end, (seg_start, seg_end))) = paren_feat_span(&remaining) {
        names.extend(split_feat_list(remaining[start..end].trim()));
        remaining.replace_range(seg_start..seg_end, " ");
    }
    (remaining.split_whitespace().collect::<Vec<_>>().join(" "), names)
}

/// Decompose an artist display string into its main credit and any feature
/// names: parenthesized clauses ("Frank Ocean (feat. Beyoncé)") first, then
/// bare "Main feat. Others" markers. The main part comes back VERBATIM —
/// never split on commas or ampersands (Earth, Wind & Fire). Feat markers are
/// unambiguous, so this is also safe to apply to grouping identity: no band
/// is named "X Feat. Y".
fn strip_feats(s: &str) -> (String, Vec<String>) {
    let (remaining, mut feats) = extract_paren_feats(s);
    let lower = remaining.to_ascii_lowercase();
    let split_at = [" feat. ", " feat ", " ft. ", " ft ", " featuring "]
        .iter()
        .filter_map(|m| lower.find(m).map(|i| (i, m.len())))
        .min();
    let main = match split_at {
        Some((i, len)) => {
            feats.extend(split_feat_list(remaining[i + len..].trim()));
            remaining[..i].trim().to_string()
        }
        None => remaining.trim().to_string(),
    };
    (main, feats)
}

/// Ordered, de-duplicated credit list for one track: main artist(s) first,
/// then features from the artist tag, multi-value ARTISTS frames, and the
/// title parenthetical.
pub(crate) fn parse_credits(artist_display: &str, extra_artists: &[String], title: &str) -> Vec<String> {
    let mut credits: Vec<String> = Vec::new();
    let push = |name: &str, credits: &mut Vec<String>| {
        let name = name.trim();
        if !name.is_empty() && !credits.iter().any(|c| same_name(c, name)) {
            credits.push(name.to_string());
        }
    };

    let (main_part, feats) = strip_feats(artist_display);
    // Main credit splits only on ';' (multi-value convention) — never on
    // commas or ampersands.
    for p in main_part.split(';') {
        push(p, &mut credits);
    }
    for p in feats {
        push(&p, &mut credits);
    }
    for a in extra_artists {
        push(a, &mut credits);
    }
    if let Some(clause) = title_feat_clause(title) {
        for p in split_feat_list(&clause) {
            push(&p, &mut credits);
        }
    }
    credits
}

// ---------------------------------------------------------------------------
// Tag reading
// ---------------------------------------------------------------------------

/// A second ID3v2 block stacked directly behind the first (some historical
/// taggers prepended a fresh tag without stripping the old one). Editors
/// read/write the first block; lofty's stream walk ends up on the second —
/// so the user retags, their editor confirms, and every rescan still reads
/// the stale values. Detected here (two tiny reads) and surfaced as a scan
/// issue, because nothing else makes this visible.
pub(crate) fn has_stacked_id3(abs: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(abs) else { return false };
    let mut head = [0u8; 10];
    if f.read_exact(&mut head).is_err() || &head[0..3] != b"ID3" {
        return false;
    }
    let size = head[6..10].iter().fold(0u64, |a, b| (a << 7) | (u64::from(*b) & 0x7F));
    let off = 10 + size + if head[5] & 0x10 != 0 { 10 } else { 0 };
    if f.seek(SeekFrom::Start(off)).is_err() {
        return false;
    }
    let mut sig = [0u8; 3];
    f.read_exact(&mut sig).is_ok() && &sig == b"ID3"
}

/// Read one audio file's tags + properties. Err(reason) = failed the tag bar.
/// `prior` is the previous scan's (hash, size, mtime) for this path: when the
/// file's current stamp matches, the stored hash is reused and the audio
/// region is never read — the tag probe (headers + tag blocks, kilobytes) is
/// all that touches the disk. Retagging bumps mtime, so changed tags always
/// re-read AND re-hash naturally.
/// The previous scan's record of one file — the rescan gate's input.
pub struct PriorStamp {
    pub hash: String,
    pub size: i64,
    pub mtime: i64,
    /// Stored MP3 CBR/VBR verdict, reused alongside the hash when the stamp
    /// matches so the frame sampling is paid once per file.
    pub bitrate_mode: Option<String>,
}

fn read_track(
    abs: &Path,
    rel: &str,
    disc_folder_no: Option<i64>,
    prior: Option<&PriorStamp>,
    // false = the tags alone (the tag writer): the audio hash and the MP3
    // frame sampling read far more of the file than its tags take up, and
    // come back None.
    audio: bool,
) -> Result<ScannedTrack, String> {
    let tagged = Probe::open(abs)
        .map_err(|e| format!("unreadable file: {e}"))?
        .read()
        .map_err(|e| format!("unreadable tags: {e}"))?;

    let props = tagged.properties();
    // Rounded, not truncated: the length witness in matching compares this
    // against MusicBrainz's millisecond lengths, and a floor cost up to a
    // full second of the window.
    let duration_secs = ((props.duration().as_millis() + 500) / 1000) as i64;
    let bitrate_kbps = props.audio_bitrate().map(|b| b as i64);
    let sample_rate_hz = props.sample_rate().map(|s| s as i64);
    let file_type = tagged.file_type();
    let mut codec = format!("{:?}", file_type).to_lowercase();
    // An MP4 container hides its real codec — AAC (lossy) or ALAC (lossless)
    // — behind the generic probe; a typed read names it.
    if file_type == lofty::file::FileType::Mp4 {
        if let Ok(mut f) = std::fs::File::open(abs) {
            if let Ok(mp4) =
                lofty::mp4::Mp4File::read_from(&mut f, lofty::config::ParseOptions::new())
            {
                codec = match mp4.properties().codec() {
                    lofty::mp4::Mp4Codec::AAC => "aac".to_string(),
                    lofty::mp4::Mp4Codec::ALAC => "alac".to_string(),
                    lofty::mp4::Mp4Codec::MP3 => "mp3".to_string(),
                    lofty::mp4::Mp4Codec::FLAC => "flac".to_string(),
                    _ => codec,
                };
            }
        }
    }

    // Universal import: missing tags degrade to fallbacks instead of
    // excluding the file. Only literally unreadable files (the two errors
    // above) are refused. A file with no tag block at all imports as an
    // untitled, artist-less loose track.
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag());

    let title = tag
        .and_then(|t| t.title())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    let artist = tag
        .and_then(|t| t.artist())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    // Feature clauses never define grouping identity: "XXXTENTACION Feat.
    // Trippie Redd" groups under XXXTENTACION and the features ride as track
    // credits (appears-on) — no joint artist is ever born from a feat marker.
    let album_artist_raw = tag
        .and_then(|t| t.get_string(&ItemKey::AlbumArtist))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| artist.clone())
        .unwrap_or_default();
    let (album_artist, album_artist_feats) = strip_feats(&album_artist_raw);
    let album = tag
        .and_then(|t| t.album())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    let track_number = tag.and_then(|t| t.track()).map(|t| t as i64).filter(|t| *t > 0);

    let disc_number = tag
        .and_then(|t| t.disk())
        .map(|d| d as i64)
        .filter(|d| *d > 0)
        .or(disc_folder_no)
        .unwrap_or(1);

    // Best release date available: full date tags first, bare year last.
    let date = tag
        .and_then(|t| {
            t.get_string(&ItemKey::RecordingDate)
                .or_else(|| t.get_string(&ItemKey::OriginalReleaseDate))
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| tag.and_then(|t| t.year()).map(|y| y.to_string()));

    // Multi-value ARTISTS frames (Picard writes these alongside the display
    // ARTIST) are the most reliable per-artist source.
    let extra_artists: Vec<String> = tag
        .into_iter()
        .flat_map(|t| t.get_strings(&ItemKey::TrackArtists))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let mut credits = if artist.is_some() || !album_artist.is_empty() || !extra_artists.is_empty() {
        parse_credits(artist.as_deref().unwrap_or(&album_artist), &extra_artists, &title)
    } else {
        Vec::new()
    };
    // Features stripped from the album-artist tag still deserve credit.
    for f in album_artist_feats {
        if !credits.iter().any(|c| same_name(c, &f)) {
            credits.push(f);
        }
    }

    // The rescan gate: unchanged (size, mtime) means the stored hash still
    // describes the audio — reuse it and skip reading the region entirely.
    let stamp = crate::content_hash::file_stamp(abs);
    let unchanged = match (stamp, prior) {
        (Some((size, mtime)), Some(p)) => size == p.size && mtime == p.mtime,
        _ => false,
    };
    let audio_hash = if !audio {
        None
    } else if unchanged {
        prior.map(|p| p.hash.clone())
    } else {
        crate::content_hash::hash_file(abs)
    };
    // MP3 CBR/VBR is read from the frames — sampled once, then carried by
    // the stamp gate like the hash. Other codecs get no verdict.
    let bitrate_mode = if audio && codec == "mpeg" {
        match prior.and_then(|p| p.bitrate_mode.clone()) {
            Some(m) if unchanged => Some(m),
            _ => crate::mp3_frames::bitrate_mode(abs).map(|m| m.to_string()),
        }
    } else {
        None
    };

    let stacked_tags = codec == "mpeg" && has_stacked_id3(abs);

    let mut t = ScannedTrack {
        rel: rel.to_string(),
        abs: abs.to_path_buf(),
        title,
        artist,
        album_artist,
        album,
        track_number,
        disc_number,
        date,
        duration_secs,
        codec,
        bitrate_kbps,
        sample_rate_hz,
        bitrate_mode,
        stacked_tags,
        flag_compilation: tag
            .and_then(|t| t.get_string(&ItemKey::FlagCompilation))
            .map(|v| v == "1")
            .unwrap_or(false),
        credits,
        audio_hash,
        content_size: stamp.map(|(s, _)| s),
        content_mtime: stamp.map(|(_, m)| m),
        ..Default::default()
    };
    // The registry's generic fields: genres, the disc name, comment,
    // lyrics, composer, label, catalogue number, BPM, embedded MusicBrainz
    // ids — one declaration each in tag_fields.
    tag_fields::read_generic(tag, &mut t);
    // What the file said, before any layer goes on top.
    t.tag_tier = tag_fields::snapshot(&t);
    Ok(t)
}

// ---------------------------------------------------------------------------
// Folder classification
// ---------------------------------------------------------------------------

/// "CD1" / "Disc 2" / "disk_03" / "CD2 - Truly Yours 3" / "Disc 1 (Jupiter)"
/// → Some(n). Anything else → None (= a version). A disc subtitle may follow
/// the number after a separator; digits running straight into letters
/// ("cd2x") or a number too big to be a disc ("CD 2013") do not qualify.
pub(crate) fn disc_folder_number(name: &str) -> Option<i64> {
    let lower = name.trim().to_lowercase();
    for prefix in ["cd", "disc", "disk"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let rest = rest.trim_start_matches([' ', '.', '-', '_']);
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.is_empty() {
                continue;
            }
            let after = &rest[digits.len()..];
            let subtitle_ok = after.is_empty()
                || after.starts_with([' ', '.', '-', '_', ':', '(', '[']);
            let n: i64 = digits.parse().unwrap_or(0);
            if subtitle_ok && (1..=99).contains(&n) {
                return Some(n);
            }
        }
    }
    None
}

/// Audio files directly inside `dir` (no recursion), sorted by name.
fn audio_files_in(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| is_media_file(p, AUDIO_EXTENSIONS))
        .collect();
    files.sort();
    files
}

/// Loose image files directly inside `dir`, sorted by name.
fn image_files_in(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file() && is_image_file(p))
        .collect();
    files.sort();
    files
}

fn rel_of(path: &Path, base: &Path) -> String {
    path.strip_prefix(base)
        .unwrap_or(path)
        .to_string_lossy()
        .to_string()
}

/// Recursively collect every audio file under `dir`, attributed to its
/// "release folder": the folder holding the file — except disc-pattern folders
/// (CD1, Disc 2, …), whose files belong to the PARENT folder with that disc
/// number. Reserved folders (covers/, extras/, …) are skipped. Folder depth is
/// otherwise meaningless: grouping into albums/artists is pure tags.
fn walk_audio(dir: &Path, base: &Path, out: &mut Vec<(PathBuf, String, Option<i64>)>) {
    let rel = rel_of(dir, base);
    let rel = if rel == "." { String::new() } else { rel };
    for abs in audio_files_in(dir) {
        out.push((abs, rel.clone(), None));
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut subdirs: Vec<_> = entries
            .filter_map(|e| e.ok())
            .filter(|e| is_scannable_dir(e))
            .collect();
        subdirs.sort_by_key(|e| e.file_name());
        for sub in subdirs {
            let name = sub.file_name().to_string_lossy().to_string();
            if let Some(n) = disc_folder_number(&name) {
                for abs in audio_files_in(&sub.path()) {
                    out.push((abs, rel.clone(), Some(n)));
                }
                // Disc folders hold audio only — nothing deeper to walk.
            } else {
                walk_audio(&sub.path(), base, out);
            }
        }
    }
}

/// Album identity: (album artist, album title). The artist counts as the
/// same however the name was typed (same_name_key); the title is the exact
/// tag value but for its capitals — no suffix stripping (that would fuse
/// "Weezer (Blue Album)" with "Weezer (Green Album)"); differently-titled
/// editions merge via MusicBrainz release-group ids instead.
fn album_key(album_artist: &str, album: &str) -> String {
    format!("{}\u{1f}{}", same_name_key(album_artist), album.trim().to_lowercase())
}

fn folder_leaf(rel: &str) -> String {
    Path::new(rel)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Everything one base folder yields: tag-grouped albums plus loose tracks
/// (files with no album tag — they never form albums; they attach to their
/// artist's loose container, or the library's when artist-less too).
pub struct ScanOutput {
    pub albums: Vec<ScannedAlbum>,
    pub loose: Vec<ScannedTrack>,
}

/// A scoped scan reads only these walk folders (release folders, relative
/// to the base; "" = the base root) — the folders holding the tracks of the
/// albums an edit touched, closed over everything those albums could regroup
/// with (see rescan_scope). Everything the scan derives is then re-derived
/// for exactly that set, through the same code a full rescan runs.
pub struct ScanScope {
    pub folders: HashSet<String>,
}

/// The walk folder of a file path: its folder, or the folder above when the
/// file sits in a disc-named subfolder ("CD1", "Disc 2 (Mars)") — the unit
/// the scanner reads and a release is keyed on.
pub(crate) fn walk_folder_of(rel: &str) -> String {
    let p = Path::new(rel);
    let Some(parent) = p.parent() else { return String::new() };
    let leaf = parent.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let folder = if disc_folder_number(&leaf).is_some() {
        parent.parent().map(|g| g.to_path_buf()).unwrap_or_default()
    } else {
        parent.to_path_buf()
    };
    let s = folder.to_string_lossy().to_string();
    if s == "." { String::new() } else { s }
}

/// Grouping: tagged tracks (with their release folder) → albums.
///
/// One folder = one release per album key it contains — unless a track's
/// release_key (tag layer) says it belongs to another folder's release (a
/// merge). Releases then file into albums by grouping key (see
/// release_group_key): the user's identity token, a MusicBrainz release
/// group the tracks carry, else the (album artist, album) tag key — so same-
/// tag folders become editions of ONE album with no ids at all, folders
/// tagged "Kid A" and "Kid A (2021 Remaster)" fuse when their ids prove it,
/// and two folders tagged alike but matched to DIFFERENT groups stay apart.
/// A tag-keyed release joins a group-keyed album that holds a release with
/// its tag key (the unmatched edition of a matched album). Tracks without an
/// album tag come out as loose.
fn assemble_albums(
    tracks: Vec<(ScannedTrack, String, PathBuf)>,
    base: &Path,
    preferred_defaults: &HashSet<String>,
) -> ScanOutput {
    let mut loose = Vec::new();
    // A poured track (release_key = another folder's release) joins the
    // release of THAT folder that shares its identity token — the keeper's
    // own tracks — under the keeper's tag key, not a release of its own
    // under its own tag key. Keyed by (folder, token) and, as a fallback,
    // by folder alone. Found 2026-10-19: a nine-album box merge came out as
    // one album with nine "versions" (nine tag keys on one folder); the
    // pin then landed on an arbitrary default and the regroup dropped it.
    let mut native_key: HashMap<(String, Option<String>), String> = HashMap::new();
    let mut native_any: HashMap<String, String> = HashMap::new();
    for (t, folder_rel, _) in &tracks {
        if t.album.is_empty() || t.release_key.as_deref().is_some_and(|k| !k.is_empty()) {
            continue;
        }
        let key = album_key(&t.album_artist, &t.album);
        native_key
            .entry((folder_rel.clone(), t.identity_key.clone()))
            .or_insert_with(|| key.clone());
        native_any.entry(folder_rel.clone()).or_insert(key);
    }
    // (release folder, album key) → release
    let mut releases: HashMap<(String, String), ScannedRelease> = HashMap::new();
    for (t, folder_rel, folder_abs) in tracks {
        if t.album.is_empty() {
            loose.push(t);
            continue;
        }
        let own_key = album_key(&t.album_artist, &t.album);
        let (rel_folder, rel_abs, akey) = match t.release_key.as_deref().filter(|k| !k.is_empty()) {
            Some(k) => {
                let akey = native_key
                    .get(&(k.to_string(), t.identity_key.clone()))
                    .or_else(|| native_any.get(k))
                    .cloned()
                    .unwrap_or(own_key);
                (k.to_string(), base.join(k), akey)
            }
            None => (folder_rel, folder_abs, own_key),
        };
        let key = (rel_folder.clone(), akey);
        releases
            .entry(key)
            .or_insert_with(|| ScannedRelease {
                label: None,
                folder_rel: rel_folder,
                cue_pre_emphasis: cue_flags_pre_emphasis(&rel_abs),
                folder_abs: rel_abs,
                tracks: Vec::new(),
            })
            .tracks
            .push(t);
    }

    // Deterministic order: by folder, then tag key.
    let mut rels: Vec<((String, String), ScannedRelease)> = releases.into_iter().collect();
    rels.sort_by(|a, b| a.0.cmp(&b.0));

    let mut albums: Vec<ScannedAlbum> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut tag_keyed: Vec<(String, ScannedRelease)> = Vec::new();
    for ((_, album_key), release) in rels {
        match release_group_key(&release) {
            Some(group_key) => {
                let idx = match index.get(&group_key) {
                    Some(&i) => i,
                    None => {
                        albums.push(ScannedAlbum { key: group_key.clone(), ..Default::default() });
                        index.insert(group_key, albums.len() - 1);
                        albums.len() - 1
                    }
                };
                albums[idx].releases.push(release);
            }
            None => tag_keyed.push((album_key, release)),
        }
    }
    // Tag-keyed releases: ONE ALBUM PER FOLDER (user's call, 2026-10-19:
    // "stop auto combining entirely and just suggest everything"). Two
    // folders tagged alike used to fuse into one album with two editions,
    // and a matched album absorbed an unmatched folder with its tags — both
    // guesses, and wrong for So Far Gone, whose EP and mixtape share a
    // title. They're shape hints now (music_shape: "same title in separate
    // folders"), accepted with a click and undone from History. What still
    // groups on its own is evidence: a combine's identity token, or a
    // MusicBrainz group the tracks carry. The folder rides in the key so
    // the next rescan files old fusions apart by the same rule (no
    // migration): claim_album then matches them to their rows by folder.
    for (album_key, release) in tag_keyed {
        let group_key = format!("key:{album_key}\u{1f}{}", release.folder_rel.to_lowercase());
        let idx = match index.get(&group_key) {
            Some(&i) => i,
            None => {
                albums.push(ScannedAlbum { key: group_key.clone(), ..Default::default() });
                index.insert(group_key, albums.len() - 1);
                albums.len() - 1
            }
        };
        albums[idx].releases.push(release);
    }

    for album in &mut albums {
        finalize_album_releases(album, preferred_defaults);
    }
    albums.sort_by(|a, b| a.folder_rel.cmp(&b.folder_rel));
    loose.sort_by(|a, b| a.rel.cmp(&b.rel));
    ScanOutput { albums, loose }
}

/// Order an album's releases (default edition first), derive version labels,
/// and set the canonical folder. Default = the release whose folder the user
/// chose (album_release_pref, lowercased folders), else the earliest dated
/// release, then most tracks, then shortest folder name.
fn finalize_album_releases(album: &mut ScannedAlbum, preferred_defaults: &HashSet<String>) {
    album.releases.sort_by(|a, b| a.folder_rel.cmp(&b.folder_rel));
    let default_idx = album
        .releases
        .iter()
        .enumerate()
        .min_by_key(|(_, r)| {
            (
                !preferred_defaults.contains(&r.folder_rel.to_lowercase()),
                release_date_of(r).unwrap_or_else(|| "9999".to_string()),
                std::cmp::Reverse(r.tracks.len()),
                folder_leaf(&r.folder_rel).len(),
            )
        })
        .map(|(i, _)| i)
        .unwrap_or(0);
    let default = album.releases.remove(default_idx);
    album.releases.insert(0, default);
    album.default_release = 0;
    album.folder_rel = album.releases[0].folder_rel.clone();
    album.folder_abs = album.releases[0].folder_abs.clone();
    // A tag-keyed album's key follows its tracks (a split may have rewritten
    // the album artist since assembly); group-keyed albums keep theirs.
    if album.key.is_empty() || album.key.starts_with("key:") {
        album.key = format!("key:{}", album_key(&album_artist_of(album), &album_title_of(album)));
    }

    // Plain positional numbers (user decision, 2026-08-31): the default is
    // "1" (unlabeled — the frontend renders the placeholder), the rest count
    // up. Derived names read as noise; the pencil rename covers anything
    // worth an actual name.
    album.releases[0].label = None;
    for i in 1..album.releases.len() {
        album.releases[i].label = Some((i + 1).to_string());
    }
}

/// Scan one base folder into tag-grouped albums plus loose tracks (pre
/// MBID-merge, pre artist grouping). Only files the reader cannot open land
/// in `issues` — under-tagged files import via fallbacks. Reading tags is the
/// slow part of a scan (the content hash reads the whole audio region), so
/// files are read by a small worker pool — serially the disk sat at queue
/// depth 1 and the phase was bounded by single-stream throughput — with
/// results reassembled in file order, so everything downstream stays
/// deterministic. The cancel flag (when given) is honored per file.
pub fn scan_base(
    base: &Path,
    // Base is sounds-typed — every track scanned here carries the flag.
    sound: bool,
    issues: &mut Vec<ScanIssue>,
    cancel: Option<&AtomicBool>,
    // Previous scan's per-file (hash, size, mtime), keyed by rel path — the
    // unchanged-file gate. None (create scans) or a miss hashes fresh.
    prior: Option<&HashMap<String, PriorStamp>>,
    // The tag layer: what the store holds above the tags, per file. Put on
    // every read track BEFORE grouping (tag_fields::overlay).
    layer: Option<&tag_fields::ScanLayer>,
    // A scoped scan reads only these walk folders (relative to the base).
    scope: Option<&ScanScope>,
    // Release folders the user made default (lowercased) — the scanner's
    // default pick honours them, so the album's title and date follow.
    preferred_defaults: &HashSet<String>,
    // (folder, files done, files total) — the walk collects the whole file
    // list before any tag is read, so the total is exact and free.
    mut on_progress: impl FnMut(&str, usize, usize),
) -> Result<ScanOutput, String> {
    let mut files = Vec::new();
    match scope {
        None => walk_audio(base, base, &mut files),
        Some(scope) => {
            let mut folders: Vec<&String> = scope.folders.iter().collect();
            folders.sort();
            for rel in folders {
                let dir = if rel.is_empty() { base.to_path_buf() } else { base.join(rel) };
                if !dir.is_dir() {
                    continue;
                }
                for abs in audio_files_in(&dir) {
                    files.push((abs, rel.clone(), None));
                }
                if let Ok(entries) = std::fs::read_dir(&dir) {
                    let mut subdirs: Vec<_> =
                        entries.filter_map(|e| e.ok()).filter(|e| is_scannable_dir(e)).collect();
                    subdirs.sort_by_key(|e| e.file_name());
                    for sub in subdirs {
                        let name = sub.file_name().to_string_lossy().to_string();
                        if let Some(n) = disc_folder_number(&name) {
                            for abs in audio_files_in(&sub.path()) {
                                files.push((abs, rel.clone(), Some(n)));
                            }
                        }
                    }
                }
            }
        }
    }
    let total_files = files.len();

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<Option<Result<ScannedTrack, String>>>> =
        (0..total_files).map(|_| std::sync::Mutex::new(None)).collect();
    let files_ref = &files;
    let slots_ref = &slots;
    let next_ref = &next;
    std::thread::scope(|s| {
        let (tx, rx) = std::sync::mpsc::channel::<usize>();
        for _ in 0..workers {
            let tx = tx.clone();
            s.spawn(move || loop {
                if let Some(cancel) = cancel {
                    if cancel.load(Ordering::SeqCst) {
                        break;
                    }
                }
                let i = next_ref.fetch_add(1, Ordering::SeqCst);
                if i >= total_files {
                    break;
                }
                let (abs, _, disc_no) = &files_ref[i];
                let rel = rel_of(abs, base);
                let prior_entry = prior.and_then(|m| m.get(&rel));
                let res = read_track(abs, &rel, *disc_no, prior_entry, true);
                *slots_ref[i].lock().unwrap() = Some(res);
                let _ = tx.send(i);
            });
        }
        drop(tx);
        // Progress from the completion stream, throttled: the old per-folder
        // cadence made sense serially; parallel completions interleave
        // folders, so report on folder change and every 10th file.
        let mut done = 0usize;
        let mut last_folder: Option<String> = None;
        while let Ok(i) = rx.recv() {
            done += 1;
            let folder = files_ref[i].1.as_str();
            if last_folder.as_deref() != Some(folder) || done % 10 == 0 || done == total_files {
                let shown = if folder.is_empty() {
                    base.to_string_lossy().into_owned()
                } else {
                    folder.to_string()
                };
                on_progress(&shown, done, total_files);
                last_folder = Some(folder.to_string());
            }
        }
    });
    if let Some(cancel) = cancel {
        if cancel.load(Ordering::SeqCst) {
            return Err("Scan cancelled".to_string());
        }
    }

    let mut tagged = Vec::new();
    for (i, slot) in slots.into_iter().enumerate() {
        let Some(res) = slot.into_inner().unwrap() else {
            continue; // only possible on cancel, which returned above
        };
        let folder_rel = files[i].1.clone();
        match res {
            Ok(mut t) => {
                t.sound = sound;
                // The layer goes on here — before anything groups.
                if let Some(pl) = layer.and_then(|l| l.by_path.get(&t.rel)) {
                    tag_fields::overlay(&mut t, pl);
                }
                // A sound has no album: no tag- or folder-derived albums.
                // Every sound pools into its library's one sound container
                // and is told apart there by category (its genres).
                // Clearing the artist too keeps sounds from spawning artist
                // pages and routes everything through the one root container.
                if sound {
                    t.album = String::new();
                    t.album_artist = String::new();
                }
                let folder_abs = if folder_rel.is_empty() {
                    base.to_path_buf()
                } else {
                    base.join(&folder_rel)
                };
                // Readable but booby-trapped: warn without excluding.
                if t.stacked_tags {
                    issues.push(ScanIssue {
                        file_path: t.rel.clone(),
                        reason: "Two stacked ID3v2 tags — tag editors update the first block but the scanner reads the second, so retagging this file silently does nothing. Rewrite the tag at the source (e.g. Mp3tag: Copy tag, Remove tag until fields empty, Paste tag), then rescan.".to_string(),
                    });
                }
                tagged.push((t, folder_rel, folder_abs));
            }
            Err(reason) => issues.push(ScanIssue {
                file_path: rel_of(&files[i].0, base),
                reason,
            }),
        }
    }
    Ok(assemble_albums(tagged, base, preferred_defaults))
}

/// The release group the album's FILES carry (tag truth, for the album row's
/// mirror column) — the first tagged id.
fn release_group_id_of(album: &ScannedAlbum) -> Option<String> {
    album
        .releases
        .iter()
        .find_map(|r| r.tracks.iter().find_map(|t| t.mb_release_group_id.clone()))
}

// ---------------------------------------------------------------------------
// Cover caching (music-specific: loose folder images + embedded art fallback)
// ---------------------------------------------------------------------------

/// Desired cover set for an album/artist folder: loose images in the folder;
/// for albums with none, the default release's folder; else first track's
/// embedded picture (written to cache as "embedded.jpg" — media folders are
/// read-only). Returns (source_filename, produce) pairs.
enum CoverSource {
    File(PathBuf),
    Embedded(PathBuf), // audio file to pull the picture from
}

/// Loose images in `dir` PLUS anything in its `covers/` subfolder (the same
/// convention video entries use; matched case-insensitively so "Covers"
/// works on case-sensitive filesystems too), first filename occurrence wins.
fn folder_cover_files(dir: &Path) -> Vec<(String, CoverSource)> {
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

    let mut out: Vec<(String, CoverSource)> = Vec::new();
    for p in image_files_in(dir)
        .into_iter()
        .chain(covers_dirs.iter().flat_map(|d| image_files_in(d)))
    {
        if let Some(name) = p.file_name().map(|n| n.to_string_lossy().to_string()) {
            if !out.iter().any(|(existing, _)| *existing == name) {
                out.push((name, CoverSource::File(p)));
            }
        }
    }
    out
}

/// How likely a filename is to be the album's actual cover: 0 = named as one
/// (cover/front/folder/album…), 1 = unknown, 2 = named as something else
/// (booklet pages, photo shoots, back/inlay/tray/disc scans, obi strips).
/// Negatives are checked FIRST so "back cover" ranks as the back it is.
fn cover_name_rank(name: &str) -> u8 {
    let lower = name.to_lowercase();
    const NEGATIVE: [&str; 12] = [
        "booklet", "scan", "back", "inlay", "tray", "obi", "foto", "photo", "page", "matrix",
        "inside", "digipak",
    ];
    const POSITIVE: [&str; 4] = ["cover", "front", "folder", "album"];
    if NEGATIVE.iter().any(|w| lower.contains(w)) {
        return 2;
    }
    if POSITIVE.iter().any(|w| lower.contains(w)) {
        return 0;
    }
    1
}

/// Cap what a card POOLS (and therefore decodes + thumbnails at build time):
/// a rip shipping its whole booklet as 148 numbered scans took minutes to
/// build and buried the cover. Rank by name (stable, so the existing
/// default-release-first folder order breaks ties), keep every positively
/// named cover no matter what, and fill to the cap with the rest in order —
/// a folder of nothing but booklet scans still yields its first pages rather
/// than a blank card. Files past the cap stay on disk untouched; they're
/// just not cached.
const MAX_POOLED_COVERS: usize = 12;
fn rank_and_cap(mut list: Vec<(String, CoverSource)>) -> Vec<(String, CoverSource)> {
    list.sort_by_key(|(name, _)| cover_name_rank(name));
    let mut out: Vec<(String, CoverSource)> = Vec::new();
    for (name, src) in list {
        if cover_name_rank(&name) == 0 || out.len() < MAX_POOLED_COVERS {
            out.push((name, src));
        }
    }
    out
}

fn desired_covers(folder_abs: &Path, album: Option<&ScannedAlbum>) -> Vec<(String, CoverSource)> {
    let mut out = folder_cover_files(folder_abs);
    let Some(album) = album else { return rank_and_cap(out) };

    fn add(out: &mut Vec<(String, CoverSource)>, name: String, src: CoverSource) {
        if !out.iter().any(|(existing, _)| *existing == name) {
            out.push((name, src));
        }
    }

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
            let prefix = if bare {
                None
            } else {
                folder.file_name().map(|n| n.to_string_lossy().to_string())
            };
            let files = folder_cover_files(folder);
            if files.is_empty() {
                // No file art here: fall back to the embedded picture of the
                // first track living in this folder, keyed per folder so each
                // source's art still reaches the picker.
                let first_here = release
                    .tracks
                    .iter()
                    .find(|t| t.abs.parent() == Some(folder.as_path()));
                if let Some(t) = first_here {
                    let name = match &prefix {
                        Some(p) => format!("{p}_embedded.jpg"),
                        None => "embedded.jpg".to_string(),
                    };
                    add(&mut out, name, CoverSource::Embedded(t.abs.clone()));
                }
                continue;
            }
            for (name, src) in files {
                let keyed = match &prefix {
                    Some(p) => format!("{p}_{name}"),
                    None => name,
                };
                add(&mut out, keyed, src);
            }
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
    let mut above: Vec<(String, CoverSource)> = Vec::new();
    let mut ancestor = album.folder_abs.parent();
    for _ in 1..depth {
        let Some(dir) = ancestor else { break };
        let leaf = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        for (name, src) in folder_cover_files(dir) {
            let keyed = format!("{leaf}_{name}");
            if !out.iter().any(|(e, _)| *e == keyed) && !above.iter().any(|(e, _)| *e == keyed) {
                above.push((keyed, src));
            }
        }
        ancestor = dir.parent();
    }
    let room = MAX_POOLED_COVERS.saturating_sub(out.len());
    out.extend(rank_and_cap(above).into_iter().take(room));
    out
}

/// The covers an album's card pools: what its folders hold, or — for an
/// album synced from a server — exactly the pictures the sync fetched.
fn album_covers(album: &ScannedAlbum) -> Vec<(String, CoverSource)> {
    match &album.cover_files {
        Some(files) => files
            .iter()
            .map(|(name, path)| (name.clone(), CoverSource::File(path.clone())))
            .collect(),
        None => desired_covers(&album.folder_abs, Some(album)),
    }
}

fn produce_cover_bytes(src: &CoverSource) -> Option<Vec<u8>> {
    match src {
        CoverSource::File(p) => std::fs::read(p).ok(),
        CoverSource::Embedded(audio) => {
            let tagged = Probe::open(audio).ok()?.read().ok()?;
            let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
            tag.pictures().first().map(|pic| pic.data().to_vec())
        }
    }
}

/// Diff-aware cover sync for one music entry folder (mirrors the video
/// sync_cached_images_for_entry conventions: cache under <rel>/covers/ with a
/// covers_thumb/ sibling the grid loads directly).
async fn sync_music_covers(
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    entry_rel: &str,
    desired: &[(String, CoverSource)],
) -> Result<(), String> {
    let cache_dir = cache_base.join(entry_rel).join("covers");
    let thumb_dir = cache_base.join(entry_rel).join("covers_thumb");

    let db_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT source_filename, cached_path FROM cached_images
         WHERE library_id = ? AND entry_folder_path = ? AND image_type = 'cover' AND origin = 'library'",
    )
    .bind(library_id)
    .bind(entry_rel)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;

    let want: HashSet<&str> = desired.iter().map(|(n, _)| n.as_str()).collect();
    for (filename, cached_path) in &db_rows {
        if !want.contains(filename.as_str()) {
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
        }
    }

    let have: HashSet<String> = db_rows.into_iter().map(|(f, _)| f).collect();
    let _ = std::fs::create_dir_all(&cache_dir);
    let _ = std::fs::create_dir_all(&thumb_dir);
    for (filename, source) in desired {
        if have.contains(filename) {
            continue;
        }
        let Some(bytes) = produce_cover_bytes(source) else { continue };
        let cached = cache_dir.join(filename);
        if std::fs::write(&cached, &bytes).is_err() {
            continue;
        }
        // Same undecodable-format fallback as the video pipeline (AVIF et al).
        let thumbed = image::load_from_memory(&bytes)
            .ok()
            .and_then(|img| img.thumbnail(600, 900).save(thumb_dir.join(filename)).ok())
            .is_some();
        if !thumbed {
            let _ = std::fs::copy(&cached, thumb_dir.join(filename));
        }
        sqlx::query(
            "INSERT OR REPLACE INTO cached_images
                (library_id, entry_folder_path, image_type, source_filename, cached_path, origin)
             VALUES (?, ?, 'cover', ?, ?, 'library')",
        )
        .bind(library_id)
        .bind(entry_rel)
        .bind(filename)
        .bind(cached.to_string_lossy().to_string())
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// DB insertion / reconciliation
// ---------------------------------------------------------------------------

async fn entry_type_id(pool: &SqlitePool, name: &str) -> Result<i64, String> {
    let row: (i64,) = sqlx::query_as("SELECT id FROM media_entry_type WHERE name = ?")
        .bind(name)
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(row.0)
}

/// Earliest dated release's date, for the album row.
pub(crate) fn album_release_date(album: &ScannedAlbum) -> Option<String> {
    album
        .releases
        .iter()
        .filter_map(|r| r.tracks.iter().filter_map(|t| t.date.clone()).min())
        .min()
}

fn release_date_of(release: &ScannedRelease) -> Option<String> {
    release.tracks.iter().filter_map(|t| t.date.clone()).min()
}

/// Album tag that names a release: the FIRST disc alone decides (user rule —
/// a bonus disc's own tag, like Death Magnetic's "Demo Magnetic" demos, must
/// never outvote or tie the main disc). Within that disc it's a majority
/// vote, ties broken by track order — never HashMap iteration order. "First
/// disc" is the lowest disc number present, so a split-off disc-2 release
/// still votes with its own tracks. An untagged first disc falls back to a
/// vote over every track.
fn majority_album_tag(tracks: &[ScannedTrack]) -> Option<String> {
    fn vote(ordered: &[&ScannedTrack]) -> Option<String> {
        let mut counts: HashMap<&str, (usize, usize)> = HashMap::new(); // tag → (votes, first index)
        for (i, t) in ordered.iter().enumerate() {
            if !t.album.is_empty() {
                counts.entry(t.album.as_str()).or_insert((0, i)).0 += 1;
            }
        }
        counts
            .into_iter()
            .max_by(|(_, (an, ai)), (_, (bn, bi))| an.cmp(bn).then(bi.cmp(ai)))
            .map(|(v, _)| v.to_string())
    }
    let mut ordered: Vec<&ScannedTrack> = tracks.iter().collect();
    ordered.sort_by_key(|t| (t.disc_number, t.track_number.unwrap_or(i64::MAX)));
    let first_disc = ordered.first().map(|t| t.disc_number)?;
    let disc_one: Vec<&ScannedTrack> =
        ordered.iter().copied().filter(|t| t.disc_number == first_disc).collect();
    vote(&disc_one).or_else(|| vote(&ordered))
}

/// This release's OWN title: the majority album tag of ITS tracks (the album
/// row keeps the group title). Combined-in sources keep showing their
/// original names — "So Far Gone" the EP vs the mixtape. None = untagged.
fn release_title_of(release: &ScannedRelease) -> Option<String> {
    majority_album_tag(&release.tracks)
}

fn release_disc_count(release: &ScannedRelease) -> i64 {
    release.tracks.iter().map(|t| t.disc_number).max().unwrap_or(1)
}

fn release_mb_id(release: &ScannedRelease) -> Option<String> {
    release.tracks.iter().find_map(|t| t.mb_release_id.clone())
}

/// Release-type classification for the album card / artist subtitles. Real
/// type tags are rare outside Picard libraries, so this is the standard
/// heuristic: compilation via the iTunes flag or a Various Artists credit,
/// then track count of the default release (≤3 single, 4–6 EP, else album).
/// Future MusicBrainz matching can overwrite album_type with the real value.
pub(crate) fn album_type_of(album: &ScannedAlbum) -> &'static str {
    let def = &album.releases[album.default_release];
    let flagged = def.tracks.iter().filter(|t| t.flag_compilation).count() * 2 > def.tracks.len();
    if flagged || album_artist_of(album).eq_ignore_ascii_case("various artists") {
        return "compilation";
    }
    match def.tracks.len() {
        0..=3 => "single",
        4..=6 => "ep",
        _ => "album",
    }
}

/// Album (release-group) title: the default release's album tag by majority
/// (same deterministic vote as release titles — ties go to disc/track order).
pub(crate) fn album_title_of(album: &ScannedAlbum) -> String {
    let def = &album.releases[album.default_release];
    majority_album_tag(&def.tracks).unwrap_or_else(|| {
        album
            .folder_abs
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
    })
}

/// Ordering key within a release/container: numbered tracks by disc+number,
/// unnumbered ones after them in file order (`idx` = the track's position in
/// the release's filename-sorted list).
fn track_sort_order(t: &ScannedTrack, idx: usize) -> i64 {
    match t.track_number {
        Some(n) => t.disc_number * 1_000_000 + n * 1000,
        None => t.disc_number * 1_000_000 + 900_000 + idx as i64,
    }
}

async fn insert_track_rows(
    pool: &SqlitePool,
    library_id: &str,
    album_entry_id: i64,
    track_type: i64,
    release_id: i64,
    t: &ScannedTrack,
    sort_order: i64,
) -> Result<i64, String> {
    let res = sqlx::query(
        "INSERT INTO media_entry (library_id, parent_id, entry_type_id) VALUES (?, ?, ?)",
    )
    .bind(library_id)
    .bind(album_entry_id)
    .bind(track_type)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    let id = res.last_insert_rowid();
    sqlx::query(
        "INSERT INTO track (id, title, sort_title, file_path, sort_order, track_number, disc_number, runtime, audio_hash, content_size, content_mtime)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(&t.title)
    .bind(generate_sort_title(&t.title, "en"))
    .bind(&t.rel)
    .bind(sort_order)
    .bind(t.track_number)
    .bind(t.disc_number)
    .bind(t.duration_secs)
    .bind(&t.audio_hash)
    .bind(t.content_size)
    .bind(t.content_mtime)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    write_track_side_tables(pool, id, release_id, t, true).await?;
    Ok(id)
}

/// `write_credits: false` preserves existing track_credit rows — used when
/// reconciling albums whose credits MusicBrainz already provided (tag-parsed
/// credits must not clobber them on rescan). Ends by re-stomping any user
/// overrides, so every bulk write path respects edits.
pub(crate) async fn write_track_side_tables(
    pool: &SqlitePool,
    track_id: i64,
    release_id: i64,
    t: &ScannedTrack,
    write_credits: bool,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO track_release (track_id, release_id) VALUES (?, ?)
         ON CONFLICT(track_id) DO UPDATE SET release_id = excluded.release_id",
    )
    .bind(track_id)
    .bind(release_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    sqlx::query(
        "INSERT INTO track_meta (track_id, artist_name, mb_recording_id, codec, bitrate_kbps, sample_rate_hz, bitrate_mode)
         VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(track_id) DO UPDATE SET
            artist_name = excluded.artist_name,
            mb_recording_id = excluded.mb_recording_id,
            codec = excluded.codec,
            bitrate_kbps = excluded.bitrate_kbps,
            sample_rate_hz = excluded.sample_rate_hz,
            bitrate_mode = excluded.bitrate_mode",
    )
    .bind(track_id)
    .bind(t.artist.as_deref().unwrap_or(&t.album_artist))
    .bind(&t.mb_recording_id)
    .bind(&t.codec)
    .bind(t.bitrate_kbps)
    .bind(t.sample_rate_hz)
    .bind(&t.bitrate_mode)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    if write_credits {
        // Rebuild the ordered credit list.
        sqlx::query("DELETE FROM track_credit WHERE track_id = ?")
            .bind(track_id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        for (i, name) in t.credits.iter().enumerate() {
            sqlx::query("INSERT INTO track_credit (track_id, position, name) VALUES (?, ?, ?)")
                .bind(track_id)
                .bind(i as i64)
                .bind(name)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    // The track's TAG tier — what the FILE said (snapshotted before the
    // overlay) — stored so the per-tier view, the editors' "file says"
    // hints and the tag writer's diffs never need the file. A field whose
    // tag changed since the last scan sheds its MB value and edit (the
    // overlay already left that field at the file's value this scan). A
    // changed TITLE is the track's identity moving: the recording match
    // and every upper tier go with it.
    let changed = crate::music_edit::store_tag_tier(pool, track_id, &t.tag_tier).await?;
    if changed.iter().any(|f| f == "title") {
        crate::music_mb::clear_mb_id(pool, track_id, crate::music_mb::MB_RECORDING).await?;
        for field in tag_fields::tag_keys() {
            crate::music_edit::invalidate_field(pool, track_id, field).await?;
        }
    }
    // A sound has no album to keep its genres on: they are the sound's own
    // (track_genre) — its categories in a Sounds library.
    if t.sound {
        write_track_genres(pool, track_id, &t.genres).await?;
    }
    Ok(())
}

/// Make a sound track's own genres (track_genre) the ones given. Written
/// only when they differ: nearly every refresh finds them as they were.
async fn write_track_genres(pool: &SqlitePool, track_id: i64, genres: &[String]) -> Result<(), String> {
    let wanted: HashSet<&str> = genres.iter().map(|g| g.trim()).filter(|g| !g.is_empty()).collect();
    let have: Vec<(String,)> = sqlx::query_as(
        "SELECT g.name FROM track_genre tg JOIN genre g ON g.id = tg.genre_id WHERE tg.track_id = ?",
    )
    .bind(track_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    if have.len() == wanted.len() && have.iter().all(|(g,)| wanted.contains(g.as_str())) {
        return Ok(());
    }
    sqlx::query("DELETE FROM track_genre WHERE track_id = ?")
        .bind(track_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    for g in wanted {
        sqlx::query("INSERT OR IGNORE INTO genre (name) VALUES (?)")
            .bind(g)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        sqlx::query("INSERT OR IGNORE INTO track_genre (track_id, genre_id) SELECT ?, id FROM genre WHERE name = ?")
            .bind(track_id)
            .bind(g)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// A Sounds library keeps no creator (their call, 2026-12-21): a sound is a
/// title, a length and its categories. Whatever the file's artist tag says
/// stays in the file (and in the track's tag tier); it just isn't carried
/// onto the row, so nothing shows it and no artist is made from it.
pub(crate) fn drop_sound_creators(tracks: &mut [ScannedTrack]) {
    for t in tracks.iter_mut().filter(|t| t.sound) {
        t.artist = None;
        t.credits.clear();
    }
}

/// The category a sound takes from WHERE IT SITS, for a sound with no genre
/// of its own (most sound files carry no tags at all): the folder it is
/// in. `folders` = the folders above the file, below the top folder of its
/// library. None = it sits in the top folder itself, or somewhere under a
/// "misc" folder — nowhere that says what it is.
pub(crate) fn sound_folder_category(folders: &[&str]) -> Option<String> {
    if folders.iter().any(|c| is_misc_component(c)) {
        return None;
    }
    folders.last().map(|leaf| leaf.trim().to_string()).filter(|leaf| !leaf.is_empty())
}

/// A path's folders, top first, without its file name; either slash.
pub(crate) fn folders_of(path: &str) -> Vec<String> {
    let norm = path.replace('\\', "/");
    let mut comps: Vec<String> = norm.split('/').filter(|c| !c.is_empty()).map(str::to_string).collect();
    comps.pop();
    comps
}

/// The TAG tier of the album's editable fields — what the files say, stored
/// so "Clear overrides" and the Sources view can read the tags back without
/// a rescan. Same derivations the column writes use; an absent date is
/// stored as '' (a real "none", unlike the MB marker).
///
/// A field whose tag value changed since the last scan sheds its MB value
/// and user edit (store_tag_tier). A change to the album's IDENTITY — its
/// title or artist credits — also forgets its MusicBrainz match outright:
/// the group and pins were claims about what this album was.
///
/// `retagged`: a member FILE changed since the last scan. The album's
/// values are DERIVED from its membership, which waverunner itself moves
/// with every combine, split and regrouping edit — a derived title that
/// changed with no file changing is not the base moving, so the tiers
/// above it and the match stand, and the derivation is stored quietly
/// (2026-10-20: merges were losing the title the combine had just
/// written, and a keeper's match could go the same way).
async fn write_album_tag_tier(
    pool: &SqlitePool,
    library_id: &str,
    album_id: i64,
    album: &ScannedAlbum,
    retagged: bool,
) -> Result<(), String> {
    let pairs = album_tag_values(album)?;
    if !retagged {
        return crate::music_edit::set_tag_tier_quiet(pool, album_id, &pairs).await;
    }
    let changed = crate::music_edit::store_tag_tier(pool, album_id, &pairs).await?;
    if changed.iter().any(|f| f == "title" || f == "artist_credits") {
        crate::music_mb::forget_album_match(pool, library_id, album_id).await?;
    }
    Ok(())
}

/// The scanner's display identity of an album: album artist + title,
/// lowercased. The durable record is `album_identity`, which also holds the
/// GROUPING KEY the rescan's row claim matches on (ScannedAlbum::key).
pub(crate) fn scanned_identity(album: &ScannedAlbum) -> (String, String) {
    (album_artist_of(album).to_lowercase(), album_title_of(album).to_lowercase())
}

async fn write_album_identity(
    pool: &SqlitePool,
    album_id: i64,
    album: &ScannedAlbum,
) -> Result<(), String> {
    let (artist, title) = scanned_identity(album);
    sqlx::query(
        "INSERT OR REPLACE INTO album_identity (album_id, key, artist, title) VALUES (?, ?, ?, ?)",
    )
    .bind(album_id)
    .bind(&album.key)
    .bind(artist)
    .bind(title)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Majority value of one registry field across a release's tracks (the
/// label and catalogue number the release header shows). "" = none.
fn release_majority_field(release: &ScannedRelease, key: &str) -> Option<String> {
    vote_first(
        release
            .tracks
            .iter()
            .map(|t| tag_fields::get(t, key))
            .filter(|v| !v.is_empty()),
    )
}

/// The album's TAG-tier values as the scanner derives them from a scanned
/// album — the one derivation shared by the rescan (above) and the tag
/// writer, which re-reads the files it wrote and stores exactly what the
/// next rescan will see, so a write of waverunner's own never reads as an
/// external retag.
pub(crate) fn album_tag_values(album: &ScannedAlbum) -> Result<Vec<(&'static str, String)>, String> {
    let mut names = album_credit_names(album);
    if names.is_empty() {
        let solo = album_artist_of(album);
        if !solo.is_empty() {
            names.push(solo);
        }
    }
    let mut genres: Vec<String> = album
        .releases
        .iter()
        .flat_map(|r| r.tracks.iter())
        .flat_map(|t| t.genres.iter().cloned())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    genres.sort();
    Ok(vec![
        ("title", album_title_of(album)),
        ("release_date", album_release_date(album).unwrap_or_default()),
        ("album_type", album_type_of(album).to_string()),
        ("genres", serde_json::to_string(&genres).map_err(|e| e.to_string())?),
        ("artist_credits", serde_json::to_string(&names).map_err(|e| e.to_string())?),
    ])
}

/// One-file read with the SCANNER's disc-folder context: a file inside a
/// disc-named folder ("CD2", "Disc 1 (Jupiter)") gets that number when its
/// own tag has none — the same fallback walk_audio applies, so the result
/// matches what a rescan would store for this path. Tags only: the audio
/// hash and the bitrate mode are left out (see read_track).
pub(crate) fn read_track_in_place(abs: &Path, rel: &str) -> Result<ScannedTrack, String> {
    let disc_no = Path::new(rel)
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| disc_folder_number(&n.to_string_lossy()));
    read_track(abs, rel, disc_no, None, false)
}

async fn link_album_genres(
    pool: &SqlitePool,
    album_entry_id: i64,
    album: &ScannedAlbum,
) -> Result<(), String> {
    let mut genres: HashSet<String> = HashSet::new();
    for r in &album.releases {
        for t in &r.tracks {
            for g in &t.genres {
                genres.insert(g.clone());
            }
        }
    }
    // Rewritten whole: the union of the tracks' effective genres.
    sqlx::query("DELETE FROM album_genre WHERE album_id = ?")
        .bind(album_entry_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    for g in genres {
        sqlx::query("INSERT OR IGNORE INTO genre (name) VALUES (?)")
            .bind(&g)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        sqlx::query(
            "INSERT OR IGNORE INTO album_genre (album_id, genre_id)
             SELECT ?, id FROM genre WHERE name = ?",
        )
        .bind(album_entry_id)
        .bind(&g)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Insert a freshly scanned album (entry + rows + releases + tracks + covers).
/// Albums carry NO artist parent — membership on artist pages is entirely the
/// album_artist_credit rows written at the end of this function. (Loose
/// containers are the one deliberate exception; see ensure_loose_container.)
async fn insert_album(
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    album: &ScannedAlbum,
    sort_order: i64,
) -> Result<i64, String> {
    let album_type = entry_type_id(pool, "album").await?;
    let track_type = entry_type_id(pool, "track").await?;

    let title = album_title_of(album);
    let res = sqlx::query(
        "INSERT INTO media_entry (library_id, parent_id, entry_type_id) VALUES (?, NULL, ?)",
    )
    .bind(library_id)
    .bind(album_type)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    let album_entry_id = res.last_insert_rowid();

    let def = &album.releases[album.default_release];
    sqlx::query(
        "INSERT INTO album (id, title, sort_title, folder_path, sort_order, release_date, disc_count, album_type)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(album_entry_id)
    .bind(&title)
    .bind(generate_sort_title(&title, "en"))
    .bind(&album.folder_rel)
    .bind(sort_order)
    .bind(album_release_date(album))
    .bind(release_disc_count(def))
    .bind(album_type_of(album))
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;

    set_sound_marker(pool, album_entry_id, album_is_sound(album)).await?;

    if let Some(rg) = album
        .releases
        .iter()
        .find_map(|r| r.tracks.iter().find_map(|t| t.mb_release_group_id.clone()))
    {
        sqlx::query(
            "UPDATE album SET mb_release_group_id = ? WHERE id = ?",
        )
        .bind(rg)
        .bind(album_entry_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    }

    for (i, release) in album.releases.iter().enumerate() {
        let release_id =
            insert_release_row(pool, album_entry_id, release, i == album.default_release).await?;
        for (ti, t) in release.tracks.iter().enumerate() {
            insert_track_rows(
                pool,
                library_id,
                album_entry_id,
                track_type,
                release_id,
                t,
                track_sort_order(t, ti),
            )
            .await?;
        }
    }

    write_album_credits(pool, album_entry_id, album).await?;
    link_album_genres(pool, album_entry_id, album).await?;
    // A fresh entity has no stored tier to compare against: nothing can
    // invalidate, whatever is passed.
    write_album_tag_tier(pool, library_id, album_entry_id, album, true).await?;
    write_album_identity(pool, album_entry_id, album).await?;
    sync_music_covers(
        pool,
        library_id,
        cache_base,
        &album.folder_rel,
        &album_covers(album),
    )
    .await?;
    // The album-level fields (title, date, type) resolve over the tag tier
    // just stored: a user rename or MusicBrainz's group title wins the column.
    crate::music_edit::resolve_album_fields(pool, album_entry_id, true).await?;
    apply_release_prefs(pool, album_entry_id).await?;
    Ok(album_entry_id)
}

/// A new album some of whose tracks are ALREADY rows of the library, under
/// another album — a server library's album leaving one that was built from
/// several of the server's (linked releases coming apart, remote.rs). Its row
/// is made bare and then built the way a claimed row is, so those tracks are
/// taken over by path and keep their ids — and with them their plays, hearts
/// and playlist places — where `insert_album` would write new rows and leave
/// the old ones to the sweep. (A library of files gets the same from the
/// sweep's hash rescue; a server's songs have no hashes to go by.)
async fn insert_album_taking_tracks(
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    album: &ScannedAlbum,
    sort_order: i64,
    existing_tracks: &mut HashMap<String, i64>,
    snapshots: &HashMap<i64, TrackSnapshot>,
) -> Result<i64, String> {
    let album_type = entry_type_id(pool, "album").await?;
    let res = sqlx::query("INSERT INTO media_entry (library_id, parent_id, entry_type_id) VALUES (?, NULL, ?)")
        .bind(library_id)
        .bind(album_type)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    let album_entry_id = res.last_insert_rowid();
    let title = album_title_of(album);
    sqlx::query("INSERT INTO album (id, title, sort_title, folder_path, sort_order) VALUES (?, ?, ?, ?, ?)")
        .bind(album_entry_id)
        .bind(&title)
        .bind(generate_sort_title(&title, "en"))
        .bind(&album.folder_rel)
        .bind(sort_order)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    reconcile_album(pool, library_id, cache_base, album_entry_id, album, existing_tracks, snapshots).await?;
    Ok(album_entry_id)
}

/// Does a scanned album hold a track that is already a row of the library?
fn holds_known_track(album: &ScannedAlbum, existing_tracks: &HashMap<String, i64>) -> bool {
    album.releases.iter().flat_map(|r| r.tracks.iter()).any(|t| existing_tracks.contains_key(&t.rel))
}

/// One album_release row from a scanned release — every column the scanner
/// derives, the effective-tag majorities (label, catalogue number) included.
async fn insert_release_row(
    pool: &SqlitePool,
    album_entry_id: i64,
    release: &ScannedRelease,
    is_default: bool,
) -> Result<i64, String> {
    let res = sqlx::query(
        "INSERT INTO album_release (album_id, label, folder_path, release_date, mb_release_id, is_default, disc_count, title, cue_pre_emphasis, label_name, catalog_number)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(album_entry_id)
    .bind(&release.label)
    .bind(&release.folder_rel)
    .bind(release_date_of(release))
    .bind(release_mb_id(release))
    .bind(is_default as i64)
    .bind(release_disc_count(release))
    .bind(release_title_of(release))
    .bind(release.cue_pre_emphasis as i64)
    .bind(release_majority_field(release, "label"))
    .bind(release_majority_field(release, "catalog_number"))
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    let release_id = res.last_insert_rowid();
    write_disc_subtitles(pool, release_id, release).await?;
    Ok(release_id)
}

/// Re-stomp the user's per-release preferences (custom label, chosen default)
/// onto freshly rebuilt album_release rows. Prefs key on FOLDER because the
/// rows themselves get new ids every rescan; a pref whose folder no longer
/// exists simply matches nothing.
pub(crate) async fn apply_release_prefs(pool: &SqlitePool, album_id: i64) -> Result<(), String> {
    let prefs: Vec<(String, Option<String>, i64)> = sqlx::query_as(
        "SELECT folder_path, label, is_default FROM album_release_pref WHERE album_id = ?",
    )
    .bind(album_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    if prefs.is_empty() {
        return Ok(());
    }
    for (folder, label, _) in &prefs {
        if let Some(label) = label {
            sqlx::query("UPDATE album_release SET label = ? WHERE album_id = ? AND folder_path = ?")
                .bind(label)
                .bind(album_id)
                .bind(folder)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    if let Some((folder, _, _)) = prefs.iter().find(|(_, _, d)| *d != 0) {
        let hit: Option<(i64,)> =
            sqlx::query_as("SELECT id FROM album_release WHERE album_id = ? AND folder_path = ?")
                .bind(album_id)
                .bind(folder)
                .fetch_optional(pool)
                .await
                .map_err(|e| e.to_string())?;
        if let Some((rid,)) = hit {
            sqlx::query("UPDATE album_release SET is_default = (id = ?) WHERE album_id = ?")
                .bind(rid)
                .bind(album_id)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Tag-truth disc names for one release: first non-empty DISCSUBTITLE per
/// disc, written alongside the release row it hangs off (rebuilt every scan;
/// reconcile's DELETE of album_release cascades these away first). User
/// renames live in disc_title_pref and overlay at read time.
async fn write_disc_subtitles(
    pool: &SqlitePool,
    release_id: i64,
    release: &ScannedRelease,
) -> Result<(), String> {
    let mut titles: Vec<(i64, &str)> = Vec::new();
    for t in &release.tracks {
        if let Some(s) = t.disc_subtitle.as_deref().filter(|s| !s.is_empty()) {
            if !titles.iter().any(|(d, _)| *d == t.disc_number) {
                titles.push((t.disc_number, s));
            }
        }
    }
    for (disc_no, title) in titles {
        sqlx::query(
            "INSERT INTO release_disc_subtitle (release_id, disc_no, title) VALUES (?, ?, ?)
             ON CONFLICT(release_id, disc_no) DO UPDATE SET title = excluded.title",
        )
        .bind(release_id)
        .bind(disc_no)
        .bind(title)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// A release's disc names as shown — the tracks' effective disc_subtitle
/// (user rename, else the pinned pressing's medium title, else the
/// DISCSUBTITLE tag), as the scanner stamped them per disc. Sorted by disc.
pub(crate) async fn resolved_disc_titles(
    pool: &SqlitePool,
    release_id: i64,
) -> Result<Vec<(i64, String)>, String> {
    let mut disc_titles: Vec<(i64, String)> = sqlx::query_as(
        "SELECT disc_no, title FROM release_disc_subtitle WHERE release_id = ?",
    )
    .bind(release_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    disc_titles.sort_by_key(|(d, _)| *d);
    Ok(disc_titles)
}

/// What the database holds for a track, read once per rescan (one query
/// over the library) so reconcile can tell an UNCHANGED track — same file
/// stamp, same effective values, same home — and skip rewriting its rows.
/// On a steady library that is nearly every track, and the rewrite was six
/// to eight autocommitted statements per track plus the tag-tier compare
/// (2026-10-19: a full rescan crawled through the build stage).
pub(crate) struct TrackSnapshot {
    title: String,
    track_number: Option<i64>,
    disc_number: Option<i64>,
    runtime: Option<i64>,
    audio_hash: Option<String>,
    content_size: Option<i64>,
    content_mtime: Option<i64>,
    sort_order: Option<i64>,
    parent_id: Option<i64>,
    artist_name: Option<String>,
    mb_recording_id: Option<String>,
    /// The ordered credit names joined by U+001F; None = no rows.
    credits: Option<String>,
    /// Its tag tier has been stored (every track inserted by the scanner
    /// has one — the guard keeps a never-stamped row on the full path).
    tag_tier_stamped: bool,
}

pub(crate) async fn load_track_snapshots(
    pool: &SqlitePool,
    library_id: &str,
) -> Result<HashMap<i64, TrackSnapshot>, String> {
    type Row = (
        i64,
        String,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<String>,
        Option<String>,
        Option<String>,
        i64,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT t.id, t.title, t.track_number, t.disc_number, t.runtime, t.audio_hash,
                t.content_size, t.content_mtime, t.sort_order, me.parent_id,
                m.artist_name, m.mb_recording_id,
                (SELECT GROUP_CONCAT(name, char(31)) FROM
                    (SELECT c.name FROM track_credit c WHERE c.track_id = t.id ORDER BY c.position)),
                EXISTS (SELECT 1 FROM field_override f
                        WHERE f.entity_id = t.id AND f.field = 'title' AND f.tier = 'tag')
         FROM track t
         JOIN media_entry me ON me.id = t.id
         LEFT JOIN track_meta m ON m.track_id = t.id
         WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(id, title, track_number, disc_number, runtime, audio_hash, content_size, content_mtime, sort_order, parent_id, artist_name, mb_recording_id, credits, stamped)| {
            (
                id,
                TrackSnapshot {
                    title,
                    track_number,
                    disc_number,
                    runtime,
                    audio_hash,
                    content_size,
                    content_mtime,
                    sort_order,
                    parent_id,
                    artist_name,
                    mb_recording_id,
                    credits,
                    tag_tier_stamped: stamped != 0,
                },
            )
        })
        .collect())
}

/// The file itself is as the last scan saw it: a known, identical stamp
/// (size and mtime), so its tags are too. Narrower than track_unchanged —
/// a track a combine poured onto another album has a new home and a new
/// position, but its file never moved.
fn file_unchanged(t: &ScannedTrack, s: &TrackSnapshot) -> bool {
    s.tag_tier_stamped
        && t.content_size.is_some()
        && t.content_mtime.is_some()
        && s.content_size == t.content_size
        && s.content_mtime == t.content_mtime
}

/// An unchanged track: the file's stamp is known and the same (so its tags,
/// codec and hash are too), every effective value the columns cache is the
/// same (so no tier moved under it either), and it already lives on this
/// album at this position.
fn track_unchanged(t: &ScannedTrack, s: &TrackSnapshot, album_id: i64, sort_order: i64) -> bool {
    let credits = if t.credits.is_empty() { None } else { Some(t.credits.join("\u{1f}")) };
    file_unchanged(t, s)
        && s.title == t.title
        && s.track_number == t.track_number
        && s.disc_number == Some(t.disc_number)
        && s.runtime == Some(t.duration_secs)
        && s.audio_hash == t.audio_hash
        && s.sort_order == Some(sort_order)
        && s.parent_id == Some(album_id)
        && s.artist_name.as_deref() == Some(t.artist.as_deref().unwrap_or(&t.album_artist))
        && s.mb_recording_id == t.mb_recording_id
        && s.credits == credits
}

/// Part of every album stamp. Bump it when the build half starts writing
/// something different for the SAME scanned album: every stored stamp then
/// stops matching, and the next refresh builds each album once more.
const ALBUM_STAMP_VERSION: u32 = 1;

/// A digest of everything the build half reads from a scanned album, and
/// the album's place among its artist's albums. Two refreshes that find the
/// same album produce the same stamp, so (see album_settled) the second
/// has nothing to write for it. Stored in album_scan_stamp.
fn album_stamp(album: &ScannedAlbum, sort_order: i64) -> i64 {
    use std::fmt::Write as _;
    // Each shape is taken apart WITHOUT `..` on purpose: a field added to
    // one of them doesn't compile until it is put in the digest here. A
    // field left out would mean an album that changed reads as unchanged.
    let ScannedAlbum { folder_rel, folder_abs, releases, default_release, key, cover_files } = album;
    let mut s = String::new();
    let _ = write!(
        s,
        "{ALBUM_STAMP_VERSION} {sort_order} {:?}",
        (folder_rel, folder_abs, default_release, key, cover_files, releases.len())
    );
    for release in releases {
        let ScannedRelease { label, folder_rel, folder_abs, tracks, cue_pre_emphasis } = release;
        let _ = write!(s, "{:?}", (label, folder_rel, folder_abs, cue_pre_emphasis, tracks.len()));
        for t in tracks {
            let ScannedTrack {
                rel,
                abs,
                title,
                artist,
                album_artist,
                album,
                track_number,
                disc_number,
                date,
                genres,
                duration_secs,
                codec,
                bitrate_kbps,
                sample_rate_hz,
                bitrate_mode,
                disc_subtitle,
                stacked_tags,
                mb_recording_id,
                mb_release_id,
                mb_release_group_id,
                flag_compilation,
                credits,
                sound,
                album_artist_credits,
                audio_hash,
                content_size,
                content_mtime,
                extra,
                release_key,
                identity_key,
                tag_tier,
            } = t;
            // A map lists its entries in no fixed order.
            let mut extra: Vec<(&&str, &String)> = extra.iter().collect();
            extra.sort();
            let _ = write!(
                s,
                "{:?}",
                (
                    (rel, abs, title, artist, album_artist, album, track_number, disc_number),
                    (date, genres, duration_secs, codec, bitrate_kbps, sample_rate_hz, bitrate_mode, disc_subtitle),
                    (stacked_tags, mb_recording_id, mb_release_id, mb_release_group_id, flag_compilation, credits),
                    (sound, album_artist_credits, audio_hash, content_size, content_mtime),
                    (extra, release_key, identity_key, tag_tier),
                )
            );
        }
    }
    xxhash_rust::xxh3::xxh3_64(s.as_bytes()) as i64
}

/// Is every track of a scanned album already a row of THIS album, exactly
/// as scanned (see track_unchanged)? With an unchanged stamp that leaves a
/// build nothing to write. A track that is new, changed, or sitting on
/// another album says no.
fn album_settled(
    album: &ScannedAlbum,
    album_id: i64,
    existing_tracks: &HashMap<String, i64>,
    snapshots: &HashMap<i64, TrackSnapshot>,
) -> bool {
    album.releases.iter().all(|r| {
        r.tracks.iter().enumerate().all(|(ti, t)| {
            existing_tracks
                .get(&t.rel)
                .and_then(|id| snapshots.get(id))
                .is_some_and(|s| track_unchanged(t, s, album_id, track_sort_order(t, ti)))
        })
    })
}

/// Record (Some) or forget (None) what an album was last built from.
async fn set_album_stamp(pool: &SqlitePool, album_id: i64, stamp: Option<i64>) -> Result<(), String> {
    match stamp {
        Some(stamp) => sqlx::query("INSERT OR REPLACE INTO album_scan_stamp (album_id, stamp) VALUES (?, ?)")
            .bind(album_id)
            .bind(stamp),
        None => sqlx::query("DELETE FROM album_scan_stamp WHERE album_id = ?").bind(album_id),
    }
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Reconcile an existing album entry against a fresh scan: update the album
/// row (including the canonical folder — the default edition can change when
/// siblings merge), rebuild the release rows, upsert tracks by file_path.
/// Tracks are matched from the LIBRARY-WIDE map and reparented onto this
/// album, so entry ids — and play history — survive sibling merges (e.g.
/// MBIDs appearing after a Picard pass fusing two previously separate
/// albums). Vanished files are handled by the caller's global sweep.
async fn reconcile_album(
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    album_entry_id: i64,
    album: &ScannedAlbum,
    existing_tracks: &mut HashMap<String, i64>,
    // What the rows held before this run (load_track_snapshots); a track
    // that matches its snapshot keeps its rows. Empty = rewrite everything.
    snapshots: &HashMap<i64, TrackSnapshot>,
) -> Result<(), String> {
    let track_type = entry_type_id(pool, "track").await?;

    // Did any member FILE change since the last scan — new to the library,
    // or a different size or mtime? Only then can a change in the album's
    // derived title or credits be a retag at the source (see
    // write_album_tag_tier). Empty snapshots = everything rewritten = the
    // old rule.
    let retagged = album.releases.iter().flat_map(|r| r.tracks.iter()).any(|t| {
        !existing_tracks
            .get(&t.rel)
            .and_then(|id| snapshots.get(id))
            .is_some_and(|s| file_unchanged(t, s))
    });

    // Tag tier FIRST: a changed identity tag forgets the album's match here,
    // so this same rescan rebuilds everything from tags — not one cycle late.
    write_album_tag_tier(pool, library_id, album_entry_id, album, retagged).await?;
    write_album_identity(pool, album_entry_id, album).await?;

    // Folder placement is re-derived every rescan — retyping a folder
    // (music ↔ sounds) flips its albums here.
    set_sound_marker(pool, album_entry_id, album_is_sound(album)).await?;

    // Every value below is EFFECTIVE already (the overlay ran before
    // grouping): MusicBrainz credits, the user's numbers, all of it. Nothing
    // is guarded, nothing is re-stomped after — the album-level fields
    // (title, date, type) resolve over their own tiers at the tail.
    let title = album_title_of(album);
    let def = &album.releases[album.default_release];
    sqlx::query(
        "UPDATE album SET title = ?, sort_title = ?, folder_path = ?, release_date = ?, disc_count = ?, album_type = ? WHERE id = ?",
    )
    .bind(&title)
    .bind(generate_sort_title(&title, "en"))
    .bind(&album.folder_rel)
    .bind(album_release_date(album))
    .bind(release_disc_count(def))
    .bind(album_type_of(album))
    .bind(album_entry_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;

    sqlx::query("UPDATE album SET mb_release_group_id = ? WHERE id = ?")
        .bind(release_group_id_of(album))
        .bind(album_entry_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;

    // Rebuild releases (track entry ids survive; membership is re-mapped).
    sqlx::query("DELETE FROM album_release WHERE album_id = ?")
        .bind(album_entry_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;

    for (i, release) in album.releases.iter().enumerate() {
        let release_id =
            insert_release_row(pool, album_entry_id, release, i == album.default_release).await?;

        for (ti, t) in release.tracks.iter().enumerate() {
            let sort_order = track_sort_order(t, ti);
            if let Some(track_id) = existing_tracks.remove(&t.rel) {
                // Unchanged (see track_unchanged): the releases were just
                // rebuilt, so the membership row is the one thing it still
                // needs. Everything else — the track row, its parent, its
                // codec row, its credits, the tag-tier compare — is as it was.
                if snapshots.get(&track_id).is_some_and(|s| track_unchanged(t, s, album_entry_id, sort_order)) {
                    sqlx::query(
                        "INSERT INTO track_release (track_id, release_id) VALUES (?, ?)
                         ON CONFLICT(track_id) DO UPDATE SET release_id = excluded.release_id",
                    )
                    .bind(track_id)
                    .bind(release_id)
                    .execute(pool)
                    .await
                    .map_err(|e| e.to_string())?;
                    continue;
                }
                sqlx::query(
                    "UPDATE track SET title = ?, sort_title = ?, sort_order = ?, track_number = ?, disc_number = ?, runtime = ?, audio_hash = ?, content_size = ?, content_mtime = ?
                     WHERE id = ?",
                )
                .bind(&t.title)
                .bind(generate_sort_title(&t.title, "en"))
                .bind(sort_order)
                .bind(t.track_number)
                .bind(t.disc_number)
                .bind(t.duration_secs)
                .bind(&t.audio_hash)
                .bind(t.content_size)
                .bind(t.content_mtime)
                .bind(track_id)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
                // Reparent — the track may have belonged to a sibling album
                // that just merged into this one.
                sqlx::query("UPDATE media_entry SET parent_id = ? WHERE id = ?")
                    .bind(album_entry_id)
                    .bind(track_id)
                    .execute(pool)
                    .await
                    .map_err(|e| e.to_string())?;
                write_track_side_tables(pool, track_id, release_id, t, true).await?;
            } else {
                insert_track_rows(
                    pool,
                    library_id,
                    album_entry_id,
                    track_type,
                    release_id,
                    t,
                    sort_order,
                )
                .await?;
            }
        }
    }

    write_album_credits(pool, album_entry_id, album).await?;
    link_album_genres(pool, album_entry_id, album).await?;
    sync_music_covers(
        pool,
        library_id,
        cache_base,
        &album.folder_rel,
        &album_covers(album),
    )
    .await?;
    crate::music_edit::resolve_album_fields(pool, album_entry_id, true).await?;
    apply_release_prefs(pool, album_entry_id).await?;
    Ok(())
}


// ---------------------------------------------------------------------------
// Loose-track containers
// ---------------------------------------------------------------------------

/// Find or create the hidden container album holding loose tracks under
/// `parent` (an artist entry id, or None for the library-root container that
/// takes artist-less tracks). Containers are flagged in loose_album and
/// excluded from every album-facing surface. Returns (album_id, release_id).
///
/// DELIBERATE EXCEPTION: containers are the only "albums" that still use
/// media_entry.parent_id. Real albums live on their album_artist_credit rows;
/// a container is per-artist infrastructure with exactly one owner by
/// definition, has no credit of its own, and its identity IS (library,
/// artist, sound) — the parent column states that directly.
async fn ensure_loose_container(
    pool: &SqlitePool,
    library_id: &str,
    parent: Option<i64>,
    // Sound loose tracks get their OWN container (also sound-marked), so
    // the album-level marker keeps covering every exclusion.
    sound: bool,
) -> Result<(i64, i64), String> {
    let marker = if sound {
        "AND EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = la.album_id)"
    } else {
        "AND NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = la.album_id)"
    };
    let existing: Option<(i64,)> = match parent {
        Some(pid) => sqlx::query_as(&format!(
            "SELECT la.album_id FROM loose_album la
             JOIN media_entry me ON me.id = la.album_id
             WHERE me.library_id = ? AND me.parent_id = ? {marker}",
        ))
        .bind(library_id)
        .bind(pid)
        .fetch_optional(pool)
        .await,
        None => sqlx::query_as(&format!(
            "SELECT la.album_id FROM loose_album la
             JOIN media_entry me ON me.id = la.album_id
             WHERE me.library_id = ? AND me.parent_id IS NULL {marker}",
        ))
        .bind(library_id)
        .fetch_optional(pool)
        .await,
    }
    .map_err(|e| e.to_string())?;

    let album_id = match existing {
        Some((id,)) => id,
        None => {
            let album_type = entry_type_id(pool, "album").await?;
            let res = sqlx::query(
                "INSERT INTO media_entry (library_id, parent_id, entry_type_id) VALUES (?, ?, ?)",
            )
            .bind(library_id)
            .bind(parent)
            .bind(album_type)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
            let id = res.last_insert_rowid();
            sqlx::query(
                "INSERT INTO album (id, title, sort_title, folder_path, sort_order) VALUES (?, '', '', '', 999999)",
            )
            .bind(id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
            sqlx::query("INSERT INTO loose_album (album_id) VALUES (?)")
                .bind(id)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
            set_sound_marker(pool, id, sound).await?;
            id
        }
    };

    let release: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM album_release WHERE album_id = ? AND is_default = 1")
            .bind(album_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?;
    let release_id = match release {
        Some((id,)) => id,
        None => {
            let res = sqlx::query(
                "INSERT INTO album_release (album_id, label, folder_path, is_default) VALUES (?, NULL, '', 1)",
            )
            .bind(album_id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
            res.last_insert_rowid()
        }
    };
    Ok((album_id, release_id))
}

/// Insert/refresh loose tracks under a container. Tracks are matched from the
/// library-wide map, so an album tag appearing or vanishing moves the same
/// entry (ids and play history survive). Loose tracks are never MB-matched,
/// so tag-parsed credits always write.
async fn reconcile_loose_tracks(
    pool: &SqlitePool,
    library_id: &str,
    container_id: i64,
    release_id: i64,
    tracks: &[ScannedTrack],
    existing_tracks: &mut HashMap<String, i64>,
) -> Result<(), String> {
    let track_type = entry_type_id(pool, "track").await?;
    for (ti, t) in tracks.iter().enumerate() {
        let sort_order = track_sort_order(t, ti);
        if let Some(track_id) = existing_tracks.remove(&t.rel) {
            sqlx::query(
                "UPDATE track SET title = ?, sort_title = ?, sort_order = ?, track_number = ?, disc_number = ?, runtime = ?
                 WHERE id = ?",
            )
            .bind(&t.title)
            .bind(generate_sort_title(&t.title, "en"))
            .bind(sort_order)
            .bind(t.track_number)
            .bind(t.disc_number)
            .bind(t.duration_secs)
            .bind(track_id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
            sqlx::query("UPDATE media_entry SET parent_id = ? WHERE id = ?")
                .bind(container_id)
                .bind(track_id)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
            write_track_side_tables(pool, track_id, release_id, t, true).await?;
        } else {
            insert_track_rows(pool, library_id, container_id, track_type, release_id, t, sort_order)
                .await?;
        }
    }
    Ok(())
}

/// Reserved "misc" folder check (junk-stripped, case-insensitive — `_misc`,
/// `~Misc`, `MISC` all match, mirroring is_scannable_dir's prefix rules):
/// a sound anywhere under such a folder takes no category from where it
/// sits (sound_folder_category).
fn is_misc_component(name: &str) -> bool {
    name.trim_start_matches(['~', '-', '_', ' ', '.'])
        .eq_ignore_ascii_case("misc")
}

async fn write_issues(
    pool: &SqlitePool,
    library_id: &str,
    issues: &[ScanIssue],
    // Sounds-typed base: recorded so the metadata center can leave them out.
    sound: bool,
) -> Result<(), String> {
    for issue in issues {
        sqlx::query("INSERT INTO music_scan_issue (library_id, file_path, reason, is_sound) VALUES (?, ?, ?, ?)")
            .bind(library_id)
            .bind(&issue.file_path)
            .bind(&issue.reason)
            .bind(sound as i64)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub async fn clear_issues(pool: &SqlitePool, library_id: &str) -> Result<(), String> {
    sqlx::query("DELETE FROM music_scan_issue WHERE library_id = ?")
        .bind(library_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Artist grouping (pure tags)
// ---------------------------------------------------------------------------

/// One tag-derived artist and everything scanned for them.
pub struct ScannedArtist {
    pub title: String,
    pub albums: Vec<ScannedAlbum>,
    /// Album-less tracks credited to this artist (via ALBUMARTIST/ARTIST
    /// tags); persisted under the artist's hidden loose container.
    pub loose: Vec<ScannedTrack>,
}

/// Scanned material that names no artist at all: albums whose tracks carry no
/// artist tags, and loose tracks with neither album nor artist. Persisted at
/// the library root (no artist entry is invented for them).
#[derive(Default)]
pub struct ScannedOrphans {
    pub albums: Vec<ScannedAlbum>,
    pub loose: Vec<ScannedTrack>,
}

/// Hash-as-hint rename/move migration, run before reconcile claims anything.
/// The audio fingerprint is a HINT, never identity: only pairs whose hash is
/// unique on BOTH sides (one vanished path, one appeared path) migrate;
/// every ambiguity — duplicate rips, split moves — falls through untouched
/// to the ordinary new-row + sweep path.
///
/// Phase A moves TRACK rows onto their new paths in place, so reconcile's
/// path map claims them and their ids — plays, loved, playlist links, user
/// overrides — simply survive. Phase B follows whole folders: when every
/// vanished track of an old release folder landed in exactly one new folder,
/// the folder-keyed state moves with it — album_release rows (so claim_album
/// finds the album and its entity-keyed state survives), release pins,
/// release/disc prefs, gap rows — and if the album's own folder moved, its
/// row and cover cache follow.
async fn migrate_moved_folders(
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    artists: &[ScannedArtist],
    orphans: &ScannedOrphans,
) -> Result<(), String> {
    struct NewSpot {
        hash: String,
        /// Release folder the file now lives under; empty for loose tracks
        /// (phase A only — loose tracks carry no folder-keyed state).
        release_folder: String,
        size: Option<i64>,
        mtime: Option<i64>,
    }
    let mut scanned: HashMap<String, NewSpot> = HashMap::new();
    let add_album = |scanned: &mut HashMap<String, NewSpot>, album: &ScannedAlbum| {
        for r in &album.releases {
            for t in &r.tracks {
                if let Some(h) = &t.audio_hash {
                    scanned.insert(
                        t.rel.clone(),
                        NewSpot {
                            hash: h.clone(),
                            release_folder: r.folder_rel.clone(),
                            size: t.content_size,
                            mtime: t.content_mtime,
                        },
                    );
                }
            }
        }
    };
    for a in artists {
        for al in &a.albums {
            add_album(&mut scanned, al);
        }
        for t in &a.loose {
            if let Some(h) = &t.audio_hash {
                scanned.insert(
                    t.rel.clone(),
                    NewSpot {
                        hash: h.clone(),
                        release_folder: String::new(),
                        size: t.content_size,
                        mtime: t.content_mtime,
                    },
                );
            }
        }
    }
    for al in &orphans.albums {
        add_album(&mut scanned, al);
    }
    for t in &orphans.loose {
        if let Some(h) = &t.audio_hash {
            scanned.insert(
                t.rel.clone(),
                NewSpot {
                    hash: h.clone(),
                    release_folder: String::new(),
                    size: t.content_size,
                    mtime: t.content_mtime,
                },
            );
        }
    }

    let db_rows: Vec<(i64, String, Option<String>, Option<i64>)> = sqlx::query_as(
        "SELECT t.id, t.file_path, t.audio_hash, me.parent_id FROM track t
         JOIN media_entry me ON me.id = t.id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;

    let db_paths: std::collections::HashSet<&str> =
        db_rows.iter().map(|(_, p, _, _)| p.as_str()).collect();
    let mut appeared_by_hash: HashMap<&str, Vec<&str>> = HashMap::new();
    for (rel, spot) in &scanned {
        if !db_paths.contains(rel.as_str()) {
            appeared_by_hash.entry(spot.hash.as_str()).or_default().push(rel.as_str());
        }
    }
    let mut vanished_by_hash: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, (_, p, h, _)) in db_rows.iter().enumerate() {
        if !scanned.contains_key(p) {
            if let Some(h) = h {
                vanished_by_hash.entry(h.as_str()).or_default().push(i);
            }
        }
    }
    // (db row index → the path its file now lives at), unique × unique only.
    let mut pair_by_old: HashMap<usize, String> = HashMap::new();
    for (hash, olds) in &vanished_by_hash {
        if olds.len() != 1 {
            continue;
        }
        let Some(news) = appeared_by_hash.get(hash) else { continue };
        if news.len() != 1 {
            continue;
        }
        pair_by_old.insert(olds[0], news[0].to_string());
    }
    if pair_by_old.is_empty() {
        return Ok(());
    }

    // Phase A: the track row follows its file.
    for (i, new_rel) in &pair_by_old {
        let (id, _, _, _) = &db_rows[*i];
        let spot = &scanned[new_rel];
        sqlx::query(
            "UPDATE track SET file_path = ?, content_size = ?, content_mtime = ? WHERE id = ?",
        )
        .bind(new_rel)
        .bind(spot.size)
        .bind(spot.mtime)
        .bind(id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    }

    // Phase B: whole release folders whose every vanished track migrated to
    // ONE new folder carry their folder-keyed state along.
    fn under(path: &str, folder: &str) -> bool {
        !folder.is_empty()
            && (path == folder
                || path
                    .strip_prefix(folder)
                    .is_some_and(|r| r.starts_with('/') || r.starts_with('\\')))
    }
    let rel_rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT ar.album_id, ar.folder_path FROM album_release ar
         JOIN media_entry me ON me.id = ar.album_id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let occupied: std::collections::HashSet<&str> = rel_rows
        .iter()
        .map(|(_, f)| f.as_str())
        .filter(|f| !f.is_empty())
        .collect();
    let mut moved: Vec<(i64, String, String)> = Vec::new();
    for (album_id, r_old) in &rel_rows {
        if r_old.is_empty() {
            continue;
        }
        let mut candidates: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut vanished_under = 0usize;
        let mut migrated = 0usize;
        for (i, (_, p, _, parent)) in db_rows.iter().enumerate() {
            if *parent == Some(*album_id) && under(p, r_old) && !scanned.contains_key(p) {
                vanished_under += 1;
                if let Some(new_rel) = pair_by_old.get(&i) {
                    let g = scanned[new_rel].release_folder.as_str();
                    if !g.is_empty() {
                        candidates.insert(g);
                        migrated += 1;
                    }
                }
            }
        }
        // Every vanished track must have migrated, all into one folder that
        // no existing entry already occupies — anything less is ambiguous.
        if vanished_under == 0 || migrated < vanished_under || candidates.len() != 1 {
            continue;
        }
        let g = *candidates.iter().next().unwrap();
        if occupied.contains(g) {
            continue;
        }
        moved.push((*album_id, r_old.clone(), g.to_string()));
    }
    for (album_id, r_old, g) in &moved {
        for table in [
            "album_release",
            "release_match",
            "album_release_pref",
            "album_release_note",
            "album_match_gap",
        ] {
            sqlx::query(&format!(
                "UPDATE {table} SET folder_path = ? WHERE album_id = ? AND folder_path = ?"
            ))
            .bind(g)
            .bind(album_id)
            .bind(r_old)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        }
        // Tracks of OTHER folders poured into the moved release (release_key
        // in the tag layer) follow it too.
        sqlx::query(
            "UPDATE field_override SET value = ? WHERE field = 'release_key' AND value = ?
               AND entity_id IN (SELECT id FROM media_entry WHERE library_id = ?)",
        )
        .bind(g)
        .bind(r_old)
        .bind(library_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
        // The album's own row and cover cache follow when its root folder is
        // the one that moved.
        let root: Option<(String, Option<String>)> =
            sqlx::query_as("SELECT folder_path, selected_cover FROM album WHERE id = ?")
                .bind(album_id)
                .fetch_optional(pool)
                .await
                .map_err(|e| e.to_string())?;
        let Some((album_folder, selected_cover)) = root else { continue };
        if &album_folder != r_old {
            continue;
        }
        sqlx::query("UPDATE album SET folder_path = ? WHERE id = ?")
            .bind(g)
            .bind(album_id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        let old_dir = cache_base.join(r_old);
        let new_dir = cache_base.join(g);
        if old_dir.exists() {
            if let Some(parent) = new_dir.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::rename(&old_dir, &new_dir);
        }
        let old_prefix = old_dir.to_string_lossy().to_string();
        let new_prefix = new_dir.to_string_lossy().to_string();
        let img_rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT source_filename, cached_path FROM cached_images
             WHERE library_id = ? AND entry_folder_path = ?",
        )
        .bind(library_id)
        .bind(&album_folder)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
        for (fname, cpath) in img_rows {
            let newp = if cpath.starts_with(&old_prefix) {
                format!("{new_prefix}{}", &cpath[old_prefix.len()..])
            } else {
                cpath.clone()
            };
            sqlx::query(
                "UPDATE cached_images SET entry_folder_path = ?, cached_path = ?
                 WHERE library_id = ? AND entry_folder_path = ? AND source_filename = ?",
            )
            .bind(g)
            .bind(&newp)
            .bind(library_id)
            .bind(&album_folder)
            .bind(&fname)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        }
        if let Some(sel) = selected_cover {
            if sel.starts_with(&old_prefix) {
                sqlx::query("UPDATE album SET selected_cover = ? WHERE id = ?")
                    .bind(format!("{new_prefix}{}", &sel[old_prefix.len()..]))
                    .bind(album_id)
                    .execute(pool)
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

/// Majority album-artist tag across an album's tracks.
/// An album is a SOUND album when any of its tracks came from a sounds base
/// (folder placement, not tags — "any" so a mixed oddity stays out of music
/// surfaces rather than leaking in).
fn album_is_sound(album: &ScannedAlbum) -> bool {
    album
        .releases
        .iter()
        .flat_map(|r| r.tracks.iter())
        .any(|t| t.sound)
}

/// Stamp/unstamp an album's sound marker to match the scan's verdict.
async fn set_sound_marker(pool: &SqlitePool, album_id: i64, sound: bool) -> Result<(), String> {
    if sound {
        sqlx::query("INSERT OR IGNORE INTO sound_album (album_id) VALUES (?)")
            .bind(album_id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
    } else {
        sqlx::query("DELETE FROM sound_album WHERE album_id = ?")
            .bind(album_id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Every track of the album in VOTE order: the default release first, then
/// the others as listed; within a release by disc, track number, then file
/// order. The majority votes below break ties on this order — never on
/// HashMap iteration, which is seeded per process: a three-way tie between
/// one-off duet credits picked a different winner every rescan, the album's
/// credits (its identity) "changed" each time, and the match was forgotten.
fn tracks_in_vote_order(album: &ScannedAlbum) -> Vec<&ScannedTrack> {
    let mut keyed: Vec<(usize, i64, i64, usize, &ScannedTrack)> = Vec::new();
    for (ri, r) in album.releases.iter().enumerate() {
        let rank = if ri == album.default_release { 0 } else { ri + 1 };
        for (ti, t) in r.tracks.iter().enumerate() {
            keyed.push((rank, t.disc_number, t.track_number.unwrap_or(i64::MAX), ti, t));
        }
    }
    keyed.sort_by_key(|(rank, d, n, i, _)| (*rank, *d, *n, *i));
    keyed.into_iter().map(|(_, _, _, _, t)| t).collect()
}

/// Most votes wins; a tie goes to the key that appeared FIRST.
fn vote_first<K: Eq + std::hash::Hash>(keys: impl IntoIterator<Item = K>) -> Option<K> {
    let mut counts: HashMap<K, (usize, usize)> = HashMap::new(); // key → (votes, first index)
    for (i, k) in keys.into_iter().enumerate() {
        counts.entry(k).or_insert((0, i)).0 += 1;
    }
    counts
        .into_iter()
        .max_by(|(_, (an, ai)), (_, (bn, bi))| an.cmp(bn).then(bi.cmp(ai)))
        .map(|(k, _)| k)
}

pub(crate) fn album_artist_of(album: &ScannedAlbum) -> String {
    let names: Vec<&str> =
        tracks_in_vote_order(album).into_iter().map(|t| t.album_artist.as_str()).collect();
    // An artist's votes count together however the name was typed; the album
    // then reads the spelling most of them used.
    let Some(winner) = vote_first(names.iter().map(|n| same_name_key(n))) else {
        return String::new();
    };
    vote_first(names.into_iter().filter(|n| same_name_key(n) == winner))
        .map(|v| v.to_string())
        .unwrap_or_default()
}

/// User split directives for one library: the source name (same_name_key) →
/// ordered member names ("jay-z & kanye west" → [JAY-Z, Kanye West]).
pub(crate) type ArtistSplits = HashMap<String, Vec<String>>;

pub(crate) async fn load_artist_splits(
    pool: &SqlitePool,
    library_id: &str,
) -> Result<ArtistSplits, String> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT source_name, members FROM artist_split WHERE library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .filter_map(|(src, members)| {
            let list: Vec<String> = serde_json::from_str(&members).ok()?;
            (list.len() >= 2).then(|| (same_name_key(&src), list))
        })
        .collect())
}

/// The member list a raw artist-name string resolves to, or None when it's a
/// single artist. Split directives win; the ';' multi-value tag convention
/// ("Drake; Future") splits automatically — it's an explicit separator, unlike
/// '&'/',' which legitimately appear inside band names.
pub(crate) fn split_members(splits: &ArtistSplits, name: &str) -> Option<Vec<String>> {
    if !splits.is_empty() {
        if let Some(m) = splits.get(&same_name_key(name)) {
            return Some(m.clone());
        }
    }
    if name.contains(';') {
        let parts: Vec<String> = name
            .split(';')
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 2 {
            return Some(parts);
        }
    }
    None
}

/// Rewrite scanned data through the split directives BEFORE artist grouping:
/// a split album-artist re-homes under its first member (full list preserved
/// for album_artist_credit rows), and any track credit that IS a split source
/// expands into the members in place.
pub(crate) fn apply_artist_splits(
    splits: &ArtistSplits,
    albums: Vec<ScannedAlbum>,
    loose: &mut [ScannedTrack],
) -> Vec<ScannedAlbum> {
    // Note: even with no directives, the ';' multi-value convention applies.
    // Returns whether the track's ALBUM-ARTIST was rewritten — the signal
    // that its album's grouping identity changed (credit expansion doesn't).
    let fix_track = |t: &mut ScannedTrack| -> bool {
        let mut rehomed = false;
        if let Some(members) = split_members(splits, &t.album_artist) {
            t.album_artist = members[0].clone();
            t.album_artist_credits = members;
            rehomed = true;
        }
        if t.credits.iter().any(|c| split_members(splits, c).is_some()) {
            let mut expanded: Vec<String> = Vec::new();
            for c in t.credits.drain(..) {
                match split_members(splits, &c) {
                    Some(members) => {
                        for m in members {
                            if !expanded.iter().any(|e| same_name(e, &m)) {
                                expanded.push(m);
                            }
                        }
                    }
                    None => {
                        if !expanded.iter().any(|e| same_name(e, &c)) {
                            expanded.push(c);
                        }
                    }
                }
            }
            t.credits = expanded;
        }
        rehomed
    };
    let mut albums = albums;
    let mut rewritten: Vec<bool> = vec![false; albums.len()];
    for (i, album) in albums.iter_mut().enumerate() {
        for release in album.releases.iter_mut() {
            for t in release.tracks.iter_mut() {
                if fix_track(t) {
                    rewritten[i] = true;
                }
            }
        }
        // A tag-keyed album's grouping key follows the rewritten artist.
        if rewritten[i] && album.key.starts_with("key:") {
            album.key = format!("key:{}", album_key(&album_artist_of(album), &album_title_of(album)));
        }
    }
    for t in loose.iter_mut() {
        fix_track(t);
    }

    // FUSION: tag grouping keyed albums on the RAW (ALBUMARTIST, ALBUM) pair,
    // so a folder whose collab tracks carry joint album-artist tags
    // ("Skrillex & The Doors" on track 3 of a Skrillex EP) splintered into
    // per-pair fragments. After the rewrite above those fragments ARE the
    // same album — and the combine machinery refuses to staple them ("same
    // tag identity — already one album at scan time"), a promise only kept
    // if the scanner fuses them here. Only groups containing a REWRITTEN
    // album fuse; identity collisions among untouched albums (user-separated
    // editions) are left exactly as they were.
    if !rewritten.iter().any(|r| *r) {
        return albums;
    }
    // Fusion is by grouping key: a rewritten album's key now reads like its
    // siblings' (the same tag key, or the same release group).
    let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, a) in albums.iter().enumerate() {
        by_key.entry(a.key.clone()).or_default().push(i);
    }
    let fused_groups: Vec<Vec<usize>> = by_key
        .into_values()
        .filter(|g| g.len() > 1 && g.iter().any(|&i| rewritten[i]))
        .collect();
    if fused_groups.is_empty() {
        return albums;
    }
    let mut slots: Vec<Option<ScannedAlbum>> = albums.into_iter().map(Some).collect();
    let mut out: Vec<ScannedAlbum> = Vec::new();
    for group in fused_groups {
        let members: Vec<ScannedAlbum> =
            group.iter().filter_map(|&i| slots[i].take()).collect();
        let key = members.first().map(|a| a.key.clone()).unwrap_or_default();
        // Releases sharing a folder collapse into one — the fragments were
        // slices of that folder's tracklist; distinct folders stay editions.
        let mut merged: Vec<ScannedRelease> = Vec::new();
        for album in members {
            for release in album.releases {
                if let Some(existing) = merged
                    .iter_mut()
                    .find(|r| r.folder_rel.eq_ignore_ascii_case(&release.folder_rel))
                {
                    existing.tracks.extend(release.tracks);
                } else {
                    merged.push(release);
                }
            }
        }
        for r in merged.iter_mut() {
            r.tracks.sort_by(|a, b| {
                (a.disc_number, a.track_number.unwrap_or(i64::MAX), a.rel.clone())
                    .cmp(&(b.disc_number, b.track_number.unwrap_or(i64::MAX), b.rel.clone()))
            });
        }
        let mut fused = ScannedAlbum { releases: merged, key, ..Default::default() };
        finalize_album_releases(&mut fused, &HashSet::new());
        out.push(fused);
    }
    out.extend(slots.into_iter().flatten());
    out.sort_by(|a, b| a.folder_rel.cmp(&b.folder_rel));
    out
}

/// The ordered multi-artist credit for an album, majority-voted across ALL
/// its tracks — solo credits vote too, so one track tagged to a trio never
/// outvotes six tagged to the one artist (user rule: the tags decide by
/// majority, and a lone duet is a feature, not co-ownership). Ties break
/// on track order. Empty = single-artist album.
pub(crate) fn album_credit_names(album: &ScannedAlbum) -> Vec<String> {
    let mut names_by_key: HashMap<String, Vec<String>> = HashMap::new();
    let mut keys: Vec<String> = Vec::new();
    for t in tracks_in_vote_order(album) {
        let list: Vec<String> = if t.album_artist_credits.len() >= 2 {
            t.album_artist_credits.clone()
        } else if t.album_artist.is_empty() {
            continue;
        } else {
            vec![t.album_artist.clone()]
        };
        let key = list.iter().map(|n| same_name_key(n)).collect::<Vec<_>>().join("\u{1f}");
        names_by_key.entry(key.clone()).or_insert(list);
        keys.push(key);
    }
    vote_first(keys)
        .and_then(|k| names_by_key.remove(&k))
        .filter(|names| names.len() >= 2)
        .unwrap_or_default()
}

/// Stamp the album's artist credit rows to match the scan (delete-then-
/// insert). EVERY album gets rows — a solo album's one row comes from its
/// album-artist tag, the same string artist grouping keys on — because the
/// credit list is the sole record of whose album this is. The names are the
/// EFFECTIVE album artists (a match's credit, the user's, else the tags').
async fn write_album_credits(
    pool: &SqlitePool,
    album_id: i64,
    album: &ScannedAlbum,
) -> Result<(), String> {
    let mut names = album_credit_names(album);
    if names.is_empty() {
        let solo = album_artist_of(album);
        if !solo.is_empty() {
            names.push(solo);
        }
    }
    sqlx::query("DELETE FROM album_artist_credit WHERE album_id = ?")
        .bind(album_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    for (i, name) in names.iter().enumerate() {
        // Stamped right here (not just at the scan-end pass) so the album is
        // reachable on its artists' pages the moment it lands mid-scan. The
        // subselect only knows the name letter for letter; resolve_credit_ids
        // re-stamps by the real rule (same_name_key) when the scan settles.
        sqlx::query(
            "INSERT INTO album_artist_credit (album_id, position, name, artist_id)
             VALUES (?1, ?2, ?3,
                     (SELECT an.artist_id FROM artist_names an
                      JOIN media_entry ame ON ame.id = an.artist_id
                      JOIN media_entry alme ON alme.id = ?1
                      WHERE ame.library_id = alme.library_id
                        AND LOWER(an.name) = LOWER(?3) LIMIT 1))",
        )
        .bind(album_id)
        .bind(i as i64)
        .bind(name)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The spelling a name is shown under: the one used most. A tie goes to the
/// plainest typing (an ordinary hyphen over a typographic one), then the
/// shortest, then the alphabet — never to a hash map's order.
fn most_used_spelling(uses: HashMap<String, usize>) -> String {
    uses.into_iter()
        .min_by_key(|(name, n)| {
            let typographic = name.chars().filter(|c| !c.is_ascii()).count();
            (std::cmp::Reverse(*n), typographic, name.len(), name.clone())
        })
        .map(|(name, _)| name)
        .unwrap_or_default()
}

/// Group albums and loose tracks by album-artist tag (one group per name,
/// however it was typed — same_name_key; the spelling used most becomes the
/// display title). Folder placement plays no part — this is what makes
/// numbered/misfiled folders group correctly. Material naming no artist at
/// all comes back separately as orphans.
pub fn group_by_artist(
    albums: Vec<ScannedAlbum>,
    loose: Vec<ScannedTrack>,
) -> (Vec<ScannedArtist>, ScannedOrphans) {
    let mut groups: HashMap<String, (HashMap<String, usize>, Vec<ScannedAlbum>, Vec<ScannedTrack>)> =
        HashMap::new();
    for album in albums {
        let name = album_artist_of(&album);
        let entry = groups.entry(same_name_key(&name)).or_default();
        *entry.0.entry(name).or_insert(0) += 1;
        entry.1.push(album);
    }
    for t in loose {
        let name = t.album_artist.clone();
        let entry = groups.entry(same_name_key(&name)).or_default();
        *entry.0.entry(name).or_insert(0) += 1;
        entry.2.push(t);
    }
    let mut orphans = ScannedOrphans::default();
    if let Some((_, albums, loose)) = groups.remove("") {
        orphans.albums = albums;
        orphans.loose = loose;
    }
    let mut out: Vec<ScannedArtist> = groups
        .into_values()
        .map(|(spellings, albums, loose)| ScannedArtist {
            title: most_used_spelling(spellings),
            albums,
            loose,
        })
        .collect();
    out.sort_by_key(|a| a.title.to_lowercase());
    (out, orphans)
}

/// Where to look for artist images: the single common parent folder of every
/// release folder, when there is one (the standard Artist/Album layout). An
/// artist scattered across unrelated folders gets no folder art. The library
/// root never counts as an artist folder.
fn artist_common_parent(artist: &ScannedArtist) -> Option<(String, PathBuf)> {
    let mut parent: Option<(String, PathBuf)> = None;
    for album in &artist.albums {
        for release in &album.releases {
            let rel = Path::new(&release.folder_rel)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let abs = release.folder_abs.parent()?.to_path_buf();
            match &parent {
                None => parent = Some((rel, abs)),
                Some((existing, _)) if *existing == rel => {}
                _ => return None,
            }
        }
    }
    parent.filter(|(rel, _)| !rel.is_empty())
}

/// Sort scanned albums for sort_order assignment: release date then title.
fn album_sort_key(a: &ScannedAlbum) -> (String, String) {
    (
        album_release_date(a).unwrap_or_else(|| "9999".to_string()),
        album_title_of(a).to_lowercase(),
    )
}

pub(crate) async fn next_artist_order(pool: &SqlitePool, library_id: &str) -> Result<i64, String> {
    let row: (Option<i64>,) = sqlx::query_as(
        "SELECT MAX(a.sort_order) FROM artist a JOIN media_entry me ON me.id = a.id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(row.0.map(|m| m + 1).unwrap_or(0))
}

/// Insert the artist row (no albums) and cache its folder art when it has a
/// canonical folder.
pub(crate) async fn insert_artist_row(
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    artist: &ScannedArtist,
    sort_order: i64,
) -> Result<i64, String> {
    let artist_type = entry_type_id(pool, "artist").await?;
    let parent = artist_common_parent(artist);
    let res = sqlx::query(
        "INSERT INTO media_entry (library_id, parent_id, entry_type_id) VALUES (?, NULL, ?)",
    )
    .bind(library_id)
    .bind(artist_type)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    let artist_entry_id = res.last_insert_rowid();

    sqlx::query(
        "INSERT INTO artist (id, title, sort_title, folder_path, sort_order) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(artist_entry_id)
    .bind(&artist.title)
    .bind(generate_sort_title(&artist.title, "en"))
    .bind(parent.as_ref().map(|(rel, _)| rel.as_str()).unwrap_or(""))
    .bind(sort_order)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    // The tag tier of the name — what a reset falls back to when unmatched.
    crate::music_mb::set_mb_id(
        pool,
        artist_entry_id,
        "title",
        &artist.title,
        crate::music_edit::TIER_TAG,
    )
    .await?;

    if let Some((rel, abs)) = &parent {
        sync_music_covers(pool, library_id, cache_base, rel, &desired_covers(abs, None)).await?;
    }
    Ok(artist_entry_id)
}

// ---------------------------------------------------------------------------
// Names → artist pages
// ---------------------------------------------------------------------------

/// What two typings of ONE name have in common — the rule for "is this the
/// same artist?" wherever names are compared (user's rule, 2026-12-22).
/// Capital letters never told two artists apart; neither does the kind of
/// hyphen, apostrophe or quote mark, a character nobody can see, extra
/// spaces, or an accent stored apart from its letter. "Jay-Z" and "Jay‐Z"
/// (U+2010) are one artist, no question asked. "Jay Z" is spelled
/// differently: that stays the user's call, and credit_name_key finds it.
pub(crate) fn same_name_key(s: &str) -> String {
    // Nearly every name: ordinary characters, with only capitals to fold.
    let plain = s.bytes().all(|b| (b' '..=b'~').contains(&b) && b != b'`');
    if plain && !s.starts_with(' ') && !s.ends_with(' ') && !s.contains("  ") {
        return s.to_ascii_lowercase();
    }
    let hidden = |c: char| {
        (c.is_control() && !c.is_whitespace())
            || matches!(c,
                '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{3164}' | '\u{ffa0}' | '\u{feff}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{fe00}'..='\u{fe0f}')
    };
    let seen: String = s.chars().filter(|c| !hidden(*c)).collect();
    let mut key = String::with_capacity(seen.len());
    for c in icu_normalizer::ComposingNormalizerBorrowed::new_nfc().normalize(&seen.to_lowercase()).chars() {
        match c {
            '‐' | '‑' | '‒' | '–' | '—' | '―' | '−' | '⁃' | '﹘' | '﹣' | '－' => key.push('-'),
            '’' | '‘' | '‛' | 'ʼ' | 'ʻ' | 'ʹ' | '′' | '`' | '´' | '＇' => key.push('\''),
            '“' | '”' | '„' | '‟' | '″' | '＂' => key.push('"'),
            '…' => key.push_str("..."),
            c if c.is_whitespace() => {
                if !key.is_empty() && !key.ends_with(' ') {
                    key.push(' ');
                }
            }
            c => key.push(c),
        }
    }
    let key = key.trim_end();
    // A name of nothing but hidden characters is still a name of its own.
    if key.is_empty() { s.trim().to_string() } else { key.to_string() }
}

/// The same artist, typed twice?
pub(crate) fn same_name(a: &str, b: &str) -> bool {
    a == b || same_name_key(a) == same_name_key(b)
}

/// Punctuation-blind key for artist/credit names: "J Cole"/"J. Cole",
/// "Jay-Z"/"Jay Z", and joint-credit separator variants ("A & B", "A/B",
/// "A + B") collapse together; genuinely different names don't. Looser than
/// same_name_key and built on it, so every typographic mark counts as its
/// ordinary twin. Two names meeting here MAY be one artist: it is what the
/// user gets asked about, and where a credit without a page of its own
/// looks for the closest one — never a merge.
pub(crate) fn credit_name_key(s: &str) -> String {
    same_name_key(s)
        .replace(['.', ',', '\'', '"', '-', '&', '/', '+'], " ")
        .split_whitespace()
        .filter(|w| *w != "and")
        .collect::<Vec<_>>()
        .join(" ")
}

/// Which artist page each name means, for one library. A page answers to
/// its title and its aliases, and a name means ONE page — the same one every
/// time — whoever asks: a credit, a tag's artist, the scanner's grouping.
///
/// Several pages can carry one name. The page the files' own tags call by it
/// comes first, so a page RENAMED to it (by MusicBrainz or by hand) never
/// takes another page's credits; then a page with a MusicBrainz id, then
/// the oldest.
pub(crate) struct ArtistPages {
    /// Page → its current title. Names shown in the UI read through this,
    /// so a rename shows everywhere the artist is referenced.
    titles: HashMap<i64, String>,
    /// same_name_key of a title or alias → the page it means.
    by_name: HashMap<String, i64>,
    /// The other pages carrying a name that are artists in their own right:
    /// renamed to it, or known to MusicBrainz. What is NOT here is the same
    /// tag name typed another way — that page has nothing left to be, and
    /// the orphan sweep takes it.
    namesakes: HashMap<String, Vec<i64>>,
}

impl ArtistPages {
    pub(crate) async fn load(pool: &SqlitePool, library_id: &str) -> Result<Self, String> {
        let pages: Vec<(i64, String, Option<String>)> = sqlx::query_as(
            "SELECT a.id, a.title, a.musicbrainz_id FROM artist a
             JOIN media_entry me ON me.id = a.id WHERE me.library_id = ?",
        )
        .bind(library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
        let aliases: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT al.artist_id, al.name, al.source FROM artist_alias al
             JOIN media_entry me ON me.id = al.artist_id WHERE me.library_id = ?",
        )
        .bind(library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;

        let mut carriers: HashMap<String, Vec<i64>> = HashMap::new();
        for (id, name) in pages
            .iter()
            .map(|(id, title, _)| (*id, title))
            .chain(aliases.iter().map(|(id, name, _)| (*id, name)))
        {
            let ids = carriers.entry(same_name_key(name)).or_default();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }

        // Where the pages got their names — read only when a name is shared.
        let mut tagged: HashMap<i64, String> = HashMap::new();
        let mut by_hand: HashSet<(i64, String)> = HashSet::new();
        if carriers.values().any(|ids| ids.len() > 1) {
            let titles: Vec<(i64, String, Option<String>)> = sqlx::query_as(
                "SELECT f.entity_id, f.tier, f.value FROM media_entry me
                 JOIN artist a ON a.id = me.id
                 JOIN field_override f ON f.entity_id = a.id AND f.field = 'title'
                 WHERE me.library_id = ?",
            )
            .bind(library_id)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
            for (id, tier, value) in titles {
                let Some(name) = value else { continue };
                match tier.as_str() {
                    "tag" => {
                        tagged.insert(id, same_name_key(&name));
                    }
                    "user" | "prematch" => {
                        by_hand.insert((id, same_name_key(&name)));
                    }
                    _ => {}
                }
            }
            for (id, title, _) in &pages {
                tagged.entry(*id).or_insert_with(|| same_name_key(title));
            }
            for (id, name, _) in aliases.iter().filter(|(_, _, source)| source == "user") {
                by_hand.insert((*id, same_name_key(name)));
            }
        }
        let identified: HashSet<i64> = pages
            .iter()
            .filter(|(_, _, mbid)| mbid.as_deref().is_some_and(|m| !m.is_empty()))
            .map(|(id, _, _)| *id)
            .collect();

        let mut by_name = HashMap::with_capacity(carriers.len());
        let mut namesakes = HashMap::new();
        for (name, mut ids) in carriers {
            let from_tags = |id: &i64| tagged.get(id) == Some(&name);
            if ids.len() > 1 {
                ids.sort_by_key(|id| {
                    let claim = if from_tags(id) {
                        0
                    } else if by_hand.contains(&(*id, name.clone())) {
                        1
                    } else {
                        2
                    };
                    (claim, !identified.contains(id), *id)
                });
            }
            let others: Vec<i64> =
                ids[1..].iter().copied().filter(|id| !from_tags(id) || identified.contains(id)).collect();
            by_name.insert(name.clone(), ids[0]);
            if !others.is_empty() {
                namesakes.insert(name, others);
            }
        }
        Ok(Self {
            titles: pages.into_iter().map(|(id, title, _)| (id, title)).collect(),
            by_name,
            namesakes,
        })
    }

    /// The page a name means, if any page carries it.
    pub(crate) fn of(&self, name: &str) -> Option<i64> {
        self.by_name.get(&same_name_key(name)).copied()
    }

    /// The one page other than `except` whose title is this name but for the
    /// punctuation (credit_name_key); None when several are.
    pub(crate) fn only_look_alike(&self, name: &str, except: i64) -> Option<i64> {
        let key = credit_name_key(name);
        if key.is_empty() {
            return None;
        }
        let mut hits = self
            .titles
            .iter()
            .filter(|(id, title)| **id != except && credit_name_key(title) == key)
            .map(|(id, _)| *id);
        let first = hits.next()?;
        hits.next().is_none().then_some(first)
    }

    /// A page's current title; None once the page is gone.
    pub(crate) fn title(&self, id: i64) -> Option<&str> {
        self.titles.get(&id).map(String::as_str)
    }

    /// A page created since these were loaded.
    pub(crate) fn add(&mut self, id: i64, title: &str) {
        self.by_name.entry(same_name_key(title)).or_insert(id);
        self.titles.insert(id, title.to_string());
    }
}

/// Every name credited anywhere in the library, letter for letter, with how
/// many albums and how many tracks credit it.
pub(crate) async fn credited_names(
    pool: &SqlitePool,
    library_id: &str,
) -> Result<Vec<(String, usize, usize)>, String> {
    let rows: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT name, SUM(albums), SUM(tracks) FROM (
             SELECT ac.name AS name, COUNT(*) AS albums, 0 AS tracks
             FROM album_artist_credit ac JOIN media_entry me ON me.id = ac.album_id
             WHERE me.library_id = ?1 GROUP BY ac.name
             UNION ALL
             SELECT tc.name, 0, COUNT(*)
             FROM track_credit tc JOIN media_entry me ON me.id = tc.track_id
             WHERE me.library_id = ?1 GROUP BY tc.name
         ) GROUP BY name",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows.into_iter().map(|(name, a, t)| (name, a as usize, t as usize)).collect())
}

/// How many single characters separate two names.
fn letters_apart(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let changed = diagonal + usize::from(ca != *cb);
            diagonal = row[j + 1];
            row[j + 1] = changed.min(diagonal + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

/// Which page a CREDIT links to. A name some page carries links to that
/// page. Any other links to the page it comes closest to among those spelled
/// like it but for the punctuation (credit_name_key): the fewest characters
/// apart, then the most albums, then the most tracks. So no credit is ever
/// left without a page (user's rule, 2026-12-22); whether the closest page
/// is the right one is what the "One artist, several spellings?" card asks,
/// and until it is answered this stands.
struct CreditPages {
    pages: ArtistPages,
    credited: Vec<(String, usize, usize)>,
    /// credit_name_key → the pages spelled like that, each with the name
    /// (same_name_key) that is.
    alike: HashMap<String, Vec<(i64, String)>>,
    /// Page → the albums and the tracks credited to its own names.
    size: HashMap<i64, (usize, usize)>,
}

impl CreditPages {
    async fn load(pool: &SqlitePool, library_id: &str) -> Result<Self, String> {
        let pages = ArtistPages::load(pool, library_id).await?;
        let credited = credited_names(pool, library_id).await?;
        let mut size: HashMap<i64, (usize, usize)> = HashMap::new();
        for (name, albums, tracks) in &credited {
            if let Some(id) = pages.of(name) {
                let s = size.entry(id).or_default();
                s.0 += albums;
                s.1 += tracks;
            }
        }
        let mut alike: HashMap<String, Vec<(i64, String)>> = HashMap::new();
        for (name, id) in &pages.by_name {
            let key = credit_name_key(name);
            // A name made of marks alone ("+/-") looks like every other
            // such name and is none of them.
            if !key.is_empty() {
                alike.entry(key).or_default().push((*id, name.clone()));
            }
        }
        Ok(Self { pages, credited, alike, size })
    }

    /// Sorts the bigger of two pages first: albums, then tracks, then age.
    fn standing(&self, id: i64) -> (std::cmp::Reverse<usize>, std::cmp::Reverse<usize>, i64) {
        let (albums, tracks) = self.size.get(&id).copied().unwrap_or_default();
        (std::cmp::Reverse(albums), std::cmp::Reverse(tracks), id)
    }

    fn closest(&self, name: &str) -> Option<i64> {
        let wanted = same_name_key(name);
        self.alike
            .get(&credit_name_key(&wanted))?
            .iter()
            .min_by_key(|(id, spelling)| (letters_apart(&wanted, spelling), self.standing(*id)))
            .map(|(id, _)| *id)
    }

    fn page_for(&self, name: &str) -> Option<i64> {
        self.pages.of(name).or_else(|| self.closest(name))
    }

    /// A page created for a name nothing carried.
    fn add(&mut self, id: i64, title: &str, albums: usize, tracks: usize) {
        self.pages.add(id, title);
        self.size.insert(id, (albums, tracks));
        let key = credit_name_key(title);
        if !key.is_empty() {
            self.alike.entry(key).or_default().push((id, same_name_key(title)));
        }
    }
}

/// Feature-only artists: every credited name no page carries becomes a page
/// (no folder, no albums — it shows what they appear on). A name spelled
/// like an EXISTING page but for its punctuation doesn't spawn a lookalike:
/// it links to the closest page (CreditPages) and becomes a pending "is this
/// the same artist?" suggestion instead — unless the user already answered
/// that it isn't, in which case it gets the page. Returns how many were
/// created.
pub async fn ensure_credit_artists(pool: &SqlitePool, library_id: &str) -> Result<usize, String> {
    #[derive(Default)]
    struct Pageless {
        spellings: HashMap<String, usize>,
        albums: usize,
        tracks: usize,
    }
    let mut credits = CreditPages::load(pool, library_id).await?;

    // Every such question already asked, by the name it is about → whether
    // the answer was "they're different artists". Never asked twice.
    let mut asked: HashMap<String, bool> = HashMap::new();
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT target_key, status FROM mb_suggestion WHERE library_id = ? AND kind = 'artist_merge'",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    for (name, status) in rows {
        *asked.entry(same_name_key(&name)).or_default() |= status == "rejected";
    }

    // (the name in question, the page it may be). Two EXISTING pages spelled
    // alike ("Martin O'Donnell & Michael Salvatori" vs "…/Michael
    // Salvatori") are asked about too. The bigger page is the one to keep —
    // but never one that was itself in question before: growing past the
    // other doesn't get the same two asked about again, back to front.
    let mut look_alikes: Vec<(String, i64)> = Vec::new();
    for spelled_so in credits.alike.values() {
        let title = |id: i64| credits.pages.title(id).unwrap_or_default();
        let mut ids: Vec<i64> = spelled_so.iter().map(|(id, _)| *id).collect();
        ids.sort_by_key(|id| (asked.contains_key(&same_name_key(title(*id))), credits.standing(*id)));
        ids.dedup();
        for other in &ids[1..] {
            look_alikes.push((title(*other).to_string(), ids[0]));
        }
    }

    // One entry per name however it was typed. Among new names that look
    // alike, the one credited most gets the page and the others are asked
    // about.
    let mut pageless: HashMap<String, Pageless> = HashMap::new();
    for (name, albums, tracks) in &credits.credited {
        let key = same_name_key(name);
        if key.is_empty() || credits.pages.of(name).is_some() {
            continue;
        }
        let entry = pageless.entry(key).or_default();
        entry.spellings.insert(name.clone(), albums + tracks);
        entry.albums += albums;
        entry.tracks += tracks;
    }
    let mut names: Vec<(String, Pageless)> = pageless.into_iter().collect();
    names.sort_by_key(|(key, p)| (std::cmp::Reverse(p.albums + p.tracks), key.clone()));
    let mut taken: HashSet<String> = HashSet::new();
    let mut unsure: Vec<String> = Vec::new();
    let mut new_pages: Vec<(String, usize, usize)> = Vec::new();
    for (key, p) in names {
        let title = most_used_spelling(p.spellings);
        let look = credit_name_key(&title);
        let looks_like_another =
            !look.is_empty() && (credits.alike.contains_key(&look) || taken.contains(&look));
        if looks_like_another && !asked.get(&key).copied().unwrap_or(false) {
            unsure.push(title);
        } else {
            taken.insert(look);
            new_pages.push((title, p.albums, p.tracks));
        }
    }
    new_pages.sort_by_key(|(title, _, _)| title.to_lowercase());
    let mut next_order = next_artist_order(pool, library_id).await?;
    let created = new_pages.len();
    for (title, albums, tracks) in new_pages {
        let artist = ScannedArtist { title, albums: Vec::new(), loose: Vec::new() };
        let id = insert_artist_row(pool, library_id, Path::new(""), &artist, next_order).await?;
        credits.add(id, &artist.title, albums, tracks);
        next_order += 1;
    }
    for name in unsure {
        if let Some(id) = credits.closest(&name) {
            look_alikes.push((name, id));
        }
    }
    for (name, keep_id) in look_alikes {
        let target_key = same_name_key(&name);
        if asked.contains_key(&target_key) {
            continue;
        }
        let payload = serde_json::json!({
            "keep_id": keep_id,
            "keep_title": credits.pages.title(keep_id),
            "other_name": name,
        });
        sqlx::query(
            "INSERT OR IGNORE INTO mb_suggestion (library_id, kind, target_key, payload)
             VALUES (?, 'artist_merge', ?, ?)",
        )
        .bind(library_id)
        .bind(target_key)
        .bind(payload.to_string())
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    }

    // Every mutation path already ends here (scan/rescan tails, matching
    // pass, credit edits), which makes this the natural place to stamp: the
    // credit set is final and the artists it names now exist.
    stamp_credits(pool, library_id, &credits).await?;
    // Grid rule: an album card's cover IS its default release's pick. Re-sync
    // here for the same reason — rescans and combines can move which release
    // is default. Albums whose default release has no pick keep their own.
    sqlx::query(
        "UPDATE album SET selected_cover = (
            SELECT p.cover FROM album_release_pref p
            JOIN album_release ar ON ar.album_id = p.album_id
                 AND ar.folder_path = p.folder_path COLLATE NOCASE
            WHERE p.album_id = album.id AND ar.is_default = 1
              AND p.cover IS NOT NULL AND p.cover <> '')
         WHERE id IN (SELECT me.id FROM media_entry me WHERE me.library_id = ?)
           AND EXISTS (
            SELECT 1 FROM album_release_pref p
            JOIN album_release ar ON ar.album_id = p.album_id
                 AND ar.folder_path = p.folder_path COLLATE NOCASE
            WHERE p.album_id = album.id AND ar.is_default = 1
              AND p.cover IS NOT NULL AND p.cover <> '')",
    )
    .bind(library_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    // A pick that no longer names a file in the album's pool is stale — a
    // combine moved the album onto another folder (the keeper's pool was
    // rebuilt under the new root), or the file went. Clear it so the card
    // falls back to the pool's default-release art instead of whatever
    // sorts first, and so nothing downstream trusts a dead path.
    sqlx::query(
        "UPDATE album SET selected_cover = NULL
         WHERE id IN (SELECT me.id FROM media_entry me WHERE me.library_id = ?)
           AND selected_cover IS NOT NULL
           AND NOT EXISTS (
             SELECT 1 FROM cached_images ci
             WHERE ci.library_id = ? AND ci.entry_folder_path = album.folder_path
               AND ci.cached_path = album.selected_cover)",
    )
    .bind(library_id)
    .bind(library_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(created)
}

// ---------------------------------------------------------------------------
// Full scan (library creation) & rescan
// ---------------------------------------------------------------------------

/// Fresh scan of one music base folder (library creation). Grouping is pure
/// tags; a second base folder contributing albums for an artist the first
/// already created appends to the same artist row.
pub async fn scan_music_library(
    app: &tauri::AppHandle,
    pool: &SqlitePool,
    library_id: &str,
    base_path: &Path,
    cache_base: &Path,
    cancel: &AtomicBool,
    // The base is a sounds-typed folder — everything scanned is sound-marked.
    sound: bool,
) -> Result<(), String> {
    let mut issues = Vec::new();
    let ScanOutput { albums, loose } = scan_base(
        base_path,
        sound,
        &mut issues,
        Some(cancel),
        None,
        None,
        None,
        &HashSet::new(),
        |folder, done, total| {
            crate::commands::emit_scan_progress_phased(app, library_id, folder, "read-tags", done, total);
        },
    )?;
    write_issues(pool, library_id, &issues, sound).await?;
    let mut loose = loose;
    if crate::commands::library_is_sounds(pool, library_id).await? {
        drop_sound_creators(&mut loose);
    }
    // Split directives + ';' multi-value album artists re-home BEFORE grouping.
    let splits = load_artist_splits(pool, library_id).await?;
    let albums = apply_artist_splits(&splits, albums, &mut loose);
    let (artists, orphans) = group_by_artist(albums, loose);

    // Build phase: one unit per album insert plus one per loose-track group —
    // the two kinds of work the loop below actually pays for (cover decode +
    // thumbnailing dominating). Known exactly once grouping settles.
    let build_total: usize = artists
        .iter()
        .map(|a| a.albums.len() + usize::from(!a.loose.is_empty()))
        .sum::<usize>()
        + orphans.albums.len()
        + usize::from(!orphans.loose.is_empty());
    let mut built = 0usize;

    let mut next_order = next_artist_order(pool, library_id).await?;
    let mut pages = ArtistPages::load(pool, library_id).await?;
    for artist in artists {
        if cancel.load(Ordering::SeqCst) {
            return Err("Library creation cancelled".to_string());
        }
        crate::commands::emit_scan_progress_phased(app, library_id, &artist.title, "build", built, build_total);
        let artist_id = match pages.of(&artist.title) {
            Some(id) => id,
            None => {
                let id = insert_artist_row(pool, library_id, cache_base, &artist, next_order).await?;
                pages.add(id, &artist.title);
                next_order += 1;
                id
            }
        };
        let mut sorted = artist.albums;
        sorted.sort_by_key(album_sort_key);
        for (j, album) in sorted.iter().enumerate() {
            // Inserting is the other slow half (cover decode + thumbnailing),
            // so it reports per album too.
            crate::commands::emit_scan_progress_phased(
                app,
                library_id,
                &format!("{} — {}", artist.title, album_title_of(album)),
                "build",
                built,
                build_total,
            );
            insert_album(pool, library_id, cache_base, album, j as i64).await?;
            built += 1;
        }
        if !artist.loose.is_empty() {
            crate::commands::emit_scan_progress_phased(
                app,
                library_id,
                &format!("{} — loose tracks", artist.title),
                "build",
                built,
                build_total,
            );
            let (container_id, release_id) =
                ensure_loose_container(pool, library_id, Some(artist_id), sound).await?;
            let mut none = HashMap::new();
            reconcile_loose_tracks(pool, library_id, container_id, release_id, &artist.loose, &mut none)
                .await?;
            built += 1;
        }
    }

    // Material naming no artist at all: credit-less albums, artist-less loose
    // tracks under the library-root container.
    for (j, album) in orphans.albums.iter().enumerate() {
        crate::commands::emit_scan_progress_phased(
            app,
            library_id,
            &album_title_of(album),
            "build",
            built,
            build_total,
        );
        insert_album(pool, library_id, cache_base, album, j as i64).await?;
        built += 1;
    }
    if !orphans.loose.is_empty() {
        crate::commands::emit_scan_progress_phased(app, library_id, "loose tracks", "build", built, build_total);
        let (container_id, release_id) = ensure_loose_container(pool, library_id, None, sound).await?;
        let mut none = HashMap::new();
        reconcile_loose_tracks(pool, library_id, container_id, release_id, &orphans.loose, &mut none)
            .await?;
    }

    // The last album is built; what follows is the library as a whole. It
    // gets its own stage and says what it is doing — the screen used to sit
    // on the last album's name through all of it.
    let finishing = |step: &str| crate::commands::emit_scan_progress_phased(app, library_id, step, "finish", 0, 0);
    // Featured names without a page of their own become artists too.
    finishing("Adding featured artists");
    ensure_credit_artists(pool, library_id).await?;
    // Albums that look like one album — the Albums page's hints.
    finishing("Looking for albums that belong together");
    crate::music_shape::refresh_hints(pool, library_id).await?;
    Ok(())
}

/// The tag layer of a library as the scan reads it: every track's upper
/// tiers (user, mb, prematch) and, for the fields those cover, the stored
/// tag tier (the stale check), plus the tag-tier title as the "scanned
/// before" stamp. Keyed by file path — the scan reads files, not rows.
pub(crate) async fn load_scan_layer(
    pool: &SqlitePool,
    library_id: &str,
) -> Result<tag_fields::ScanLayer, String> {
    let rows: Vec<(i64, String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT t.id, t.file_path, f.field, f.tier, f.value
         FROM field_override f
         JOIN track t ON t.id = f.entity_id
         JOIN media_entry me ON me.id = t.id
         WHERE me.library_id = ?
           AND (f.tier IN ('user', 'mb', 'prematch')
                OR (f.tier = 'tag' AND (f.field = 'title'
                    OR EXISTS (SELECT 1 FROM field_override u
                               WHERE u.entity_id = f.entity_id AND u.field = f.field
                                 AND u.tier IN ('user', 'mb', 'prematch')))))",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut layer = tag_fields::ScanLayer::default();
    for (track_id, rel, field, tier, value) in rows {
        let entry = layer.by_path.entry(rel).or_default();
        entry.track_id = track_id;
        let value = value.unwrap_or_default();
        match tier.as_str() {
            "user" => {
                entry.user.insert(field, value);
            }
            "mb" => {
                entry.mb.insert(field, value);
            }
            "prematch" => {
                entry.prematch.insert(field, value);
            }
            "tag" => {
                entry.tag.insert(field, value);
            }
            _ => {}
        }
    }
    Ok(layer)
}

/// Release folders the user made default (lowercased), library-wide — the
/// scanner's default pick honours them (finalize_album_releases).
async fn preferred_default_folders(pool: &SqlitePool, library_id: &str) -> Result<HashSet<String>, String> {
    Ok(sqlx::query_as::<_, (String,)>(
        "SELECT p.folder_path FROM album_release_pref p
         JOIN media_entry me ON me.id = p.album_id
         WHERE me.library_id = ? AND p.is_default = 1",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?
    .into_iter()
    .map(|(f,)| f.to_lowercase())
    .collect())
}

/// The folders a scoped rescan must read for a set of albums, closed over
/// everything those albums could regroup with: the folders their tracks
/// live in, every album with a track in those folders, albums sharing an
/// effective release group or identity token with them, and the folders
/// their release_keys point at. Repeated until nothing new joins.
pub(crate) async fn rescan_scope_for_albums(
    pool: &SqlitePool,
    library_id: &str,
    album_ids: &[i64],
) -> Result<ScanScope, String> {
    // Every track of the library once: (id, album, walk folder).
    let tracks: Vec<(i64, Option<i64>, String)> = sqlx::query_as(
        "SELECT t.id, me.parent_id, t.file_path FROM track t
         JOIN media_entry me ON me.id = t.id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let tracks: Vec<(i64, Option<i64>, String)> =
        tracks.into_iter().map(|(id, al, rel)| (id, al, walk_folder_of(&rel))).collect();
    // The grouping fields' effective values per track (user, else mb, else
    // tag), for the "could regroup with" closure.
    let rows: Vec<(i64, String, String, Option<String>)> = sqlx::query_as(
        "SELECT f.entity_id, f.field, f.tier, f.value FROM field_override f
         JOIN media_entry me ON me.id = f.entity_id
         WHERE me.library_id = ?
           AND f.field IN ('mb_release_group_id', 'identity_key', 'release_key')",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let rank = |t: &str| match t {
        "user" => 0,
        "mb" => 1,
        "prematch" => 2,
        _ => 3,
    };
    let mut effective: HashMap<(i64, String), (u8, String)> = HashMap::new();
    for (id, field, tier, value) in rows {
        let value = value.unwrap_or_default();
        if value.is_empty() {
            continue;
        }
        let r = rank(&tier);
        let slot = effective.entry((id, field)).or_insert((u8::MAX, String::new()));
        if r < slot.0 {
            *slot = (r, value);
        }
    }
    let field_of = |id: i64, field: &str| effective.get(&(id, field.to_string())).map(|(_, v)| v.clone());

    let mut albums: HashSet<i64> = album_ids.iter().copied().collect();
    let mut folders: HashSet<String> = HashSet::new();
    loop {
        let before = (albums.len(), folders.len());
        // Folders of the albums' tracks, plus release_key targets.
        for (id, al, folder) in &tracks {
            if al.is_some_and(|a| albums.contains(&a)) {
                folders.insert(folder.clone());
                if let Some(k) = field_of(*id, "release_key") {
                    folders.insert(k);
                }
            }
        }
        // Albums with any track in those folders.
        for (_, al, folder) in &tracks {
            if let Some(a) = al {
                if folders.contains(folder) {
                    albums.insert(*a);
                }
            }
        }
        // Albums sharing a release group or identity token.
        let mut groups: HashSet<String> = HashSet::new();
        let mut tokens: HashSet<String> = HashSet::new();
        for (id, al, _) in &tracks {
            if al.is_some_and(|a| albums.contains(&a)) {
                if let Some(g) = field_of(*id, "mb_release_group_id") {
                    groups.insert(g);
                }
                if let Some(t) = field_of(*id, "identity_key") {
                    tokens.insert(t);
                }
            }
        }
        for (id, al, _) in &tracks {
            if let Some(a) = al {
                let joins = field_of(*id, "mb_release_group_id").is_some_and(|g| groups.contains(&g))
                    || field_of(*id, "identity_key").is_some_and(|t| tokens.contains(&t));
                if joins {
                    albums.insert(*a);
                }
            }
        }
        if (albums.len(), folders.len()) == before {
            break;
        }
    }
    Ok(ScanScope { folders })
}

/// Rescan a library's music base folders — all of them, or (`scope`) just
/// the folders of the albums an edit touched. Grouping runs on the tracks'
/// EFFECTIVE tags (the file's, under the user's layer and what MusicBrainz
/// said), so this absorbs re-taggings AND applies every edit: albums are
/// matched by grouping key and reparented onto their (possibly different)
/// artist; tracks are matched by file_path and reparented — entry ids and
/// play history survive merges, splits, and artist renames. Whatever nothing
/// claims is swept at the end. A scoped run is quiet (no progress beacons)
/// and sweeps only inside its scope.
/// Where a rescan reports its progress: the scan UI (a full rescan), some
/// other surface through a callback (the match strip, for the pass's
/// apply stage), or nowhere (an edit's scoped rescan).
pub(crate) enum RescanReport<'a> {
    Scan(&'a tauri::AppHandle),
    Callback(&'a (dyn Fn(&str, &str, usize, usize) + Sync)),
    Silent,
}

/// The first of a library's base folders that can't be listed right now —
/// an unplugged drive, a network share that's asleep, offline or not mapped.
pub(crate) fn unreachable_folder(base_paths: &[(PathBuf, bool)]) -> Option<&Path> {
    base_paths.iter().find(|(p, _)| std::fs::read_dir(p).is_err()).map(|(p, _)| p.as_path())
}

/// The walk treats an unreadable folder as an empty one, so a rescan over a
/// base that's out of reach would find no files and its sweep would delete
/// every album and track under it (their ids, plays, loves and matches with
/// them) — the whole library on a full rescan, the edited albums on a scoped
/// one. So a rescan refuses to run, and refuses to sweep, while any is.
fn unreachable_base(base_paths: &[(PathBuf, bool)]) -> Result<(), String> {
    match unreachable_folder(base_paths) {
        Some(p) => Err(format!(
            "Can't reach {}. Check that the drive or network share is connected, then rescan — nothing was removed. If the folder is gone for good, remove it under Manage folders.",
            p.display()
        )),
        None => Ok(()),
    }
}

pub async fn rescan_music_library(
    report: RescanReport<'_>,
    pool: &SqlitePool,
    library_id: &str,
    // (base, is_sounds) — sounds-typed bases sound-mark everything they yield.
    base_paths: &[(PathBuf, bool)],
    cache_base: &Path,
    cancel: &AtomicBool,
    scope: Option<&ScanScope>,
) -> Result<(), String> {
    let progress = |folder: &str, phase: &str, done: usize, total: usize| match &report {
        RescanReport::Scan(app) => {
            crate::commands::emit_scan_progress_phased(app, library_id, folder, phase, done, total)
        }
        RescanReport::Callback(f) => f(folder, phase, done, total),
        RescanReport::Silent => {}
    };
    // A server library has no folders to read: a file rescan would find
    // nothing and its sweep would empty the library. Every edit ends in a
    // scoped rescan, so this is also what refuses edits there.
    if crate::remote::is_remote(pool, library_id).await {
        return Err("This library comes from a media server — it can't be rescanned or edited here.".to_string());
    }
    // Before anything is touched: every base must be there (see
    // unreachable_base — a missing one reads as "all its files are gone").
    unreachable_base(base_paths)?;
    // Which stored paths this run is about: everything, or the tracks under
    // the scope's folders (walk folder = the file's folder, or the one above
    // a disc subfolder).
    let in_scope = |rel: &str| scope.is_none_or(|s| s.folders.contains(&walk_folder_of(rel)));

    match scope {
        None => clear_issues(pool, library_id).await?,
        Some(_) => {
            let rows: Vec<(i64, String)> =
                sqlx::query_as("SELECT id, file_path FROM music_scan_issue WHERE library_id = ?")
                    .bind(library_id)
                    .fetch_all(pool)
                    .await
                    .map_err(|e| e.to_string())?;
            for (id, rel) in rows {
                if in_scope(&rel) {
                    sqlx::query("DELETE FROM music_scan_issue WHERE id = ?")
                        .bind(id)
                        .execute(pool)
                        .await
                        .map_err(|e| e.to_string())?;
                }
            }
        }
    }

    // The unchanged-file gate: every track's stored (hash, size, mtime), so
    // files whose stamp still matches skip the full audio read entirely and
    // read-tags costs a stat + tag probe. Rows without stamps (pre-gate data)
    // simply miss and hash once.
    let prior: HashMap<String, PriorStamp> = sqlx::query_as::<
        _,
        (String, Option<String>, Option<i64>, Option<i64>, Option<String>),
    >(
        "SELECT t.file_path, t.audio_hash, t.content_size, t.content_mtime, tm.bitrate_mode
         FROM track t JOIN media_entry me ON me.id = t.id
         LEFT JOIN track_meta tm ON tm.track_id = t.id
         WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?
    .into_iter()
    .filter_map(|(rel, h, s, m, mode)| {
        Some((rel, PriorStamp { hash: h?, size: s?, mtime: m?, bitrate_mode: mode }))
    })
    .collect();
    // The tag layer, and the default releases the user chose.
    let layer = load_scan_layer(pool, library_id).await?;
    let preferred = preferred_default_folders(pool, library_id).await?;

    let mut all_albums = Vec::new();
    let mut all_loose = Vec::new();
    // Bases scan sequentially, each learning its own file count up front —
    // the offset keeps the displayed numbers cumulative instead of resetting
    // per base (the total honestly grows as later bases are discovered).
    let mut files_offset = 0usize;
    for (base_path, sound) in base_paths {
        if cancel.load(Ordering::SeqCst) {
            return Err("Rescan cancelled".to_string());
        }
        let mut issues = Vec::new();
        let mut base_total = 0usize;
        let out = scan_base(
            base_path,
            *sound,
            &mut issues,
            Some(cancel),
            Some(&prior),
            Some(&layer),
            scope,
            &preferred,
            |folder, done, total| {
                base_total = total;
                progress(folder, "read-tags", files_offset + done, files_offset + total);
            },
        )?;
        files_offset += base_total;
        all_albums.extend(out.albums);
        all_loose.extend(out.loose);
        write_issues(pool, library_id, &issues, *sound).await?;
    }
    // And again before the build and its sweep: a share that dropped while
    // the files were being read left this run holding only part of them.
    unreachable_base(base_paths)?;
    if crate::commands::library_is_sounds(pool, library_id).await? {
        drop_sound_creators(&mut all_loose);
    }
    reconcile_scanned(&report, pool, library_id, cache_base, cancel, scope, all_albums, all_loose, false).await
}

/// The build half of a rescan: everything after the albums are in hand.
/// Rows are claimed (ids, plays and edits survive), rewritten where they
/// changed, and whatever nothing claimed is swept. Where the albums came
/// from is not its business — files read by the scanner above, or a media
/// server's catalogue (remote.rs), which is why it stands alone.
///
/// `remote`: the albums came from a server. Nothing about files applies —
/// no moved-folder rescue (there are no content hashes to follow) and no
/// "these look like one album" hints here: the sync works those out itself,
/// once it has stored which of the server's albums are linked (remote.rs,
/// sync_library).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn reconcile_scanned(
    report: &RescanReport<'_>,
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    cancel: &AtomicBool,
    scope: Option<&ScanScope>,
    all_albums: Vec<ScannedAlbum>,
    all_loose: Vec<ScannedTrack>,
    remote: bool,
) -> Result<(), String> {
    let progress = |folder: &str, phase: &str, done: usize, total: usize| match report {
        RescanReport::Scan(app) => {
            crate::commands::emit_scan_progress_phased(app, library_id, folder, phase, done, total)
        }
        RescanReport::Callback(f) => f(folder, phase, done, total),
        RescanReport::Silent => {}
    };
    // After the last album: the work over the library as a whole, as its
    // own stage that names each step (a full scan's screen only — a pass
    // reporting through a callback has its own stages).
    let finishing = |step: &str| {
        if let RescanReport::Scan(app) = report {
            crate::commands::emit_scan_progress_phased(app, library_id, step, "finish", 0, 0);
        }
    };
    let in_scope = |rel: &str| scope.is_none_or(|s| s.folders.contains(&walk_folder_of(rel)));
    let mut all_loose = all_loose;
    let splits = load_artist_splits(pool, library_id).await?;
    let albums = apply_artist_splits(&splits, all_albums, &mut all_loose);
    let (artists, orphans) = group_by_artist(albums, all_loose);
    // Renames/moves migrate BEFORE anything claims: track rows follow their
    // files, whole folders carry their pins/prefs/entity along (hash-as-hint,
    // unique-both-sides only — see migrate_moved_folders). A scoped run reads
    // nothing that moved — it skips this.
    if scope.is_none() && !remote {
        migrate_moved_folders(pool, library_id, cache_base, &artists, &orphans).await?;
    }

    // Build phase counting, same units as the create scan: one per album
    // (claimed or fresh) plus one per loose-track group.
    let build_total: usize = artists
        .iter()
        .map(|a| a.albums.len() + usize::from(!a.loose.is_empty()))
        .sum::<usize>()
        + orphans.albums.len()
        + usize::from(!orphans.loose.is_empty());
    let mut built = 0usize;

    // DB state up front. Artists match by EVERY name they answer to (title +
    // aliases) — a user-renamed artist keeps their old tag name as an alias,
    // so the scan still finds them instead of re-creating the tag-named one.
    let mut pages = ArtistPages::load(pool, library_id).await?;
    // Every album, by its canonical folder AND every release folder it holds —
    // a scanned album claims an existing entry if ANY of its edition folders
    // is already known, so a change of default edition doesn't orphan history.
    // Loose containers are excluded: their folder_path is '' and would collide
    // with genuine root-folder albums; they're claimed via loose_album instead.
    let db_albums: Vec<(i64, String)> = sqlx::query_as(
        "SELECT al.id, al.folder_path FROM album al
         JOIN media_entry me ON me.id = al.id WHERE me.library_id = ?
           AND NOT EXISTS (SELECT 1 FROM loose_album la WHERE la.album_id = al.id)",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let db_release_folders: Vec<(i64, String)> = sqlx::query_as(
        "SELECT ar.album_id, ar.folder_path FROM album_release ar
         JOIN media_entry me ON me.id = ar.album_id WHERE me.library_id = ?
           AND NOT EXISTS (SELECT 1 FROM loose_album la WHERE la.album_id = ar.album_id)",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let db_tracks: Vec<(i64, String, Option<i64>)> = sqlx::query_as(
        "SELECT t.id, t.file_path, me.parent_id FROM track t
         JOIN media_entry me ON me.id = t.id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;

    // One folder can hold SEVERAL tag-albums ("Relapse" + "Relapse: Refill"
    // discs in one download folder), so folder → candidates is a list; the
    // claim disambiguates by which entry already owns the scanned files.
    let mut albums_by_folder: HashMap<String, Vec<i64>> = HashMap::new();
    for (id, p) in &db_albums {
        let v = albums_by_folder.entry(p.clone()).or_default();
        if !v.contains(id) {
            v.push(*id);
        }
    }
    for (id, p) in db_release_folders {
        let v = albums_by_folder.entry(p).or_default();
        if !v.contains(&id) {
            v.push(id);
        }
    }
    let album_folder_by_id: HashMap<i64, String> = db_albums.into_iter().collect();
    // Which album each known file currently belongs to — the tie-breaker for
    // same-folder multi-album claims (file paths survive retitles and MB
    // renames, unlike titles).
    let track_album_by_path: HashMap<String, i64> = db_tracks
        .iter()
        .filter_map(|(_, p, parent)| parent.map(|a| (p.clone(), a)))
        .collect();
    // Which track ids existed BEFORE this scan — the hash rescue in the sweep
    // only pairs disappeared rows with rows created THIS scan.
    let original_track_ids: HashSet<i64> = db_tracks.iter().map(|(id, _, _)| *id).collect();
    // The albums a scoped run may sweep: those holding a track under its
    // folders (an album emptied by a move is among them). Full runs sweep
    // everything unclaimed.
    let scope_album_ids: HashSet<i64> = db_tracks
        .iter()
        .filter(|(_, p, _)| in_scope(p))
        .filter_map(|(_, _, parent)| *parent)
        .collect();
    // The rows this run reads and claims: all, or the in-scope ones. A row
    // outside the scope is simply not this run's business.
    let mut existing_tracks: HashMap<String, i64> = db_tracks
        .into_iter()
        .filter(|(_, p, _)| in_scope(p))
        .map(|(id, p, _)| (p, id))
        .collect();
    // What those rows hold, so reconcile can leave unchanged tracks alone.
    let snapshots = load_track_snapshots(pool, library_id).await?;
    // Each DB album's grouping key from its last scan (album_identity).
    let db_identity: HashMap<i64, String> = sqlx::query_as::<_, (i64, String)>(
        "SELECT ai.album_id, ai.key FROM album_identity ai
         JOIN media_entry me ON me.id = ai.album_id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?
    .into_iter()
    .collect();
    // The key of every album THIS scan found, per release folder — so a
    // claim can tell a candidate that belongs to another scanned album in
    // the same folder from one that is free to take.
    let mut scanned_idents_by_folder: HashMap<String, HashSet<String>> = HashMap::new();
    // A SERVER library: the key of every album this sync brought, wherever
    // it lies. A key there is the server's own id for the album, so a row
    // carrying one belongs to that album and to no other — which matters
    // when an album made of several of the server's (linked releases,
    // remote.rs) comes apart: the release leaving it finds the combined row
    // through its own folder, and must not take it from the album that stays.
    let mut scanned_keys: HashSet<String> = HashSet::new();
    for album in artists.iter().flat_map(|a| a.albums.iter()).chain(orphans.albums.iter()) {
        for r in &album.releases {
            scanned_idents_by_folder
                .entry(r.folder_rel.clone())
                .or_default()
                .insert(album.key.clone());
        }
        if remote {
            scanned_keys.insert(album.key.clone());
        }
    }

    // A SERVER library's refresh hands over its whole catalogue every time,
    // nearly all of it as it was — and building an album that didn't change
    // still rewrote its rows (a few dozen statements each: minutes over a
    // thousand albums). So what each album was last built from is kept as a
    // stamp, and an album found the same again is passed over whole. Only
    // there: an album of files also depends on what lies in its folders
    // (cover art, cue sheets) and on the edits and matches made here, which
    // its stamp couldn't see.
    let build_stamps: HashMap<i64, i64> = if remote {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT s.album_id, s.stamp FROM album_scan_stamp s
             JOIN media_entry me ON me.id = s.album_id WHERE me.library_id = ?",
        )
        .bind(library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .collect()
    } else {
        HashMap::new()
    };
    // The covers already cached, as (album folder, file name): an album is
    // only passed over while every picture it should have is on record.
    let cached_covers: HashSet<(String, String)> = if remote {
        sqlx::query_as::<_, (String, String)>(
            "SELECT entry_folder_path, source_filename FROM cached_images
             WHERE library_id = ? AND image_type = 'cover' AND origin = 'library'",
        )
        .bind(library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .collect()
    } else {
        HashSet::new()
    };
    // Is this album, claimed by `album_id`, exactly what it was built from
    // last time — the same stamp, every track already its own and
    // unchanged, every cover cached?
    let passed_over = |album: &ScannedAlbum, album_id: i64, stamp: i64, existing_tracks: &HashMap<String, i64>| {
        build_stamps.get(&album_id) == Some(&stamp)
            && album_settled(album, album_id, existing_tracks, &snapshots)
            && album.cover_files.as_ref().is_some_and(|files| {
                files.iter().all(|(name, _)| cached_covers.contains(&(album.folder_rel.clone(), name.clone())))
            })
    };
    // The same for an artist: on a server library there is no artist folder
    // to look in, so an artist row that already carries this name has
    // nothing to be rewritten with.
    let artist_rows: HashMap<i64, (String, String)> = if remote {
        sqlx::query_as::<_, (i64, String, Option<String>)>(
            "SELECT a.id, a.title, a.folder_path FROM artist a
             JOIN media_entry me ON me.id = a.id WHERE me.library_id = ?",
        )
        .bind(library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(id, title, folder)| (id, (title, folder.unwrap_or_default())))
        .collect()
    } else {
        HashMap::new()
    };
    let artist_settled = |artist_id: &i64, artist: &ScannedArtist| {
        artist_common_parent(artist).is_none()
            && artist_rows.get(artist_id).is_some_and(|(title, folder)| {
                // Its own name, letter for letter — or a name it only
                // answers to, which never renames it.
                folder.is_empty() && (*title == artist.title || !same_name(title, &artist.title))
            })
    };

    let mut seen_album_ids: HashSet<i64> = HashSet::new();
    let mut next_order = next_artist_order(pool, library_id).await?;

    // Which existing album a scanned album IS. IDENTITY FIRST (2026-09-27):
    // the candidate whose scanner identity — album artist + title, as the
    // combine directives key on them — is this album's IS this album. The
    // same-folder multi-album case forced it: a compilation merged out of
    // thirteen one-artist fragments sharing one folder had thirteen
    // candidates each owning one of its files, a thirteen-way tie on file
    // count, and an arbitrary winner — which swept the keeper's row, and
    // with it the user's Various Artists credit and every other override on
    // it. A candidate whose identity ANOTHER scanned album in the folder
    // carries belongs to that album and is left for it (the fragments
    // returning after an undo each find their own row). With no identity to
    // go on — rows from before album_identity existed, or a retitled tag — a
    // lone candidate claims directly (retitled tags keep their history), and
    // among several the entry owning the most of this album's files wins,
    // lowest id on a tie; no shared files means a genuinely new album in a
    // shared folder, inserted fresh.
    let claim_album = |album: &ScannedAlbum, seen: &HashSet<i64>| -> Option<i64> {
        let mut cands: Vec<i64> = Vec::new();
        for r in &album.releases {
            if let Some(ids) = albums_by_folder.get(&r.folder_rel) {
                for id in ids {
                    if !seen.contains(id) && !cands.contains(id) {
                        cands.push(*id);
                    }
                }
            }
        }
        let mine = album.key.clone();
        let exact: Vec<i64> =
            cands.iter().copied().filter(|id| db_identity.get(id) == Some(&mine)).collect();
        if exact.len() == 1 {
            return exact.first().copied();
        }
        if exact.len() > 1 {
            cands = exact;
        } else {
            cands.retain(|id| match db_identity.get(id) {
                Some(ident) => {
                    !scanned_keys.contains(ident)
                        && !album.releases.iter().any(|r| {
                            scanned_idents_by_folder
                                .get(&r.folder_rel)
                                .is_some_and(|s| s.contains(ident))
                        })
                }
                None => true,
            });
        }
        if cands.len() <= 1 {
            return cands.first().copied();
        }
        let mut votes: HashMap<i64, usize> = HashMap::new();
        for r in &album.releases {
            for t in &r.tracks {
                if let Some(owner) = track_album_by_path.get(&t.rel) {
                    if cands.contains(owner) {
                        *votes.entry(*owner).or_insert(0) += 1;
                    }
                }
            }
        }
        // Most files, then the lowest id — never the hash map's order.
        votes
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
            .map(|(id, _)| id)
    };

    for artist in artists {
        // Cancel lands BETWEEN artists, never mid-artist: each finished
        // artist is fully reconciled, the end-of-scan sweep never runs, and
        // the next rescan simply completes the rest. Nothing is deleted.
        if cancel.load(Ordering::SeqCst) {
            return Err("Rescan cancelled".to_string());
        }
        progress(&artist.title, "build", built, build_total);
        let artist_id = match pages.of(&artist.title) {
            Some(id) if artist_settled(&id, &artist) => id,
            Some(id) => {
                let parent = artist_common_parent(&artist);
                // The title follows the tags ONLY when the scanned name IS the
                // artist's current title (differing at most in how it was
                // typed). A group matched through an ALIAS (merged variant,
                // user rename) must never rewrite the title to the alias
                // spelling — otherwise a library tagged with both "A & B" and
                // "A/B" flip-flops the artist's name to whichever variant
                // scans last.
                let (current_title,): (String,) =
                    sqlx::query_as("SELECT title FROM artist WHERE id = ?")
                        .bind(id)
                        .fetch_one(pool)
                        .await
                        .map_err(|e| e.to_string())?;
                let mut follow = same_name(&current_title, &artist.title);
                if follow && scope.is_some() && current_title != artist.title {
                    // Nor does a run over a few albums get to retype it: the
                    // typing in use stands while an album outside the run
                    // still uses it.
                    let users: Vec<(i64,)> = sqlx::query_as(
                        "SELECT album_id FROM album_artist_credit WHERE artist_id = ? AND name = ?",
                    )
                    .bind(id)
                    .bind(&current_title)
                    .fetch_all(pool)
                    .await
                    .map_err(|e| e.to_string())?;
                    follow = users.iter().all(|(album,)| scope_album_ids.contains(album));
                }
                if follow {
                    sqlx::query("UPDATE artist SET title = ?, sort_title = ?, folder_path = ? WHERE id = ?")
                        .bind(&artist.title)
                        .bind(generate_sort_title(&artist.title, "en"))
                        .bind(parent.as_ref().map(|(rel, _)| rel.as_str()).unwrap_or(""))
                        .bind(id)
                        .execute(pool)
                        .await
                        .map_err(|e| e.to_string())?;
                    // Tag tier follows the tags; the alias branch below leaves
                    // it alone so a variant spelling never becomes the fallback.
                    crate::music_mb::set_mb_id(
                        pool,
                        id,
                        "title",
                        &artist.title,
                        crate::music_edit::TIER_TAG,
                    )
                    .await?;
                    crate::music_edit::reapply_artist_overrides(pool, id).await?;
                } else {
                    // Keep the name; still refresh the art anchor folder.
                    sqlx::query("UPDATE artist SET folder_path = ? WHERE id = ?")
                        .bind(parent.as_ref().map(|(rel, _)| rel.as_str()).unwrap_or(""))
                        .bind(id)
                        .execute(pool)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                if let Some((rel, abs)) = &parent {
                    sync_music_covers(pool, library_id, cache_base, rel, &desired_covers(abs, None))
                        .await?;
                }
                id
            }
            None => {
                let id = insert_artist_row(pool, library_id, cache_base, &artist, next_order).await?;
                pages.add(id, &artist.title);
                next_order += 1;
                id
            }
        };

        let mut sorted = artist.albums;
        sorted.sort_by_key(album_sort_key);
        for (j, album) in sorted.iter().enumerate() {
            // Only claim an entry once — if two DB albums merged into one
            // scanned album, the first wins and the other empties out
            // (its tracks reparent) and is swept below.
            let target = claim_album(album, &seen_album_ids);
            // A server library's album: what it is being built from.
            let stamp = remote.then(|| album_stamp(album, j as i64));
            if let (Some(album_id), Some(stamp)) = (target, stamp) {
                if passed_over(album, album_id, stamp, &existing_tracks) {
                    // As it was: claimed (so nothing of it is swept), and
                    // not a row of it rewritten.
                    seen_album_ids.insert(album_id);
                    for t in album.releases.iter().flat_map(|r| r.tracks.iter()) {
                        existing_tracks.remove(&t.rel);
                    }
                    built += 1;
                    if built % 50 == 0 {
                        progress(&artist.title, "build", built, build_total);
                    }
                    continue;
                }
            }
            progress(&format!("{} — {}", artist.title, album_title_of(album)), "build", built, build_total);
            built += 1;
            match target {
                Some(album_id) => {
                    seen_album_ids.insert(album_id);
                    // The old stamp goes BEFORE the build: one that stops
                    // half way must not leave the album reading as built.
                    if build_stamps.contains_key(&album_id) {
                        set_album_stamp(pool, album_id, None).await?;
                    }
                    sqlx::query("UPDATE album SET sort_order = ? WHERE id = ?")
                        .bind(j as i64)
                        .bind(album_id)
                        .execute(pool)
                        .await
                        .map_err(|e| e.to_string())?;
                    // No reparent: a changed album-artist tag moves the album
                    // through its CREDIT rows — reconcile_album rewrites them
                    // from tags (unless MusicBrainz already owns them).
                    reconcile_album(pool, library_id, cache_base, album_id, album, &mut existing_tracks, &snapshots)
                        .await?;
                    if stamp.is_some() {
                        set_album_stamp(pool, album_id, stamp).await?;
                    }
                }
                None => {
                    // Fresh entries; any old same-path entries left in
                    // existing_tracks are stale and belong to the sweep —
                    // except on a server library, where a new album takes
                    // over the rows of tracks it holds (see
                    // insert_album_taking_tracks).
                    let id = if remote && holds_known_track(album, &existing_tracks) {
                        insert_album_taking_tracks(
                            pool,
                            library_id,
                            cache_base,
                            album,
                            j as i64,
                            &mut existing_tracks,
                            &snapshots,
                        )
                        .await?
                    } else {
                        insert_album(pool, library_id, cache_base, album, j as i64).await?
                    };
                    seen_album_ids.insert(id);
                    if stamp.is_some() {
                        set_album_stamp(pool, id, stamp).await?;
                    }
                }
            }
        }

        if !artist.loose.is_empty() {
            progress(&format!("{} — loose tracks", artist.title), "build", built, build_total);
            built += 1;
            // Bases differ in type across a rescan, so a mixed list splits
            // into the music container and the sound-marked one.
            let (sound_loose, music_loose): (Vec<_>, Vec<_>) =
                artist.loose.into_iter().partition(|t| t.sound);
            for (loose, sound) in [(music_loose, false), (sound_loose, true)] {
                if loose.is_empty() {
                    continue;
                }
                let (container_id, release_id) =
                    ensure_loose_container(pool, library_id, Some(artist_id), sound).await?;
                reconcile_loose_tracks(
                    pool,
                    library_id,
                    container_id,
                    release_id,
                    &loose,
                    &mut existing_tracks,
                )
                .await?;
            }
        }
    }

    // Material naming no artist: albums live at the root, artist-less loose
    // tracks under the library-root container.
    for (j, album) in orphans.albums.iter().enumerate() {
        let target = claim_album(album, &seen_album_ids);
        // As in the artists' loop above: a server album found the same
        // again is claimed and left as it is.
        let stamp = remote.then(|| album_stamp(album, j as i64));
        if let (Some(album_id), Some(stamp)) = (target, stamp) {
            if passed_over(album, album_id, stamp, &existing_tracks) {
                seen_album_ids.insert(album_id);
                for t in album.releases.iter().flat_map(|r| r.tracks.iter()) {
                    existing_tracks.remove(&t.rel);
                }
                built += 1;
                if built % 50 == 0 {
                    progress(&album_title_of(album), "build", built, build_total);
                }
                continue;
            }
        }
        progress(&album_title_of(album), "build", built, build_total);
        built += 1;
        match target {
            Some(album_id) => {
                seen_album_ids.insert(album_id);
                if build_stamps.contains_key(&album_id) {
                    set_album_stamp(pool, album_id, None).await?;
                }
                sqlx::query("UPDATE album SET sort_order = ? WHERE id = ?")
                    .bind(j as i64)
                    .bind(album_id)
                    .execute(pool)
                    .await
                    .map_err(|e| e.to_string())?;
                reconcile_album(pool, library_id, cache_base, album_id, album, &mut existing_tracks, &snapshots)
                    .await?;
                if stamp.is_some() {
                    set_album_stamp(pool, album_id, stamp).await?;
                }
            }
            None => {
                let id = if remote && holds_known_track(album, &existing_tracks) {
                    insert_album_taking_tracks(
                        pool,
                        library_id,
                        cache_base,
                        album,
                        j as i64,
                        &mut existing_tracks,
                        &snapshots,
                    )
                    .await?
                } else {
                    insert_album(pool, library_id, cache_base, album, j as i64).await?
                };
                seen_album_ids.insert(id);
                if stamp.is_some() {
                    set_album_stamp(pool, id, stamp).await?;
                }
            }
        }
    }
    if !orphans.loose.is_empty() {
        progress("loose tracks", "build", built, build_total);
        let (sound_loose, music_loose): (Vec<_>, Vec<_>) =
            orphans.loose.into_iter().partition(|t| t.sound);
        for (loose, sound) in [(music_loose, false), (sound_loose, true)] {
            if loose.is_empty() {
                continue;
            }
            let (container_id, release_id) =
                ensure_loose_container(pool, library_id, None, sound).await?;
            reconcile_loose_tracks(
                pool,
                library_id,
                container_id,
                release_id,
                &loose,
                &mut existing_tracks,
            )
            .await?;
        }
    }

    // Global sweeps for anything the scan never claimed.
    // 1. Tracks whose files are gone (or are now unreadable) — after the
    //    hash rescue: a disappeared row whose audio fingerprint reappeared at
    //    exactly one path CREATED THIS SCAN is the same recording moved or
    //    renamed (retagging can't change the fingerprint — it covers the
    //    audio region only). Its identity migrates — plays, loved, playlist
    //    links, user overrides and MB ids — instead of dying with the path.
    //    Strictly one-to-one: duplicate rips legitimately share hashes, and
    //    history must never be spliced onto a guess, so any ambiguity falls
    //    through to today's delete + add.
    finishing("Removing what is no longer there");
    let dead: Vec<(String, i64)> = existing_tracks.into_iter().collect();
    let mut dead_by_hash: HashMap<String, Vec<i64>> = HashMap::new();
    for (_, id) in &dead {
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT audio_hash FROM track WHERE id = ?")
                .bind(id)
                .fetch_optional(pool)
                .await
                .map_err(|e| e.to_string())?;
        if let Some((Some(h),)) = row {
            dead_by_hash.entry(h).or_default().push(*id);
        }
    }
    for (hash, olds) in dead_by_hash {
        if olds.len() != 1 {
            continue; // several vanished copies share this sound — ambiguous
        }
        let old_id = olds[0];
        let mut news: Vec<i64> = sqlx::query_as::<_, (i64,)>(
            "SELECT t.id FROM track t JOIN media_entry me ON me.id = t.id
             WHERE me.library_id = ? AND t.audio_hash = ? AND t.id != ?",
        )
        .bind(library_id)
        .bind(&hash)
        .bind(old_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(id,)| id)
        .filter(|id| !original_track_ids.contains(id))
        .collect();
        if news.len() != 1 {
            continue; // no reappearance, or several candidates — ambiguous
        }
        let new_id = news.remove(0);
        // Same recording, new row: everything attached to the old identity
        // moves over. Credits/tags stay the NEW row's (tags are truth for
        // organization); history/curation follow the sound.
        sqlx::query("UPDATE music_play SET track_id = ? WHERE track_id = ?")
            .bind(new_id)
            .bind(old_id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        sqlx::query(
            "INSERT OR IGNORE INTO track_loved (track_id, loved_at, level)
             SELECT ?, loved_at, level FROM track_loved WHERE track_id = ?",
        )
        .bind(new_id)
        .bind(old_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
        sqlx::query("UPDATE media_link SET target_entry_id = ? WHERE target_entry_id = ?")
            .bind(new_id)
            .bind(old_id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        // User edits and MB recording ids ride along; collisions (the new
        // row somehow already has the field) keep the new row's value and
        // the leftovers die with the old row.
        sqlx::query("UPDATE OR IGNORE field_override SET entity_id = ? WHERE entity_id = ?")
            .bind(new_id)
            .bind(old_id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
    }
    for (_, track_id) in dead {
        sqlx::query("DELETE FROM media_entry WHERE id = ?")
            .bind(track_id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
    }
    // 1b. Loose containers left empty (their tracks vanished or gained album
    //     tags and moved into real albums). Runs before the album/artist
    //     sweeps so an artist holding only an empty container reads childless.
    sqlx::query(
        "DELETE FROM media_entry WHERE id IN (
            SELECT la.album_id FROM loose_album la
            JOIN media_entry me ON me.id = la.album_id
            WHERE me.library_id = ?
              AND NOT EXISTS (SELECT 1 FROM media_entry c WHERE c.parent_id = la.album_id)
        )",
    )
    .bind(library_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    // 2. Albums nothing claimed: folder gone, or merged away into another
    //    album (their tracks were reparented before this runs). Cache cleanup
    //    skips folders another album still uses (mixed-tag folders). A
    //    scoped run judges only the albums its folders reached.
    for (id, rel) in album_folder_by_id.iter() {
        if seen_album_ids.contains(id) || (scope.is_some() && !scope_album_ids.contains(id)) {
            continue;
        }
        sqlx::query("DELETE FROM media_entry WHERE id = ?")
            .bind(id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        if !rel.is_empty() {
            let shared: Option<(i64,)> = sqlx::query_as(
                "SELECT 1 FROM album al JOIN media_entry me ON me.id = al.id
                 WHERE me.library_id = ? AND al.folder_path = ? LIMIT 1",
            )
            .bind(library_id)
            .bind(rel)
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?;
            if shared.is_none() {
                delete_cached_images_for_entry(pool, library_id, cache_base, rel).await?;
            }
        }
    }
    // Joint-name credits preserved inside MB-matched albums (reconcile keeps
    // MB-tier credits) split in place, so a split-away artist can't survive
    // through them.
    finishing("Sorting out artists");
    apply_splits_to_stored_credits(pool, library_id, &splits).await?;

    // 3. Artists left childless (tag renamed away, or everything under them
    //    vanished) — UNLESS they're still credited somewhere.
    sweep_orphan_artists(pool, library_id, cache_base).await?;

    // Featured names without a page of their own become artists too (runs
    // after the sweeps so it sees the final credit set). The whole library's
    // credits, for a scoped run too: the page the sweep just took may have
    // been the closest one to a name credited anywhere.
    ensure_credit_artists(pool, library_id).await?;

    // Final orphan sweep: the steps after the first one (credit expansion)
    // can themselves strand a page, and a rescan was observed
    // leaving a zero-credit, zero-child artist behind for one extra cycle.
    // Ending on a sweep makes the end state self-consistent every time.
    sweep_orphan_artists(pool, library_id, cache_base).await?;

    // Match-side rows keyed to entities this scan deleted (no FK to cascade
    // them): suppressions, queue rows, id-keyed suggestion cards.
    crate::music_mb::sweep_dead_match_rows(pool, library_id).await?;

    // Albums that look like one album — recomputed whole (a few queries over
    // the album rows; cheap next to the scan) so a scoped run that merged or
    // split something leaves the hints right too. (A server library's are
    // recomputed by its sync, after this returns.)
    if !remote {
        finishing("Looking for albums that belong together");
        crate::music_shape::refresh_hints(pool, library_id).await?;
    }

    Ok(())
}

/// Expand STORED track-credit rows that are themselves a split source ("A & B"
/// as one credit → the members, in place). The scan-time expansion only
/// reaches credits being rewritten — reconcile preserves MB-tier credits
/// untouched, so joint strings inside MB-matched albums would otherwise keep
/// the joint artist alive forever.
async fn apply_splits_to_stored_credits(
    pool: &SqlitePool,
    library_id: &str,
    splits: &ArtistSplits,
) -> Result<(), String> {
    if splits.is_empty() {
        return Ok(());
    }
    let stored: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT tc.track_id, tc.position, tc.name FROM track_credit tc
         JOIN media_entry me ON me.id = tc.track_id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    for (track_id, position, name) in stored {
        let Some(members) = splits.get(&same_name_key(&name)) else { continue };
        let existing: Vec<String> = sqlx::query_as::<_, (String,)>(
            "SELECT name FROM track_credit WHERE track_id = ?",
        )
        .bind(track_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(n,)| n)
        .collect();
        sqlx::query("DELETE FROM track_credit WHERE track_id = ? AND position = ?")
            .bind(track_id)
            .bind(position)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        // First member takes the vacated slot; the rest append past BOTH
        // the remaining max and the vacated slot (when the joint string
        // was the only credit, MAX is empty and appending at 0 would
        // collide with the slot the first member just took).
        let max_remaining: i64 = sqlx::query_scalar::<_, Option<i64>>(
            "SELECT MAX(position) FROM track_credit WHERE track_id = ?",
        )
        .bind(track_id)
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())?
        .unwrap_or(-1);
        let mut next_pos: i64 = std::cmp::max(max_remaining + 1, position + 1);
        let mut first = true;
        for member in members {
            if existing.iter().any(|e| same_name(e, member)) {
                continue;
            }
            let pos = if first { position } else { next_pos };
            if !first {
                next_pos += 1;
            }
            sqlx::query("INSERT INTO track_credit (track_id, position, name) VALUES (?, ?, ?)")
                .bind(track_id)
                .bind(pos)
                .bind(member)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
            first = false;
        }
    }
    Ok(())
}

/// Delete artists that neither hold anything nor are credited anywhere
/// (alias-aware). Runs in rescans AND at the end of every matching pass — the
/// pass replaces parsed credits with authoritative ones, which can orphan an
/// artist that only existed to back a since-replaced credit string (e.g. a
/// "2 Chainz, Lil Wayne" joint credit decomposed by MusicBrainz). Cache
/// cleanup is deliberately shallow: the folder usually still exists and holds
/// live album caches (only the TAG changed), so only the artist's own covers
/// pair goes — and only when no surviving artist shares the folder.
///
/// A credit keeps the page its NAME means, not one it merely links to for
/// lack of a closer one: a page nothing names any more goes, and the caller
/// runs ensure_credit_artists afterwards so what linked to it finds another.
pub(crate) async fn sweep_orphan_artists(
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
) -> Result<usize, String> {
    // Set arithmetic in memory, not correlated subqueries: the one-query
    // version compared every artist's names against every credit with
    // LOWER() on both sides (no index can serve that), 1.7K × 20K — 7.5
    // seconds per sweep, twice per scoped rescan, which was most of what a
    // two-album combine took (2026-10-18, measured). A few flat reads and
    // hash sets do the same in milliseconds.
    let parents: HashSet<i64> = sqlx::query_as::<_, (i64,)>(
        "SELECT DISTINCT parent_id FROM media_entry WHERE library_id = ? AND parent_id IS NOT NULL",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?
    .into_iter()
    .map(|(id,)| id)
    .collect();
    let pages = ArtistPages::load(pool, library_id).await?;
    let mut credited_artists: HashSet<i64> = HashSet::new();
    for (name, _, _) in credited_names(pool, library_id).await? {
        let key = same_name_key(&name);
        credited_artists.extend(pages.by_name.get(&key));
        credited_artists.extend(pages.namesakes.get(&key).into_iter().flatten());
    }
    let childless: Vec<(i64, String)> = sqlx::query_as::<_, (i64, String)>(
        "SELECT a.id, a.folder_path FROM artist a JOIN media_entry me ON me.id = a.id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?
    .into_iter()
    .filter(|(id, _)| !parents.contains(id) && !credited_artists.contains(id))
    .collect();
    let swept = childless.len();
    for (id, rel) in childless {
        crate::music_art::purge_artist_images(pool, library_id, cache_base, id).await?;
        sqlx::query("DELETE FROM media_entry WHERE id = ?")
            .bind(id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        if !rel.is_empty() {
            let shared: Option<(i64,)> = sqlx::query_as(
                "SELECT 1 FROM artist a JOIN media_entry me ON me.id = a.id
                 WHERE me.library_id = ? AND a.folder_path = ? LIMIT 1",
            )
            .bind(library_id)
            .bind(&rel)
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?;
            if shared.is_none() {
                sqlx::query(
                    "DELETE FROM cached_images WHERE library_id = ? AND entry_folder_path = ?",
                )
                .bind(library_id)
                .bind(&rel)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
                let _ = std::fs::remove_dir_all(cache_base.join(&rel).join("covers"));
                let _ = std::fs::remove_dir_all(cache_base.join(&rel).join("covers_thumb"));
            }
        }
    }
    Ok(swept)
}

// ---------------------------------------------------------------------------
// Browse queries (commands)
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct AlbumCard {
    pub id: i64,
    pub title: String,
    pub year: Option<String>,
    /// Full release date (YYYY or YYYY-MM-DD) — client-side date sorting.
    pub release_date: Option<String>,
    pub covers: Vec<String>,
    pub selected_cover: Option<String>,
    pub track_count: i64,
    pub release_count: i64,
    pub runtime_secs: i64,
    /// Owning artist — set on appears-on cards (another artist's album).
    pub artist_title: Option<String>,
    /// Match-state dot (music_mb::album_dot_states): matched / partial /
    /// unmatched / ignored.
    pub mb_state: Option<String>,
    /// Full artist credit for the album header line: the album_artist_credit
    /// rows when multi-artist, else the single owner. Each linkable when the
    /// library has that artist.
    pub artists: Vec<CreditView>,
}

#[derive(Debug, Serialize)]
pub struct ArtistDetail {
    pub id: i64,
    pub title: String,
    pub covers: Vec<String>,
    pub selected_cover: Option<String>,
    pub album_count: i64,
    pub track_count: i64,
    pub albums: Vec<AlbumCard>,
    /// Other artists' albums this artist is credited on (features).
    pub appears_on: Vec<AlbumCard>,
    /// Album-less tracks (from the artist's hidden loose container),
    /// rendered as a flat "Tracks" section.
    pub loose_tracks: Vec<TrackView>,
    /// User-written biography (nothing fills this automatically yet).
    pub biography: Option<String>,
    /// Band membership (MusicBrainz "member of band"): this group's members,
    /// current first, former after with their years — by MBID, linked where
    /// the library has the person. Empty for people and unfetched groups.
    pub members: Vec<crate::membership::MemberView>,
    /// The groups this artist is in, each with the group's albums when the
    /// group is in the library — a section of its own on the page; the
    /// albums stay the group's and never count here (user's call).
    pub member_of: Vec<MemberOfView>,
}

#[derive(Debug, Serialize)]
pub struct MemberOfView {
    pub group: crate::membership::MemberView,
    pub albums: Vec<AlbumCard>,
}

/// An artist's own albums (credited, or credited to one of their personas),
/// real albums only — the artist page's Releases, and a group's albums on
/// a member's page. Bind the artist id.
const ARTIST_ALBUM_ROWS_SQL: &str =
    "SELECT al.id, al.title, al.release_date, al.folder_path, al.selected_cover,
            (SELECT COUNT(*) FROM media_entry t WHERE t.parent_id = al.id),
            (SELECT COUNT(*) FROM album_release ar WHERE ar.album_id = al.id),
            COALESCE((SELECT SUM(t.runtime) FROM track t
                      JOIN media_entry me2 ON me2.id = t.id
                      JOIN track_release tr ON tr.track_id = t.id
                      JOIN album_release ar2 ON ar2.id = tr.release_id
                      WHERE me2.parent_id = al.id AND ar2.is_default = 1), 0)
     FROM album al
     JOIN media_entry me ON me.id = al.id
     WHERE EXISTS (SELECT 1 FROM album_artist_credit ac
                   WHERE ac.album_id = al.id
                     AND (ac.artist_id = ?1
                          -- An alter ego's records are this artist's
                          -- records: same human, so they belong in
                          -- the discography rather than the
                          -- appears-on shelf below.
                          OR ac.artist_id IN (SELECT persona_id FROM artist_persona
                                              WHERE parent_id = ?1)))
       AND NOT EXISTS (SELECT 1 FROM loose_album la WHERE la.album_id = al.id)
       AND NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = al.id)
     ORDER BY al.sort_order, al.release_date, al.sort_title COLLATE NOCASE";

async fn covers_for(
    pool: &SqlitePool,
    library_id: &str,
    folder_path: &str,
) -> Result<Vec<String>, String> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT cached_path FROM cached_images
         WHERE library_id = ? AND entry_folder_path = ? AND image_type = 'cover'
         ORDER BY source_filename",
    )
    .bind(library_id)
    .bind(folder_path)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows.into_iter().map(|(p,)| p).collect())
}

/// A display credit from a stamped row: the spelling AS CREDITED (what the
/// matched release says, else what the tags say), linked when its artist_id
/// points at a live artist. Renaming an artist changes their page, not what
/// records say — MusicBrainz's own credited-as model (user ruling
/// 2026-09-20: Yeezus reads "Kanye West" and links to the Ye page; "God"
/// reads "God" and links wherever the user pointed it). A stale id reads
/// as unlinked. No name matching happens here — resolve_credit_ids already
/// decided who this is.
fn credit_view(name: String, artist_id: Option<i64>, pages: &ArtistPages) -> CreditView {
    CreditView { name, artist_id: artist_id.filter(|id| pages.title(*id).is_some()) }
}

/// Stamp artist ids onto every credit row of a library — the ONE place
/// credit identity is decided, by the rule on CreditPages: the page of that
/// name, else the closest one.
///
/// Runs after anything that changes credits, artists, or redirects (scan and
/// rescan tails via ensure_credit_artists, matching passes, merges, credit
/// edits). Idempotent, and re-running heals stale stamps left by artist
/// deletes — which is why artist_id carries no FOREIGN KEY.
pub(crate) async fn resolve_credit_ids(pool: &SqlitePool, library_id: &str) -> Result<(), String> {
    stamp_credits(pool, library_id, &CreditPages::load(pool, library_id).await?).await
}

async fn stamp_credits(
    pool: &SqlitePool,
    library_id: &str,
    credits: &CreditPages,
) -> Result<(), String> {
    // Worked out before the write lock is taken; a name credited since then
    // is looked up on the spot.
    let known: HashMap<&str, Option<i64>> = credits
        .credited
        .iter()
        .map(|(name, _, _)| (name.as_str(), credits.page_for(name)))
        .collect();
    let resolve =
        |name: &str| known.get(name).copied().unwrap_or_else(|| credits.page_for(name));

    // ONE transaction for every write. On a fresh create this pass stamps
    // every credit row in the library (~thousands), and each autocommit
    // statement costs SQLite a journal sync — several thousand fsyncs made
    // the scan look hung at its tail. Batched, it's one sync.
    // (The old parent→solo-row backfill is gone with the artist parent
    // itself: write_album_credits guarantees rows on every insert/reconcile.)
    // IMMEDIATE: this reads first, then writes. A deferred BEGIN takes its
    // snapshot on the read, and any other connection committing before the
    // first write (a cache row landing from the release picker or a
    // prefetch) makes the upgrade fail at once with SQLITE_BUSY_SNAPSHOT
    // (517, "database is locked") — the busy timeout never gets a say.
    // Taking the write lock up front lets that timeout do its job instead.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(|e| e.to_string())?;

    let track_rows: Vec<(i64, i64, String, Option<i64>)> = sqlx::query_as(
        "SELECT tc.track_id, tc.position, tc.name, tc.artist_id FROM track_credit tc
         JOIN media_entry me ON me.id = tc.track_id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    for (track_id, position, name, stored) in track_rows {
        let resolved = resolve(&name);
        if resolved != stored {
            sqlx::query("UPDATE track_credit SET artist_id = ? WHERE track_id = ? AND position = ?")
                .bind(resolved)
                .bind(track_id)
                .bind(position)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        }
    }

    let album_rows: Vec<(i64, i64, String, Option<i64>)> = sqlx::query_as(
        "SELECT ac.album_id, ac.position, ac.name, ac.artist_id FROM album_artist_credit ac
         JOIN media_entry me ON me.id = ac.album_id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    for (album_id, position, name, stored) in album_rows {
        let resolved = resolve(&name);
        if resolved != stored {
            sqlx::query(
                "UPDATE album_artist_credit SET artist_id = ? WHERE album_id = ? AND position = ?",
            )
            .bind(resolved)
            .bind(album_id)
            .bind(position)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        }
    }

    tx.commit().await.map_err(|e| e.to_string())
}

/// The track_meta main-artist string as the UI shows it: the current title
/// of the page it means.
pub(crate) fn canonical_artist_name(name: Option<String>, pages: &ArtistPages) -> Option<String> {
    name.map(|n| pages.of(&n).and_then(|id| pages.title(id)).map(str::to_string).unwrap_or(n))
}

/// Tracks in the loose container under `parent` (an artist entry, or None for
/// the library-root container), as full TrackViews with resolved credits.
/// Empty when no container exists.
pub(crate) async fn loose_tracks_for(
    pool: &SqlitePool,
    library_id: &str,
    parent: Option<i64>,
) -> Result<Vec<TrackView>, String> {
    // The MUSIC container only — sound loose tracks live in their own
    // sound-marked container and never surface here.
    let container: Option<(i64,)> = match parent {
        Some(pid) => sqlx::query_as(
            "SELECT la.album_id FROM loose_album la
             JOIN media_entry me ON me.id = la.album_id
             WHERE me.library_id = ? AND me.parent_id = ?
               AND NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = la.album_id)",
        )
        .bind(library_id)
        .bind(pid)
        .fetch_optional(pool)
        .await,
        None => sqlx::query_as(
            "SELECT la.album_id FROM loose_album la
             JOIN media_entry me ON me.id = la.album_id
             WHERE me.library_id = ? AND me.parent_id IS NULL
               AND NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = la.album_id)",
        )
        .bind(library_id)
        .fetch_optional(pool)
        .await,
    }
    .map_err(|e| e.to_string())?;
    let Some((container_id,)) = container else {
        return Ok(Vec::new());
    };

    let pages = ArtistPages::load(pool, library_id).await?;

    let credit_rows: Vec<(i64, String, Option<i64>)> = sqlx::query_as(
        "SELECT tc.track_id, tc.name, tc.artist_id FROM track_credit tc
         JOIN media_entry me ON me.id = tc.track_id
         WHERE me.parent_id = ?
         ORDER BY tc.track_id, tc.position",
    )
    .bind(container_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut credits_by_track: HashMap<i64, Vec<CreditView>> = HashMap::new();
    for (track_id, name, artist_id) in credit_rows {
        credits_by_track
            .entry(track_id)
            .or_default()
            .push(credit_view(name, artist_id, &pages));
    }

    let track_rows: Vec<(i64, String, Option<i64>, Option<i64>, Option<i64>, Option<String>, String, i64, Option<String>, Option<String>, Option<i64>, Option<String>)> =
        sqlx::query_as(
            &format!(
            "SELECT t.id, t.title, t.track_number, t.disc_number, t.runtime, tm.artist_name, t.file_path,
                    {PLAY_COUNT_SQL},
                    (SELECT tl.level FROM track_loved tl WHERE tl.track_id = t.id),
                    tm.codec, tm.bitrate_kbps, tm.bitrate_mode
             FROM track t
             JOIN media_entry me ON me.id = t.id
             LEFT JOIN track_meta tm ON tm.track_id = t.id
             WHERE me.parent_id = ?
             ORDER BY t.sort_order, t.file_path COLLATE NOCASE"
            ),
        )
        .bind(container_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    let mut tracks = Vec::new();
    for (id, title, track_number, disc_number, runtime, artist_name, rel, play_count, loved, codec, bitrate_kbps, bitrate_mode) in track_rows {
        tracks.push(TrackView {
            id,
            title,
            track_number,
            disc_number,
            runtime_secs: runtime,
            artist_name: canonical_artist_name(artist_name, &pages),
            file_path: resolve_music_path(pool, library_id, &rel).await?,
            play_count,
            loved,
            credits: credits_by_track.remove(&id).unwrap_or_default(),
            codec,
            bitrate_kbps,
            bitrate_mode,
        });
    }
    Ok(tracks)
}

#[tauri::command]
pub async fn get_artist_detail(
    state: State<'_, AppState>,
    entry_id: i64,
) -> Result<ArtistDetail, String> {
    let pool = &state.app_db;
    let (library_id, title, folder_path, selected_cover, biography, mbid): (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT me.library_id, a.title, a.folder_path, a.selected_cover, a.biography, a.musicbrainz_id
         FROM artist a JOIN media_entry me ON me.id = a.id WHERE a.id = ?",
    )
    .bind(entry_id)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;

    let album_rows: Vec<(i64, String, Option<String>, String, Option<String>, i64, i64, i64)> =
        sqlx::query_as(ARTIST_ALBUM_ROWS_SQL)
            .bind(entry_id)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;

    // Album-level credits for the per-album artist lines — every album has
    // rows now, so the owner argument is only a mid-scan/rowless fallback.
    let self_title_for_cards = title.clone();
    let pages = ArtistPages::load(pool, &library_id).await?;
    let credit_rows: Vec<(i64, String, Option<i64>)> = sqlx::query_as(
        "SELECT ac.album_id, ac.name, ac.artist_id FROM album_artist_credit ac
         JOIN media_entry me ON me.id = ac.album_id
         WHERE me.library_id = ? ORDER BY ac.album_id, ac.position",
    )
    .bind(&library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut credits_by_album: HashMap<i64, Vec<(String, Option<i64>)>> = HashMap::new();
    for (aid, name, artist_id) in credit_rows {
        credits_by_album.entry(aid).or_default().push((name, artist_id));
    }
    let album_artists = |album_id: i64, owner: Option<(&str, i64)>| -> Vec<CreditView> {
        match credits_by_album.get(&album_id) {
            Some(rows) if !rows.is_empty() => rows
                .iter()
                .map(|(n, id)| credit_view(n.clone(), *id, &pages))
                .collect(),
            _ => owner
                .map(|(name, id)| vec![CreditView { name: name.to_string(), artist_id: Some(id) }])
                .unwrap_or_default(),
        }
    };

    let album_dots = crate::music_mb::album_dot_states(pool, &library_id).await?;
    let mut albums = Vec::new();
    let mut track_count = 0;
    for (id, title, release_date, folder, sel, tracks, releases, runtime) in album_rows {
        track_count += tracks;
        albums.push(AlbumCard {
            id,
            title: title.clone(),
            year: release_date.as_ref().map(|d| d.chars().take(4).collect()),
            release_date,
            covers: covers_for(pool, &library_id, &folder).await?,
            selected_cover: sel,
            track_count: tracks,
            release_count: releases,
            runtime_secs: runtime,
            artist_title: None,
            mb_state: album_dots.get(&id).map(|s| s.to_string()),
            artists: album_artists(id, Some((&self_title_for_cards, entry_id))),
        });
    }

    // Other artists' albums where this artist appears in a track credit —
    // the whole page for feature-only artists, a bonus section for the rest.
    let appears_rows: Vec<(i64, String, Option<String>, String, Option<String>, Option<String>, i64)> =
        sqlx::query_as(
            "SELECT DISTINCT al.id, al.title, al.release_date, al.folder_path, al.selected_cover,
                    (SELECT ac0.name FROM album_artist_credit ac0
                     WHERE ac0.album_id = al.id ORDER BY ac0.position LIMIT 1),
                    (SELECT COUNT(DISTINCT tc2.track_id) FROM track_credit tc2
                     JOIN media_entry tme2 ON tme2.id = tc2.track_id
                     WHERE tme2.parent_id = al.id AND tc2.artist_id = ?1)
             FROM track_credit tc
             JOIN media_entry tme ON tme.id = tc.track_id
             JOIN album al ON al.id = tme.parent_id
             JOIN media_entry ame ON ame.id = al.id
             WHERE ame.library_id = ?2
               AND tc.artist_id = ?1
               AND NOT EXISTS (SELECT 1 FROM album_artist_credit ac
                               WHERE ac.album_id = al.id
                                 AND (ac.artist_id = ?1
                                      OR ac.artist_id IN (SELECT persona_id FROM artist_persona
                                                          WHERE parent_id = ?1)))
               AND NOT EXISTS (SELECT 1 FROM loose_album la WHERE la.album_id = al.id)
               AND NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = al.id)
             ORDER BY al.release_date, al.sort_title COLLATE NOCASE",
        )
        .bind(entry_id)
        .bind(&library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    let mut appears_on = Vec::new();
    for (id, atitle, release_date, folder, sel, owner, credited_tracks) in appears_rows {
        let artists = match credits_by_album.get(&id) {
            Some(rows) if !rows.is_empty() => rows
                .iter()
                .map(|(n, aid)| credit_view(n.clone(), *aid, &pages))
                .collect(),
            _ => owner
                .clone()
                .map(|o| vec![CreditView { name: o, artist_id: None }])
                .unwrap_or_default(),
        };
        appears_on.push(AlbumCard {
            id,
            title: atitle,
            year: release_date.as_ref().map(|d| d.chars().take(4).collect()),
            release_date,
            covers: covers_for(pool, &library_id, &folder).await?,
            selected_cover: sel,
            track_count: credited_tracks,
            release_count: 1,
            runtime_secs: 0,
            artist_title: owner,
            mb_state: album_dots.get(&id).map(|s| s.to_string()),
            artists,
        });
    }

    let loose_tracks = loose_tracks_for(pool, &library_id, Some(entry_id)).await?;
    track_count += loose_tracks.len() as i64;

    // Band membership — a lens beside the credits, never a change to them.
    // A group this artist is in shows its albums here as context; they stay
    // the group's (not in this page's counts).
    let (members, groups) =
        crate::membership::for_artist(pool, &library_id, mbid.as_deref()).await?;
    let mut member_of = Vec::with_capacity(groups.len());
    for group in groups {
        let mut cards = Vec::new();
        if let Some(gid) = group.artist_id {
            let rows: Vec<(i64, String, Option<String>, String, Option<String>, i64, i64, i64)> =
                sqlx::query_as(ARTIST_ALBUM_ROWS_SQL)
                    .bind(gid)
                    .fetch_all(pool)
                    .await
                    .map_err(|e| e.to_string())?;
            for (id, atitle, release_date, folder, sel, tracks, releases, runtime) in rows {
                cards.push(AlbumCard {
                    id,
                    title: atitle,
                    year: release_date.as_ref().map(|d| d.chars().take(4).collect()),
                    release_date,
                    covers: covers_for(pool, &library_id, &folder).await?,
                    selected_cover: sel,
                    track_count: tracks,
                    release_count: releases,
                    runtime_secs: runtime,
                    artist_title: Some(group.name.clone()),
                    mb_state: album_dots.get(&id).map(|s| s.to_string()),
                    artists: album_artists(id, Some((group.name.as_str(), gid))),
                });
            }
        }
        member_of.push(MemberOfView { group, albums: cards });
    }

    // Folder art first, fetched images appended after — gap-fill precedence.
    let mut covers = covers_for(pool, &library_id, &folder_path).await?;
    covers.extend(covers_for(pool, &library_id, &crate::music_art::artist_fetch_rel(entry_id)).await?);

    Ok(ArtistDetail {
        id: entry_id,
        title,
        covers,
        selected_cover,
        album_count: albums.len() as i64,
        track_count,
        albums,
        appears_on,
        loose_tracks,
        biography,
        members,
        member_of,
    })
}

#[derive(Debug, Serialize)]
pub struct CreditView {
    pub name: String,
    /// Artist entry id when this library has them as an artist (linkable).
    pub artist_id: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct TrackView {
    pub id: i64,
    pub title: String,
    pub track_number: Option<i64>,
    pub disc_number: Option<i64>,
    pub runtime_secs: Option<i64>,
    pub artist_name: Option<String>,
    pub file_path: String,
    pub play_count: i64,
    pub loved: Option<String>,
    /// Ordered credits (main first, then features), comma-joined by the UI.
    pub credits: Vec<CreditView>,
    /// Codec badge facts: lofty's file type lowercased ("flac", "mpeg",
    /// "aac"…), measured average bitrate, and for MP3 the frame-read
    /// "cbr"/"vbr" verdict.
    pub codec: Option<String>,
    pub bitrate_kbps: Option<i64>,
    pub bitrate_mode: Option<String>,
}

/// (the scanner's cue finding, the user's override) for one release.
pub(crate) async fn release_pre_emphasis_facts(
    pool: &SqlitePool,
    release_id: i64,
) -> Result<(bool, Option<bool>), String> {
    let row: Option<(i64, Option<i64>)> = sqlx::query_as(
        "SELECT ar.cue_pre_emphasis, p.pre_emphasis FROM album_release ar
         LEFT JOIN album_release_pref p ON p.album_id = ar.album_id AND p.folder_path = ar.folder_path
         WHERE ar.id = ?",
    )
    .bind(release_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(match row {
        Some((cue, pref)) => (cue != 0, pref.map(|v| v != 0)),
        None => (false, None),
    })
}

/// Should this track play through the de-emphasis filter? Its release's
/// effective answer; false for tracks outside any release.
pub(crate) async fn track_pre_emphasis(pool: &SqlitePool, track_id: i64) -> bool {
    let release: Option<(i64,)> =
        sqlx::query_as("SELECT release_id FROM track_release WHERE track_id = ?")
            .bind(track_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    let Some((rid,)) = release else { return false };
    match release_pre_emphasis_facts(pool, rid).await {
        Ok((cue, pref)) => pref.unwrap_or(cue),
        Err(_) => false,
    }
}

#[derive(Debug, Serialize)]
pub struct ReleaseView {
    pub id: i64,
    pub label: Option<String>,
    pub is_default: bool,
    pub disc_count: i64,
    pub year: Option<String>,
    /// Folder leaf — the versions menu's differentiator when labels collide.
    pub folder: String,
    /// The release's folder, library-relative — the value a track's
    /// release_key names to live in this release (the bulk editor's "Move
    /// to release").
    pub folder_path: String,
    /// Distinct codecs of this release's tracks, uppercased ("FLAC", "WAV").
    pub codecs: Vec<String>,
    /// The FILES carry a MusicBrainz release id — this copy can pin the
    /// album's release exactly.
    pub has_mb_tag: bool,
    /// This release holds its own pinned MusicBrainz pressing.
    pub mb_matched: bool,
    /// Disc names on multi-disc sets ("Jupiter"/"Mars"): the tracks'
    /// effective disc_subtitle (rename, else the pressing's medium title,
    /// else the DISCSUBTITLE tag).
    pub disc_titles: Vec<DiscTitleView>,
    pub tracks: Vec<TrackView>,
    /// The release's OWN title (its tracks' majority album tag) when it
    /// differs is worth showing; None pre-rescan or untagged — fall back to
    /// the album title.
    pub title: Option<String>,
    /// Folder leaves whose tracks were poured INTO this release (their
    /// release_key names this folder). Non-empty = the page offers to
    /// separate them again.
    pub merged_folders: Vec<String>,
    /// Label and catalogue number, by majority of the tracks' effective tags.
    pub label_name: Option<String>,
    pub catalog_number: Option<String>,
    /// This release's art: the pooled album covers that live under ITS
    /// folders (bare names belong to the default release). Never empty when
    /// the album has any art — releases with none fall back to the full pool.
    pub covers: Vec<String>,
    /// Play this release through the de-emphasis filter: the user's word
    /// (pre_emphasis_pref) when given, else what the cue sheet said.
    pub pre_emphasis: bool,
    /// The scanner found FLAGS PRE in the release folder's cue sheet.
    pub cue_pre_emphasis: bool,
    /// The user's override (album_release_pref), None = defer to the cue.
    pub pre_emphasis_pref: Option<bool>,
    /// The user's cover pick for this release (album_release_pref), when it
    /// still exists in the pool.
    pub selected_cover: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DiscTitleView {
    pub disc: i64,
    pub title: String,
}

#[derive(Debug, Serialize)]
pub struct AlbumDetail {
    pub id: i64,
    pub title: String,
    /// The album's title comes from an override — the user's rename or the
    /// MusicBrainz match — rather than from tags. Either outranks every
    /// release's own tag title in headers (tags are the lowest tier); the
    /// tag titles stay visible only as the versions menu's differentiator.
    pub title_overridden: bool,
    /// "album" | "single" | "ep" | "compilation" | … — drives the page eyebrow.
    pub album_type: String,
    pub year: Option<String>,
    /// None = artist-less album (lives at the library root).
    pub artist_id: Option<i64>,
    pub artist_title: Option<String>,
    /// Multi-artist albums: the full ordered credit ("Drake · Future"), each
    /// linkable when the library has that artist. Empty = single artist —
    /// the header shows artist_title as before.
    pub artist_credits: Vec<CreditView>,
    pub covers: Vec<String>,
    pub selected_cover: Option<String>,
    pub genres: Vec<String>,
    pub releases: Vec<ReleaseView>,
    /// Sound-side entry (a virtual collection) — the page swaps its music
    /// affordances (MB, credits) for collection ones (move tracks, etc.).
    pub is_sound: bool,
    /// Matched to a MusicBrainz release: enables re-checking our track list
    /// against it, which is how a mistagged track that silently kept its own
    /// credits gets found.
    pub mb_matched: bool,
    /// Owning library — collection dialogs (move/create) are library-scoped.
    pub library_id: String,
}

/// Resolve a track's library-relative file path to an absolute one by probing
/// the library's music base folders. A server library's track has no file
/// here: its stored path is a locator the player resolves when it plays
/// (remote.rs), and it passes through as it is.
pub(crate) async fn resolve_music_path(
    pool: &SqlitePool,
    library_id: &str,
    rel: &str,
) -> Result<String, String> {
    if crate::remote::is_locator(rel) {
        return Ok(rel.to_string());
    }
    let bases: Vec<(String,)> = sqlx::query_as(
        "SELECT path FROM library_path WHERE library_id = ? AND kind = 'music' ORDER BY sort_order, id",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    for (base,) in &bases {
        let abs = Path::new(base).join(rel);
        if abs.exists() {
            return Ok(abs.to_string_lossy().to_string());
        }
    }
    // Fall back to the first base even if the probe failed (network drive
    // hiccups shouldn't hard-error the whole album page).
    bases
        .first()
        .map(|(b,)| Path::new(b).join(rel).to_string_lossy().to_string())
        .ok_or_else(|| "library has no music folders".to_string())
}

#[tauri::command]
pub async fn get_album_detail(
    state: State<'_, AppState>,
    entry_id: i64,
) -> Result<AlbumDetail, String> {
    let pool = &state.app_db;
    let (library_id, title, release_date, folder_path, selected_cover, album_type): (
        String,
        String,
        Option<String>,
        String,
        Option<String>,
        String,
    ) = sqlx::query_as(
        "SELECT me.library_id, al.title, al.release_date, al.folder_path, al.selected_cover, al.album_type
         FROM album al JOIN media_entry me ON me.id = al.id WHERE al.id = ?",
    )
    .bind(entry_id)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;

    // The album's artist is its FIRST credit row (albums have no artist
    // parent). Credit-less albums (no artist tags anywhere) have neither.
    let first_credit: Option<(String, Option<i64>)> = sqlx::query_as(
        "SELECT name, artist_id FROM album_artist_credit
         WHERE album_id = ? ORDER BY position LIMIT 1",
    )
    .bind(entry_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    // Display the linked artist's CANONICAL title when the credit resolves
    // (same rule as credit_view) — the raw credit string only when it doesn't.
    let parent_id: Option<i64> = first_credit.as_ref().and_then(|(_, aid)| *aid);
    let artist_title: Option<String> = match parent_id {
        Some(aid) => sqlx::query_as::<_, (String,)>("SELECT title FROM artist WHERE id = ?")
            .bind(aid)
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?
            .map(|(t,)| t)
            .or_else(|| first_credit.as_ref().map(|(n, _)| n.clone())),
        None => first_credit.as_ref().map(|(n, _)| n.clone()),
    };

    let genres: Vec<(String,)> = sqlx::query_as(
        "SELECT g.name FROM album_genre ag JOIN genre g ON g.id = ag.genre_id
         WHERE ag.album_id = ? ORDER BY g.name",
    )
    .bind(entry_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;

    let release_rows: Vec<(i64, Option<String>, i64, i64, Option<String>, String, Option<String>, Option<String>, Option<String>, Option<String>)> =
        sqlx::query_as(
            "SELECT id, label, is_default, disc_count, release_date, folder_path, mb_release_id, title,
                    label_name, catalog_number
         FROM album_release WHERE album_id = ?
         ORDER BY is_default DESC, label",
        )
        .bind(entry_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;

    // Per-release art attribution. The scan pools every release's covers into
    // one cached set for the album folder, prefixing non-default releases'
    // files with their source folder's leaf ("{leaf}_{name}") while the album
    // root and the default release keep bare names — so ownership is
    // recoverable from the cached filename alone.
    let cover_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT source_filename, cached_path FROM cached_images
         WHERE library_id = ? AND entry_folder_path = ? AND image_type = 'cover'
         ORDER BY source_filename",
    )
    .bind(&library_id)
    .bind(&folder_path)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    // The user's per-release cover picks, folder-keyed (case-folded).
    let pref_covers: HashMap<String, String> = sqlx::query_as::<_, (String, String)>(
        "SELECT folder_path, cover FROM album_release_pref
         WHERE album_id = ? AND cover IS NOT NULL AND cover <> ''",
    )
    .bind(entry_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?
    .into_iter()
    .map(|(f, c)| (f.to_lowercase(), c))
    .collect();
    // Folder leaves each release owns: its own folder plus every folder its
    // tracks live in (disc subfolders, combined-in sources).
    let leaf = |p: &str| p.rsplit(['\\', '/']).next().unwrap_or(p).to_lowercase();
    let mut leaves_by_release: HashMap<i64, std::collections::HashSet<String>> = HashMap::new();
    for (rid, _, _, _, _, rfolder, _, _, _, _) in &release_rows {
        leaves_by_release.entry(*rid).or_default().insert(leaf(rfolder));
    }
    let track_folder_rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT tr.release_id, t.file_path FROM track t
         JOIN track_release tr ON tr.track_id = t.id
         JOIN media_entry me ON me.id = t.id
         WHERE me.parent_id = ?",
    )
    .bind(entry_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    for (rid, rel) in &track_folder_rows {
        if let Some((parent, _)) = rel.rsplit_once(['\\', '/']) {
            leaves_by_release.entry(*rid).or_default().insert(leaf(parent));
        }
    }
    // A cached name with ANY release's prefix is owned; the rest are bare and
    // belong to the default release (album root + default-folder art).
    let all_leaves: std::collections::HashSet<&String> =
        leaves_by_release.values().flatten().collect();
    let is_prefixed = |name_lower: &str| {
        all_leaves.iter().any(|l| {
            name_lower.len() > l.len() + 1
                && name_lower.starts_with(l.as_str())
                && name_lower.as_bytes()[l.len()] == b'_'
        })
    };

    // Every name each library artist answers to (title + aliases), for
    // linking credits to their pages — displayed under current artist titles.
    let pages = ArtistPages::load(pool, &library_id).await?;

    // The album's artist credit line (every album carries rows).
    let album_credit_rows: Vec<(String, Option<i64>)> = sqlx::query_as(
        "SELECT name, artist_id FROM album_artist_credit WHERE album_id = ? ORDER BY position",
    )
    .bind(entry_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let artist_credits: Vec<CreditView> = album_credit_rows
        .into_iter()
        .map(|(n, aid)| credit_view(n, aid, &pages))
        .collect();

    // All credits for the album's tracks, grouped per track in order.
    let credit_rows: Vec<(i64, String, Option<i64>)> = sqlx::query_as(
        "SELECT tc.track_id, tc.name, tc.artist_id FROM track_credit tc
         JOIN media_entry me ON me.id = tc.track_id
         WHERE me.parent_id = ?
         ORDER BY tc.track_id, tc.position",
    )
    .bind(entry_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut credits_by_track: HashMap<i64, Vec<CreditView>> = HashMap::new();
    for (track_id, name, artist_id) in credit_rows {
        credits_by_track
            .entry(track_id)
            .or_default()
            .push(credit_view(name, artist_id, &pages));
    }

    let mut releases = Vec::new();
    for (rid, label, is_default, disc_count, rdate, folder_path, mb_release_id, rtitle, label_name, catalog_number) in release_rows {
        let track_rows: Vec<(i64, String, Option<i64>, Option<i64>, Option<i64>, Option<String>, String, i64, Option<String>, Option<String>, Option<i64>, Option<String>)> =
            sqlx::query_as(
                &format!(
                "SELECT t.id, t.title, t.track_number, t.disc_number, t.runtime, tm.artist_name, t.file_path,
                        {PLAY_COUNT_SQL},
                        (SELECT tl.level FROM track_loved tl WHERE tl.track_id = t.id),
                        tm.codec, tm.bitrate_kbps, tm.bitrate_mode
                 FROM track t
                 JOIN track_release tr ON tr.track_id = t.id
                 LEFT JOIN track_meta tm ON tm.track_id = t.id
                 WHERE tr.release_id = ?
                 ORDER BY t.sort_order, t.title COLLATE NOCASE"
                ),
            )
            .bind(rid)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
        let mut tracks = Vec::new();
        let mut codecs: Vec<String> = Vec::new();
        for (id, title, track_number, disc_number, runtime, artist_name, rel, play_count, loved, codec, bitrate_kbps, bitrate_mode) in track_rows {
            if let Some(c) = codec.clone().filter(|c| !c.is_empty()) {
                let c = c.to_uppercase();
                if !codecs.contains(&c) {
                    codecs.push(c);
                }
            }
            tracks.push(TrackView {
                id,
                title,
                track_number,
                disc_number,
                runtime_secs: runtime,
                artist_name: canonical_artist_name(artist_name, &pages),
                file_path: resolve_music_path(pool, &library_id, &rel).await?,
                play_count,
                loved,
                credits: credits_by_track.remove(&id).unwrap_or_default(),
                codec,
                bitrate_kbps,
                bitrate_mode,
            });
        }
        // Disc names, as the scanner stamped them from the effective tags.
        let disc_titles = resolved_disc_titles(pool, rid).await?;

        // This release's OWN art and nothing else: covers under its folders,
        // plus the bare-named ones when it's the default. Releases don't
        // pool — one with no art of its own shows the placeholder.
        let my_leaves = leaves_by_release.get(&rid);
        let release_covers: Vec<String> = cover_rows
            .iter()
            .filter(|(name, _)| {
                let lower = name.to_lowercase();
                let owned = my_leaves.is_some_and(|ls| {
                    ls.iter().any(|l| {
                        lower.len() > l.len() + 1
                            && lower.starts_with(l.as_str())
                            && lower.as_bytes()[l.len()] == b'_'
                    })
                });
                owned || (is_default != 0 && !is_prefixed(&lower))
            })
            .map(|(_, path)| path.clone())
            .collect();
        // The release's own pick; else, for the default release, the album's
        // pick — the grid shows that one (ranked: "cover"/"front" first), so
        // the page must agree instead of falling to the folder's first file
        // by name (a "booklet-1.png" above "cover.png").
        let release_selected = pref_covers
            .get(&folder_path.to_lowercase())
            .filter(|c| release_covers.iter().any(|rc| rc == *c))
            .cloned()
            .or_else(|| {
                (is_default != 0)
                    .then(|| selected_cover.clone())
                    .flatten()
                    .filter(|c| release_covers.iter().any(|rc| rc == c))
            });
        // Folders poured into this release: tracks whose own walk folder
        // isn't the release's (their release_key brought them here).
        let mut merged_folders: Vec<String> = Vec::new();
        for (rel_id, rel) in &track_folder_rows {
            if *rel_id != rid {
                continue;
            }
            let wf = walk_folder_of(rel);
            if !wf.eq_ignore_ascii_case(&folder_path) {
                let leaf_name = wf.rsplit(['\\', '/']).next().unwrap_or(&wf).to_string();
                if !merged_folders.iter().any(|m| m.eq_ignore_ascii_case(&leaf_name)) {
                    merged_folders.push(leaf_name);
                }
            }
        }
        merged_folders.sort();

        let (cue_pre, pre_pref) = release_pre_emphasis_facts(pool, rid).await?;
        releases.push(ReleaseView {
            id: rid,
            label,
            is_default: is_default != 0,
            disc_count,
            pre_emphasis: pre_pref.unwrap_or(cue_pre),
            cue_pre_emphasis: cue_pre,
            pre_emphasis_pref: pre_pref,
            year: rdate.map(|d| d.chars().take(4).collect()),
            folder: folder_path
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or(&folder_path)
                .to_string(),
            folder_path: folder_path.clone(),
            codecs,
            has_mb_tag: mb_release_id.as_deref().is_some_and(|m| !m.is_empty()),
            mb_matched: crate::music_mb::release_match_of(pool, entry_id, &folder_path)
                .await?
                .is_some_and(|(v, _)| !v.is_empty()),
            disc_titles: disc_titles
                .into_iter()
                .map(|(disc, title)| DiscTitleView { disc, title })
                .collect(),
            tracks,
            title: rtitle.filter(|t| !t.is_empty()),
            merged_folders,
            label_name: label_name.filter(|t| !t.is_empty()),
            catalog_number: catalog_number.filter(|t| !t.is_empty()),
            covers: release_covers,
            selected_cover: release_selected,
        });
    }

    let is_sound: bool = sqlx::query_as::<_, (i64,)>(
        "SELECT EXISTS(SELECT 1 FROM sound_album sa WHERE sa.album_id = ?)",
    )
    .bind(entry_id)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?
    .0 != 0;

    // Matched to a MusicBrainz release — the page offers a track-list check.
    // Per-release pins: ANY release holding one qualifies the card.
    let mb_matched: bool = sqlx::query_as::<_, (i64,)>(
        "SELECT EXISTS(SELECT 1 FROM release_match rm WHERE rm.album_id = ? AND rm.mb_release_id <> '')",
    )
    .bind(entry_id)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?
    .0 != 0;

    // A rename (either strength) or an MB-matched title wins over the
    // releases' tag titles. The MB apply writes the group's title straight
    // onto the album row (no 'title' override row), so "group-matched" is
    // the MB-side signal — a matched album's title is MusicBrainz's, not
    // the tags'.
    let title_overridden: bool = sqlx::query_as::<_, (i64,)>(
        "SELECT EXISTS(
            SELECT 1 FROM field_override
            WHERE entity_id = ?
              AND ((field = 'title' AND tier IN ('user', 'prematch'))
                OR (field = 'mb_release_group_id' AND value <> ''))
        )",
    )
    .bind(entry_id)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?
    .0 != 0;

    Ok(AlbumDetail {
        id: entry_id,
        title,
        title_overridden,
        album_type,
        year: release_date.map(|d| d.chars().take(4).collect()),
        artist_id: parent_id,
        artist_title,
        artist_credits,
        covers: covers_for(pool, &library_id, &folder_path).await?,
        selected_cover,
        genres: genres.into_iter().map(|(g,)| g).collect(),
        releases,
        is_sound,
        mb_matched,
        library_id,
    })
}

#[derive(Debug, Serialize)]
pub struct MusicCounts {
    pub artists: i64,
    pub albums: i64,
    pub tracks: i64,
    pub sounds: i64,
    pub issues: i64,
}

/// Sidebar counts for a music library.
#[tauri::command]
pub async fn get_music_counts(
    state: State<'_, AppState>,
    library_id: String,
) -> Result<MusicCounts, String> {
    // Sound-marked content lives on its own node: the sounds count is TOTAL
    // sound tracks (every collection plus the loose pool — not collections),
    // and it's excluded from artists/albums/tracks.
    let (artists, albums, tracks, sounds): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
            COALESCE(SUM(CASE WHEN met.name = 'artist'
                AND (NOT EXISTS (SELECT 1 FROM media_entry ch WHERE ch.parent_id = me.id)
                     OR EXISTS (SELECT 1 FROM media_entry ch WHERE ch.parent_id = me.id
                                AND NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = ch.id))
                     OR EXISTS (SELECT 1 FROM album_artist_credit ac WHERE ac.artist_id = me.id))
                THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN met.name = 'album'
                AND NOT EXISTS (SELECT 1 FROM loose_album la WHERE la.album_id = me.id)
                AND NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = me.id)
                THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN met.name = 'track'
                AND NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = me.parent_id)
                THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN met.name = 'track'
                AND EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = me.parent_id)
                THEN 1 ELSE 0 END), 0)
         FROM media_entry me
         JOIN media_entry_type met ON met.id = me.entry_type_id
         WHERE me.library_id = ?",
    )
    .bind(&library_id)
    .fetch_one(&state.app_db)
    .await
    .map_err(|e| e.to_string())?;
    let (issues,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM music_scan_issue WHERE library_id = ?")
            .bind(&library_id)
            .fetch_one(&state.app_db)
            .await
            .map_err(|e| e.to_string())?;
    Ok(MusicCounts { artists, albums, tracks, sounds, issues })
}

#[derive(Debug, Serialize)]
pub struct LibraryTrackRow {
    pub id: i64,
    pub title: String,
    /// File name (no directories) — the display-only label for untitled
    /// tracks. Never parsed into metadata.
    pub file_name: String,
    pub file_path: String,
    pub runtime_secs: Option<i64>,
    pub artist_name: Option<String>,
    /// Artist entry the track hangs under (via its album/container), when any.
    pub artist_id: Option<i64>,
    /// Album entry — None for loose tracks (their container is hidden).
    pub album_id: Option<i64>,
    pub album_title: Option<String>,
    /// The album's display cover (cached path) — the now-playing bar's art.
    pub cover: Option<String>,
    pub play_count: i64,
    pub loved: Option<String>,
    pub credits: Vec<CreditView>,
    /// Codec badge facts — see TrackView.
    pub codec: Option<String>,
    pub bitrate_kbps: Option<i64>,
    pub bitrate_mode: Option<String>,
    /// Match-state dot (music_mb::track_dot_states).
    pub mb_state: Option<String>,
    /// A SOUND's categories (asked for with `sounds`; empty otherwise): its
    /// own genres, A–Z — or, for a sound with none, the folder it sits in
    /// (`genres_from_folder`). Empty = nothing says what it is.
    pub genres: Vec<String>,
    /// `genres` is where the file sits, not a genre the file or its server
    /// carries.
    pub genres_from_folder: bool,
}

/// Each sound track's category from where it sits (see
/// sound_folder_category), for the ones in `wanted`. A file of a local
/// library sits where its path under the library folder says. A server
/// library's sits where the server says its file is — taken only from
/// Jellyfin (a Subsonic server's paths are often made up from the tags) —
/// and the top folder there is the one all the library's sounds share.
pub(crate) async fn sound_folder_categories(
    pool: &SqlitePool,
    library_id: &str,
    wanted: &[(i64, String)],
) -> Result<HashMap<i64, String>, String> {
    let mut out: HashMap<i64, String> = HashMap::new();
    if !crate::remote::is_remote(pool, library_id).await {
        for (id, rel) in wanted {
            let folders = folders_of(rel);
            let folders: Vec<&str> = folders.iter().map(String::as_str).collect();
            if let Some(category) = sound_folder_category(&folders) {
                out.insert(*id, category);
            }
        }
        return Ok(out);
    }
    let source: Option<String> = sqlx::query_scalar("SELECT source FROM library WHERE id = ?")
        .bind(library_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
    if source.as_deref() != Some(crate::remote::SOURCE_JELLYFIN) {
        return Ok(out);
    }
    // Every sound of the library, not just the ones asked about: the top
    // folder is what ALL of them share.
    let paths: Vec<(i64, String)> = sqlx::query_as(
        "SELECT rt.track_id, rt.path FROM remote_track rt
         JOIN media_entry me ON me.id = rt.track_id
         WHERE me.library_id = ? AND rt.path IS NOT NULL AND rt.path <> ''
           AND EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = me.parent_id)",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let folders: Vec<(i64, Vec<String>)> = paths.into_iter().map(|(id, path)| (id, folders_of(&path))).collect();
    let shared = folders
        .iter()
        .map(|(_, f)| f.as_slice())
        .reduce(|a, b| {
            let same = a.iter().zip(b).take_while(|(x, y)| x == y).count();
            &a[..same]
        })
        .map(<[String]>::len)
        .unwrap_or(0);
    let asked: HashSet<i64> = wanted.iter().map(|(id, _)| *id).collect();
    for (id, f) in &folders {
        if !asked.contains(id) {
            continue;
        }
        let below: Vec<&str> = f[shared..].iter().map(String::as_str).collect();
        if let Some(category) = sound_folder_category(&below) {
            out.insert(*id, category);
        }
    }
    Ok(out)
}

/// Every track in the library — the all-Tracks page. Loose tracks (no album,
/// possibly no artist) appear like any other, with their album/artist columns
/// simply empty.
#[tauri::command]
pub async fn get_music_tracks(
    state: State<'_, AppState>,
    library_id: String,
    // Only tracks living in loose containers — the Albums page's
    // "Loose tracks" section. Omitted/false = every track (the Tracks page).
    loose_only: Option<bool>,
    // true = the sounds (sound-marked containers) instead of music: a
    // Sounds library's page, each row with its categories.
    sounds: Option<bool>,
) -> Result<Vec<LibraryTrackRow>, String> {
    let pool = &state.app_db;

    let bases: Vec<(String,)> = sqlx::query_as(
        "SELECT path FROM library_path WHERE library_id = ? AND kind = 'music' ORDER BY sort_order, id",
    )
    .bind(&library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;

    let pages = ArtistPages::load(pool, &library_id).await?;

    let credit_rows: Vec<(i64, String, Option<i64>)> = sqlx::query_as(
        "SELECT tc.track_id, tc.name, tc.artist_id FROM track_credit tc
         JOIN media_entry me ON me.id = tc.track_id
         WHERE me.library_id = ?
         ORDER BY tc.track_id, tc.position",
    )
    .bind(&library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut credits_by_track: HashMap<i64, Vec<CreditView>> = HashMap::new();
    for (track_id, name, artist_id) in credit_rows {
        credits_by_track
            .entry(track_id)
            .or_default()
            .push(credit_view(name, artist_id, &pages));
    }

    // Album cover art for the now-playing bar, keyed by album folder.
    let covers_map = crate::commands::get_all_cached_covers(pool, &library_id)
        .await
        .map_err(|e| e.to_string())?;

    let loose_clause = if loose_only.unwrap_or(false) {
        "AND EXISTS (SELECT 1 FROM loose_album lo WHERE lo.album_id = me.parent_id)"
    } else {
        ""
    };
    let sound_clause = if sounds.unwrap_or(false) {
        "AND EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = me.parent_id)"
    } else {
        "AND NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = me.parent_id)"
    };
    let rows: Vec<(i64, String, String, Option<i64>, Option<String>, Option<i64>, Option<String>, i64, Option<i64>, i64, Option<String>, Option<String>, Option<String>, Option<String>, Option<i64>, Option<String>)> =
        sqlx::query_as(&format!(
            "SELECT t.id, t.title, t.file_path, t.runtime, tm.artist_name,
                    al.id, al.title, COALESCE((SELECT 1 FROM loose_album la WHERE la.album_id = al.id), 0),
                    COALESCE((SELECT ac0.artist_id FROM album_artist_credit ac0
                              WHERE ac0.album_id = alme.id ORDER BY ac0.position LIMIT 1),
                             alme.parent_id),
                    {PLAY_COUNT_SQL},
                    (SELECT tl.level FROM track_loved tl WHERE tl.track_id = t.id),
                    al.folder_path, al.selected_cover,
                    tm.codec, tm.bitrate_kbps, tm.bitrate_mode
             FROM track t
             JOIN media_entry me ON me.id = t.id
             LEFT JOIN track_meta tm ON tm.track_id = t.id
             LEFT JOIN media_entry alme ON alme.id = me.parent_id
             LEFT JOIN album al ON al.id = alme.id
             WHERE me.library_id = ?
               {sound_clause}
               {loose_clause}
             ORDER BY t.sort_title = '', t.sort_title COLLATE NOCASE, t.file_path COLLATE NOCASE",
        ))
        .bind(&library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;

    // Sounds carry their categories: their own genres, else their folder.
    let mut genres_by_track: HashMap<i64, Vec<String>> = HashMap::new();
    let mut folder_category: HashMap<i64, String> = HashMap::new();
    if sounds.unwrap_or(false) {
        let named: Vec<(i64, String)> = sqlx::query_as(
            "SELECT tg.track_id, g.name FROM track_genre tg
             JOIN genre g ON g.id = tg.genre_id
             JOIN media_entry me ON me.id = tg.track_id
             WHERE me.library_id = ?
             ORDER BY g.name COLLATE NOCASE",
        )
        .bind(&library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
        for (track_id, genre) in named {
            genres_by_track.entry(track_id).or_default().push(genre);
        }
        let bare: Vec<(i64, String)> = rows
            .iter()
            .filter(|r| !genres_by_track.contains_key(&r.0))
            .map(|r| (r.0, r.2.clone()))
            .collect();
        folder_category = sound_folder_categories(pool, &library_id, &bare).await?;
    }

    let single_base = if bases.len() == 1 { Some(bases[0].0.clone()) } else { None };
    let track_dots = crate::music_mb::track_dot_states(pool, &library_id).await?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, title, rel, runtime, artist_name, album_id, album_title, is_loose, album_parent, play_count, loved, album_folder, album_selected_cover, codec, bitrate_kbps, bitrate_mode) in rows {
        let file_name = Path::new(&rel)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| rel.clone());
        let abs = match &single_base {
            Some(b) => Path::new(b).join(&rel).to_string_lossy().to_string(),
            None => resolve_music_path(pool, &library_id, &rel).await?,
        };
        let loose = is_loose != 0;
        // Album display cover: the selected one when it's still cached, else
        // the first cached cover for the album's folder. Loose tracks have none.
        let cover = if loose {
            None
        } else {
            album_folder.and_then(|folder| {
                let covers = covers_map.get(&folder)?;
                match album_selected_cover {
                    Some(sel) if covers.contains(&sel) => Some(sel),
                    _ => covers.first().cloned(),
                }
            })
        };
        let (genres, genres_from_folder) = match genres_by_track.remove(&id) {
            Some(own) => (own, false),
            None => match folder_category.remove(&id) {
                Some(folder) => (vec![folder], true),
                None => (Vec::new(), false),
            },
        };
        out.push(LibraryTrackRow {
            id,
            title,
            file_name,
            file_path: abs,
            runtime_secs: runtime,
            artist_name: canonical_artist_name(artist_name.filter(|s| !s.is_empty()), &pages),
            artist_id: album_parent,
            album_id: if loose { None } else { album_id },
            album_title: if loose { None } else { album_title },
            cover,
            play_count,
            loved,
            credits: credits_by_track.remove(&id).unwrap_or_default(),
            codec,
            bitrate_kbps,
            bitrate_mode,
            mb_state: track_dots.get(&id).map(|s| s.to_string()),
            genres,
            genres_from_folder,
        });
    }
    Ok(out)
}

/// Everything the frontend queue needs to play one track outside its album
/// page — playlists first. Ordered to match the requested ids.
#[derive(Debug, Serialize)]
pub struct TrackQueueItem {
    pub track_id: i64,
    pub title: String,
    pub artist_name: Option<String>,
    /// Main credit's artist entry, falling back to the album's artist.
    pub artist_id: Option<i64>,
    pub artists: Vec<CreditView>,
    /// None for loose tracks (their container is hidden).
    pub album_id: Option<i64>,
    pub album_title: Option<String>,
    /// The album's display cover (cached path) — the now-playing bar's art.
    pub cover: Option<String>,
    pub file_path: String,
    pub duration_secs: Option<i64>,
    pub loved: Option<String>,
    /// Codec badge facts — see TrackView.
    pub codec: Option<String>,
    pub bitrate_kbps: Option<i64>,
    pub bitrate_mode: Option<String>,
}

/// Resolve a list of track entry ids (one playlist's worth) into playable
/// queue items. Unknown ids are skipped; order follows the input.
#[tauri::command]
pub async fn get_track_queue_items(
    state: State<'_, AppState>,
    track_ids: Vec<i64>,
) -> Result<Vec<TrackQueueItem>, String> {
    let pool = &state.app_db;
    let mut out = Vec::with_capacity(track_ids.len());
    let mut maps: Option<(String, ArtistPages, HashMap<String, Vec<String>>)> = None;
    for id in track_ids {
        let row: Option<(String, String, Option<i64>, Option<String>, String, Option<String>, Option<i64>, Option<i64>, i64, Option<String>, Option<String>, Option<String>, Option<String>, Option<i64>, Option<String>)> =
            sqlx::query_as(
                "SELECT t.title, t.file_path, t.runtime, tm.artist_name, me.library_id,
                        al.title, al.id,
                        COALESCE((SELECT ac0.artist_id FROM album_artist_credit ac0
                                  WHERE ac0.album_id = alme.id ORDER BY ac0.position LIMIT 1),
                                 alme.parent_id),
                        COALESCE((SELECT 1 FROM loose_album la WHERE la.album_id = al.id), 0),
                        (SELECT tl.level FROM track_loved tl WHERE tl.track_id = t.id),
                        al.folder_path, al.selected_cover,
                        tm.codec, tm.bitrate_kbps, tm.bitrate_mode
                 FROM track t
                 JOIN media_entry me ON me.id = t.id
                 LEFT JOIN track_meta tm ON tm.track_id = t.id
                 LEFT JOIN media_entry alme ON alme.id = me.parent_id
                 LEFT JOIN album al ON al.id = alme.id
                 WHERE t.id = ?",
            )
            .bind(id)
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?;
        let Some((title, rel, runtime, artist_name, library_id, album_title, album_id, album_artist_id, is_loose, loved, album_folder, album_selected_cover, codec, bitrate_kbps, bitrate_mode)) = row else {
            continue;
        };
        // Playlists are single-library, so the maps resolve once in practice.
        if maps.as_ref().map(|(lib, _, _)| lib != &library_id).unwrap_or(true) {
            let pages = ArtistPages::load(pool, &library_id).await?;
            let covers = crate::commands::get_all_cached_covers(pool, &library_id)
                .await
                .map_err(|e| e.to_string())?;
            maps = Some((library_id.clone(), pages, covers));
        }
        let (_, pages, covers_map) = maps.as_ref().unwrap();
        let credit_names: Vec<(String, Option<i64>)> = sqlx::query_as(
            "SELECT name, artist_id FROM track_credit WHERE track_id = ? ORDER BY position",
        )
        .bind(id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
        let artists: Vec<CreditView> = credit_names
            .into_iter()
            .map(|(name, aid)| credit_view(name, aid, pages))
            .collect();
        let loose = is_loose != 0;
        // Bar art shows the PRESSING being played: the track's own release —
        // its pick first, then art attributed to its folder by the pooled-name
        // prefix, then the album-level fallback (selected = default release's
        // pick by construction).
        let release_row: Option<(String, Option<String>, i64)> = sqlx::query_as(
            "SELECT ar.folder_path,
                    (SELECT p.cover FROM album_release_pref p
                     WHERE p.album_id = ar.album_id
                       AND p.folder_path = ar.folder_path COLLATE NOCASE
                       AND p.cover IS NOT NULL AND p.cover <> ''),
                    ar.is_default
             FROM track_release tr JOIN album_release ar ON ar.id = tr.release_id
             WHERE tr.track_id = ?",
        )
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
        // Strictly the PRESSING's art — releases don't pool. Default release:
        // its pick or the shared map (which get_all_cached_covers already
        // trims to default-release art). Non-default: its pick or its
        // "{leaf}_"-prefixed slice of the album cache — queried raw here
        // because the shared map strips those on purpose. No art → no cover.
        let cover = if loose {
            None
        } else if let Some((_, Some(pref), _)) = &release_row {
            Some(pref.clone())
        } else if let (Some(folder), Some((rfolder, None, 0))) = (&album_folder, &release_row) {
            let leaf = rfolder
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or(rfolder)
                .to_lowercase();
            sqlx::query_scalar::<_, String>(
                "SELECT cached_path FROM cached_images
                 WHERE library_id = ? AND entry_folder_path = ? AND image_type = 'cover'
                   AND LOWER(source_filename) LIKE ? ESCAPE '^'
                 ORDER BY source_filename LIMIT 1",
            )
            .bind(&library_id)
            .bind(folder)
            .bind(format!(
                "{}^_%",
                leaf.replace('^', "^^").replace('%', "^%").replace('_', "^_")
            ))
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?
        } else {
            album_folder.and_then(|folder| {
                let covers = covers_map.get(&folder)?;
                match album_selected_cover {
                    Some(sel) if covers.contains(&sel) => Some(sel),
                    _ => covers.first().cloned(),
                }
            })
        };
        out.push(TrackQueueItem {
            track_id: id,
            title,
            artist_name: canonical_artist_name(artist_name, pages),
            artist_id: artists.iter().find_map(|c| c.artist_id).or(album_artist_id),
            artists,
            album_id: if loose { None } else { album_id },
            album_title: if loose { None } else { album_title },
            cover,
            file_path: resolve_music_path(pool, &library_id, &rel).await?,
            duration_secs: runtime,
            loved,
            codec,
            bitrate_kbps,
            bitrate_mode,
        });
    }
    Ok(out)
}

#[derive(Debug, Serialize)]
pub struct ReleaseCovers {
    /// The concrete release resolved (callers may ask for the default).
    pub release_id: i64,
    pub covers: Vec<crate::commands::CoverInfo>,
    pub selected: Option<String>,
    /// The album is matched to a MusicBrainz release group — the Cover Art
    /// Archive browser has something to browse. (The dialog disables its
    /// launch button otherwise, instead of opening and bouncing.)
    pub mb_matched: bool,
    /// This release is pinned to a MusicBrainz release too: the browser
    /// then shows the release's scan set as well as the group cover, and
    /// declares its taller frame from the start.
    pub mb_release_matched: bool,
}

/// The covers dialog's view of ONE release: strictly its own slice of the
/// album's pooled art, by the same filename-prefix attribution
/// get_album_detail uses (its folder + its tracks' folders own "{leaf}_"
/// names; bare names belong to the default release). None → default release.
#[tauri::command]
pub async fn get_release_covers(
    state: State<'_, AppState>,
    album_id: i64,
    release_id: Option<i64>,
) -> Result<ReleaseCovers, String> {
    release_covers(&state.app_db, album_id, release_id).await
}

/// The command's body, for callers inside the app too (add_cover reads the
/// shown cover before adding, to pin it).
pub(crate) async fn release_covers(
    pool: &SqlitePool,
    album_id: i64,
    release_id: Option<i64>,
) -> Result<ReleaseCovers, String> {
    let (library_id, album_folder): (String, String) = sqlx::query_as(
        "SELECT me.library_id, al.folder_path FROM album al
         JOIN media_entry me ON me.id = al.id WHERE al.id = ?",
    )
    .bind(album_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?
    .ok_or("Album not found")?;

    let release_rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT id, folder_path, is_default FROM album_release WHERE album_id = ?",
    )
    .bind(album_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let (rid, rfolder, is_default) = release_rows
        .iter()
        .find(|(id, _, d)| match release_id {
            Some(want) => *id == want,
            None => *d != 0,
        })
        .or(release_rows.first())
        .cloned()
        .ok_or("Release not found")?;

    let leaf = |p: &str| p.rsplit(['\\', '/']).next().unwrap_or(p).to_lowercase();
    let mut my_leaves: std::collections::HashSet<String> = std::collections::HashSet::new();
    my_leaves.insert(leaf(&rfolder));
    let mut all_leaves: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (orid, ofolder, _) in &release_rows {
        all_leaves.insert(leaf(ofolder));
        let track_rels: Vec<(String,)> = sqlx::query_as(
            "SELECT t.file_path FROM track t
             JOIN track_release tr ON tr.track_id = t.id WHERE tr.release_id = ?",
        )
        .bind(orid)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
        for (rel,) in track_rels {
            if let Some((parent, _)) = rel.rsplit_once(['\\', '/']) {
                let l = leaf(parent);
                if *orid == rid {
                    my_leaves.insert(l.clone());
                }
                all_leaves.insert(l);
            }
        }
    }
    let owns = |leaves: &std::collections::HashSet<String>, name_lower: &str| {
        leaves.iter().any(|l| {
            name_lower.len() > l.len() + 1
                && name_lower.starts_with(l.as_str())
                && name_lower.as_bytes()[l.len()] == b'_'
        })
    };

    let cover_rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT source_filename, cached_path, origin FROM cached_images
         WHERE library_id = ? AND entry_folder_path = ? AND image_type = 'cover'
         ORDER BY source_filename",
    )
    .bind(&library_id)
    .bind(&album_folder)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let covers: Vec<crate::commands::CoverInfo> = cover_rows
        .into_iter()
        .filter(|(name, _, _)| {
            let lower = name.to_lowercase();
            owns(&my_leaves, &lower) || (is_default != 0 && !owns(&all_leaves, &lower))
        })
        .map(|(_, path, origin)| crate::commands::CoverInfo { path, origin })
        .collect();

    let selected: Option<String> = sqlx::query_scalar(
        "SELECT cover FROM album_release_pref
         WHERE album_id = ? AND folder_path = ? COLLATE NOCASE
           AND cover IS NOT NULL AND cover <> ''",
    )
    .bind(album_id)
    .bind(&rfolder)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    let selected = selected.filter(|s| covers.iter().any(|c| &c.path == s));
    let mb_matched: Option<(String,)> = sqlx::query_as(
        "SELECT value FROM field_override
         WHERE entity_id = ? AND field = 'mb_release_group_id' AND value <> ''
         LIMIT 1",
    )
    .bind(album_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mb_release_matched = crate::music_mb::release_match_of(pool, album_id, &rfolder)
        .await?
        .map(|(v, _)| !v.is_empty())
        .unwrap_or(false);
    Ok(ReleaseCovers {
        release_id: rid,
        covers,
        selected,
        mb_matched: mb_matched.is_some(),
        mb_release_matched,
    })
}

/// "Remove from Recently listened to": hides the track's plays up to now from
/// recency surfaces (the play log itself is untouched — stats keep
/// everything). A newer play resurfaces it.
#[tauri::command]
pub async fn dismiss_recent_listen(
    state: State<'_, AppState>,
    track_id: i64,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO music_listen_dismiss (track_id, dismissed_at) VALUES (?, datetime('now'))
         ON CONFLICT(track_id) DO UPDATE SET dismissed_at = datetime('now')",
    )
    .bind(track_id)
    .execute(&state.app_db)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Set a track's heart: 'liked' | 'loved' | None (clear). Idempotent; a level
/// change keeps the original loved_at (the first-hearted moment).
///
/// A server library's track has ONE level: its heart is the account's
/// favourite (Jellyfin) or star (Subsonic) on the server, told to the
/// server FIRST — if the server doesn't take it, nothing changes here
/// either. Returns the level now stored, which for such a track is
/// 'liked' whatever was asked for.
#[tauri::command]
pub async fn set_track_loved(
    state: State<'_, AppState>,
    track_id: i64,
    level: Option<String>,
) -> Result<Option<String>, String> {
    let pool = &state.app_db;
    if !matches!(level.as_deref(), None | Some("liked" | "loved")) {
        return Err(format!("Invalid heart level: {}", level.unwrap_or_default()));
    }
    let on_server = crate::remote::set_track_heart(pool, track_id, level.is_some()).await?;
    let level = if on_server { level.map(|_| "liked".to_string()) } else { level };
    match level.as_deref() {
        Some(l) => {
            sqlx::query(
                "INSERT INTO track_loved (track_id, level) VALUES (?, ?)
                 ON CONFLICT(track_id) DO UPDATE SET level = excluded.level",
            )
            .bind(track_id)
            .bind(l)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        }
        None => {
            sqlx::query("DELETE FROM track_loved WHERE track_id = ?")
                .bind(track_id)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(level)
}

/// Loved-track count per artist (track → parent album/container → parent
/// artist). Sound-marked containers are excluded, matching every other
/// artists-grid aggregate. Backs the Artists page "Most loved" sort — both the
/// backend order on fresh loads and the frontend's instant local re-sort.
pub(crate) async fn artist_loved_counts(
    pool: &SqlitePool,
    library_id: &str,
) -> Result<Vec<(i64, i64, i64)>, String> {
    // Rows are (artist_id, liked_count, loved_count) — two tiers since
    // migration 34. An album has ARTISTS, not one main artist. A loved track counts for
    // everyone credited on the ALBUM it belongs to — What a Time to Be Alive
    // is Drake's and Future's, so its ten loved tracks are ten for each of
    // them; Sneakin' credits Drake and 21 Savage, so both get it.
    //
    // TRACK credits deliberately don't count here. A guest on one song of
    // someone else's album hasn't got a loved album track — the album is not
    // theirs. The exception is a loose track, which has no real album, so its
    // own credits are the only thing that can attribute it.
    //
    // Credit rows carry stamped artist_ids (every album has rows, solo
    // included), so this reads them directly — no name resolution, no
    // parent_id fallback.
    //
    // The final UNION rolls a PERSONA's loves up to the human behind it (an
    // alter ego's loves are the same person's), while the persona keeps its
    // own tally. UNION not SUM: a track credited to both identities is one
    // love, not two.
    //
    // NB: this string uses `\` line continuations, which strip the newlines —
    // so a `--` comment inside the SQL would swallow everything after it.
    // Explanations live out here for that reason.
    sqlx::query_as(
        "WITH loved AS ( \
             SELECT tl.track_id, tl.level, ar.album_id, \
                    EXISTS(SELECT 1 FROM loose_album la WHERE la.album_id = ar.album_id) AS loose \
             FROM track_loved tl \
             JOIN media_entry tme ON tme.id = tl.track_id AND tme.library_id = ? \
             JOIN track_release tr ON tr.track_id = tl.track_id \
             JOIN album_release ar ON ar.id = tr.release_id \
             WHERE NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = ar.album_id) \
         ), attributed AS ( \
             SELECT aac.artist_id AS artist_id, l.track_id, l.level \
             FROM loved l \
             JOIN album_artist_credit aac ON aac.album_id = l.album_id \
             WHERE NOT l.loose AND aac.artist_id IS NOT NULL \
             UNION \
             SELECT tc.artist_id, l.track_id, l.level \
             FROM loved l \
             JOIN track_credit tc ON tc.track_id = l.track_id \
             WHERE l.loose AND tc.artist_id IS NOT NULL \
         ) \
         SELECT artist_id, \
                COALESCE(SUM(level = 'liked'), 0), \
                COALESCE(SUM(level = 'loved'), 0) \
         FROM ( \
             SELECT artist_id, track_id, level FROM attributed \
             UNION \
             SELECT p.parent_id, a.track_id, a.level FROM attributed a \
             JOIN artist_persona p ON p.persona_id = a.artist_id \
         ) GROUP BY artist_id",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

/// Heart snapshot for one track ('liked' | 'loved' | None) — the now-playing
/// bar's indicator (queue items don't carry heart state; toggles stay live
/// via the frontend override store on top of this).
#[tauri::command]
pub async fn get_track_loved(
    state: State<'_, AppState>,
    track_id: i64,
) -> Result<Option<String>, String> {
    sqlx::query_as::<_, (String,)>("SELECT level FROM track_loved WHERE track_id = ?")
        .bind(track_id)
        .fetch_optional(&state.app_db)
        .await
        .map(|r| r.map(|(l,)| l))
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn get_artist_loved_counts(
    state: State<'_, AppState>,
    library_id: String,
) -> Result<Vec<(i64, i64, i64)>, String> {
    artist_loved_counts(&state.app_db, &library_id).await
}

#[derive(Debug, Serialize)]
pub struct TagFallbackRow {
    pub track_id: i64,
    pub file_path: String,
    /// Which fields fell back at import ("title", "artist", "album",
    /// "track number") — informational, shown in the metadata center.
    pub missing: Vec<String>,
}

/// Tracks imported with incomplete tags — the metadata center's
/// "incomplete tags" category. Purely informational; the files play fine.
#[tauri::command]
pub async fn get_music_tag_fallbacks(
    state: State<'_, AppState>,
    library_id: String,
) -> Result<Vec<TagFallbackRow>, String> {
    let rows: Vec<(i64, String, String, Option<i64>, i64, Option<String>)> = sqlx::query_as(
        "SELECT t.id, t.title, t.file_path, t.track_number,
                COALESCE((SELECT 1 FROM loose_album la WHERE la.album_id = me.parent_id), 0),
                tm.artist_name
         FROM track t
         JOIN media_entry me ON me.id = t.id
         LEFT JOIN track_meta tm ON tm.track_id = t.id
         WHERE me.library_id = ?
           AND NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = me.parent_id)
         ORDER BY t.file_path COLLATE NOCASE",
    )
    .bind(&library_id)
    .fetch_all(&state.app_db)
    .await
    .map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    for (id, title, file_path, track_number, is_loose, artist_name) in rows {
        let mut missing = Vec::new();
        if title.is_empty() {
            missing.push("title".to_string());
        }
        if artist_name.as_deref().unwrap_or("").is_empty() {
            missing.push("artist".to_string());
        }
        if is_loose != 0 {
            missing.push("album".to_string());
        }
        if track_number.is_none() {
            missing.push("track number".to_string());
        }
        if !missing.is_empty() {
            out.push(TagFallbackRow { track_id: id, file_path, missing });
        }
    }
    Ok(out)
}

#[derive(Debug, Serialize)]
pub struct MusicScanIssue {
    pub file_path: String,
    pub reason: String,
}

#[tauri::command]
pub async fn get_music_scan_issues(
    state: State<'_, AppState>,
    library_id: String,
) -> Result<Vec<MusicScanIssue>, String> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT file_path, reason FROM music_scan_issue
         WHERE library_id = ? AND is_sound = 0
         ORDER BY file_path",
    )
    .bind(&library_id)
    .fetch_all(&state.app_db)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(file_path, reason)| MusicScanIssue { file_path, reason })
        .collect())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One scanned file for the grouping tests: (track, walk folder, abs
    /// folder), as scan_base hands them to assemble_albums.
    fn fake_file(
        folder: &str,
        album_tag: &str,
        rg_mbid: Option<&str>,
        date: &str,
    ) -> (ScannedTrack, String, PathBuf) {
        let track = ScannedTrack {
            rel: format!("Artist\\{folder}\\01 Song.flac"),
            abs: PathBuf::from(format!(r"X:\m\Artist\{folder}\01 Song.flac")),
            title: "Song".to_string(),
            album_artist: "Artist".to_string(),
            album: album_tag.to_string(),
            track_number: Some(1),
            disc_number: 1,
            date: Some(date.to_string()),
            duration_secs: 180,
            codec: "flac".to_string(),
            mb_release_group_id: rg_mbid.map(|s| s.to_string()),
            ..Default::default()
        };
        (track, format!("Artist\\{folder}"), PathBuf::from(format!(r"X:\m\Artist\{folder}")))
    }

    #[test]
    fn a_sound_with_no_genre_is_filed_by_its_folder() {
        let category = |path: &str| {
            let folders = folders_of(path);
            let folders: Vec<&str> = folders.iter().map(String::as_str).collect();
            sound_folder_category(&folders)
        };
        assert_eq!(category("rain/heavy.mp3").as_deref(), Some("rain"));
        assert_eq!(category("nature\\rain\\heavy.mp3").as_deref(), Some("rain"), "the folder it is in, not the top one");
        assert_eq!(category("heavy.mp3"), None, "the library's own folder says nothing");
        assert_eq!(category("misc/heavy.mp3"), None);
        assert_eq!(category("_Misc/odd ones/heavy.mp3"), None, "anywhere under misc");
    }

    #[test]
    fn a_sound_keeps_no_creator_and_a_song_keeps_its_own() {
        let track = |sound: bool| ScannedTrack {
            title: "Thunder".to_string(),
            artist: Some("Somebody".to_string()),
            credits: vec!["Somebody".to_string()],
            sound,
            ..Default::default()
        };
        let mut tracks = vec![track(true), track(false)];
        drop_sound_creators(&mut tracks);
        assert_eq!(tracks[0].artist, None);
        assert!(tracks[0].credits.is_empty());
        assert_eq!(tracks[1].artist.as_deref(), Some("Somebody"));
        assert_eq!(tracks[1].credits, vec!["Somebody".to_string()]);
    }

    #[test]
    fn siblings_with_matching_rg_mbid_merge() {
        let out = assemble_albums(
            vec![
                fake_file("Kid A (2021 Remaster)", "Kid A (2021 Remaster)", Some("rg-1"), "2021"),
                fake_file("Kid A", "Kid A", Some("rg-1"), "2000"),
                fake_file("Amnesiac", "Amnesiac", Some("rg-2"), "2001"),
            ],
            Path::new(r"X:\m"),
            &HashSet::new(),
        );
        assert_eq!(out.albums.len(), 2);
        let kid_a = out
            .albums
            .iter()
            .find(|a| a.releases.len() == 2)
            .expect("Kid A siblings should merge into one album");
        // Earliest edition is the default, names the album, comes first.
        assert_eq!(kid_a.default_release, 0);
        assert_eq!(album_title_of(kid_a), "Kid A");
        assert!(kid_a.folder_rel.ends_with("Kid A"));
        assert_eq!(kid_a.key, "rg:rg-1");
        assert_eq!(kid_a.releases[0].label, None);
        assert_eq!(kid_a.releases[1].label.as_deref(), Some("2"));
    }

    #[test]
    fn no_mbid_means_no_merging() {
        // The Weezer case: parenthetical suffixes that are NOT editions. Title
        // heuristics would fuse these; MBID-only grouping must not.
        let out = assemble_albums(
            vec![
                fake_file("Weezer (Blue Album)", "Weezer (Blue Album)", None, "1994"),
                fake_file("Weezer (Green Album)", "Weezer (Green Album)", None, "2001"),
            ],
            Path::new(r"X:\m"),
            &HashSet::new(),
        );
        assert_eq!(out.albums.len(), 2);
        assert!(out.albums.iter().all(|a| a.releases.len() == 1));
        assert!(out.albums.iter().all(|a| a.key.starts_with("key:")));
    }

    /// Same tags, different MusicBrainz groups (the So Far Gone shape:
    /// the EP and the mixtape share a title) stay two albums; the unmatched
    /// third folder with those tags joins the FIRST matched one.
    #[test]
    fn same_tags_different_groups_stay_apart() {
        let out = assemble_albums(
            vec![
                fake_file("So Far Gone", "So Far Gone", Some("rg-mixtape"), "2009"),
                fake_file("So Far Gone EP", "So Far Gone", Some("rg-ep"), "2009"),
                fake_file("So Far Gone (reissue)", "So Far Gone", None, "2019"),
            ],
            Path::new(r"X:\m"),
            &HashSet::new(),
        );
        // Three albums: the unmatched reissue no longer joins the first
        // matched one on its tags alone (2026-10-19) — it's a shape hint.
        assert_eq!(out.albums.len(), 3, "two groups and the unmatched folder, three albums");
        let mixtape = out.albums.iter().find(|a| a.key == "rg:rg-mixtape").expect("mixtape");
        assert_eq!(mixtape.releases.len(), 1);
        let reissue = out.albums.iter().find(|a| a.key.starts_with("key:")).expect("reissue");
        assert_eq!(reissue.releases.len(), 1);
    }

    /// The tag layer's app-only fields: an identity token sets a release
    /// apart from its same-tag sibling, and a release_key pours a folder's
    /// tracks into another folder's release.
    #[test]
    fn identity_and_release_keys_group() {
        let mut apart = fake_file("Kid A [MFSL]", "Kid A", None, "2021");
        apart.0.identity_key = Some("tok-1".to_string());
        let mut poured = fake_file("Kid A Bonus", "Kid A", None, "2000");
        poured.0.release_key = Some("Artist\\Kid A".to_string());
        poured.0.disc_number = 2;
        let out = assemble_albums(
            vec![fake_file("Kid A", "Kid A", None, "2000"), apart, poured],
            Path::new(r"X:\m"),
            &HashSet::new(),
        );
        assert_eq!(out.albums.len(), 2);
        let main = out.albums.iter().find(|a| a.key.starts_with("key:")).expect("main album");
        assert_eq!(main.releases.len(), 1, "the poured folder is no release of its own");
        assert_eq!(main.releases[0].tracks.len(), 2, "both files sit in one track list");
        assert_eq!(release_disc_count(&main.releases[0]), 2);
        let set_apart = out.albums.iter().find(|a| a.key == "id:tok-1").expect("token album");
        assert_eq!(set_apart.releases.len(), 1);
    }

    /// A merge pours tracks whose ALBUM TAG differs from the keeper's (a
    /// box ripped per disc, each disc tagged as its own album): they join
    /// the keeper's release all the same — one album, one release — by the
    /// identity token every track of the combine carries.
    #[test]
    fn poured_tracks_with_other_album_tags_join_the_keepers_release() {
        let mut keeper = fake_file("Box\\06. Episode VI", "Return of the Jedi", None, "1983");
        keeper.0.identity_key = Some("tok-box".to_string());
        // fake_file files everything under "Artist\…" — the key names that
        // full relative folder, as the combine writes it.
        let mut poured_a = fake_file("Box\\01. Episode I", "The Phantom Menace", None, "1999");
        poured_a.0.identity_key = Some("tok-box".to_string());
        poured_a.0.release_key = Some("Artist\\Box\\06. Episode VI".to_string());
        poured_a.0.disc_number = 1;
        let mut poured_b = fake_file("Box\\02. Episode II", "Attack of the Clones", None, "2002");
        poured_b.0.identity_key = Some("tok-box".to_string());
        poured_b.0.release_key = Some("Artist\\Box\\06. Episode VI".to_string());
        poured_b.0.disc_number = 2;
        let out = assemble_albums(vec![keeper, poured_a, poured_b], Path::new(r"X:\m"), &HashSet::new());
        assert_eq!(out.albums.len(), 1, "one album");
        let album = &out.albums[0];
        assert_eq!(album.key, "id:tok-box");
        assert_eq!(album.releases.len(), 1, "one release, not one per album tag");
        assert_eq!(album.releases[0].tracks.len(), 3);
        assert_eq!(album.releases[0].folder_rel, "Artist\\Box\\06. Episode VI");
    }

    #[test]
    fn majority_album_tag_first_disc_alone_decides() {
        // Death Magnetic shape: disc 1 = 10× "Death Magnetic", disc 2 = 11×
        // "Demo Magnetic". The bonus disc holds MORE tracks — and still
        // doesn't get a vote: the first disc alone names the release.
        let mut tracks = Vec::new();
        for n in 1..=10 {
            let mut t = fixture_track(&format!("A\\B\\1-{n:02}.flac"), "S", &["M"], n);
            t.album = "Death Magnetic".to_string();
            t.disc_number = 1;
            tracks.push(t);
        }
        for n in 1..=11 {
            let mut t = fixture_track(&format!("A\\B\\2-{n:02}.flac"), "S", &["M"], n);
            t.album = "Demo Magnetic".to_string();
            t.disc_number = 2;
            tracks.push(t);
        }
        assert_eq!(majority_album_tag(&tracks).as_deref(), Some("Death Magnetic"));

        // A tie WITHIN the first disc goes to track order, deterministically.
        let mut a = fixture_track("A\\C\\01.flac", "S", &["M"], 1);
        a.album = "First".to_string();
        let mut b = fixture_track("A\\C\\02.flac", "S", &["M"], 2);
        b.album = "Second".to_string();
        assert_eq!(majority_album_tag(&[a, b]).as_deref(), Some("First"));
    }

    fn fixture_track(rel: &str, title: &str, credits: &[&str], track_number: i64) -> ScannedTrack {
        let mut t = ScannedTrack {
            rel: rel.to_string(),
            abs: PathBuf::from(format!(r"X:\m\{rel}")),
            title: title.to_string(),
            artist: Some(credits.first().copied().unwrap_or("A").to_string()),
            album_artist: credits.first().copied().unwrap_or("A").to_string(),
            album: "A1".to_string(),
            track_number: Some(track_number),
            disc_number: 1,
            date: Some("2020".to_string()),
            duration_secs: 180,
            codec: "flac".to_string(),
            credits: credits.iter().map(|c| c.to_string()).collect(),
            ..Default::default()
        };
        // What a real read records: the file's values, before any layer.
        t.tag_tier = tag_fields::snapshot(&t);
        t
    }

    fn fixture_album(tracks: Vec<ScannedTrack>) -> ScannedAlbum {
        let mut album = ScannedAlbum {
            folder_rel: "Feature Test\\A1".to_string(),
            folder_abs: PathBuf::from(r"X:\m\Feature Test\A1"),
            releases: vec![ScannedRelease {
                label: None,
                folder_rel: "Feature Test\\A1".to_string(),
                folder_abs: PathBuf::from(r"X:\m\Feature Test\A1"),
                tracks,
                cue_pre_emphasis: false,
            }],
            default_release: 0,
            key: String::new(),
            cover_files: None,
        };
        album.key = format!("key:{}", album_key(&album_artist_of(&album), &album_title_of(&album)));
        album
    }

    /// A merge changes the album's DERIVED title (the first disc's majority
    /// tag) with no file changing. That is not a retag: the title the
    /// combine wrote — and anything else above the tag tier — survives the
    /// rescan (2026-10-20: five combine-written titles were lost this way).
    /// A real retag, a file whose stamp moved, still invalidates.
    #[tokio::test]
    async fn a_derived_title_moved_by_membership_keeps_the_edit_above_it() {
        let dir = std::env::temp_dir().join(format!("wr-music-merge-title-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::db::create_app_pool(&dir.join("t.db")).await.unwrap();
        sqlx::query("INSERT INTO library (id, name, format) VALUES ('lib1', 'L', 'music')")
            .execute(&pool)
            .await
            .unwrap();
        let stamp = |t: &mut ScannedTrack, mtime: i64| {
            t.content_size = Some(1000);
            t.content_mtime = Some(mtime);
            t.tag_tier = tag_fields::snapshot(t);
        };
        async fn user_title(pool: &SqlitePool, id: i64) -> Option<String> {
            sqlx::query_as::<_, (String,)>(
                "SELECT value FROM field_override WHERE entity_id = ? AND field = 'title' AND tier = 'user'",
            )
            .bind(id)
            .fetch_optional(pool)
            .await
            .unwrap()
            .map(|(v,)| v)
        }

        // Two albums as the files were tagged, in one folder: disc 2's rip
        // titled "(Disc 2)" (the keeper), disc 1's titled "(Disc 1)".
        let mut d2 = fixture_track("Feature Test\\A1\\2-01.flac", "Two", &["Feature Test"], 1);
        d2.album = "X (Disc 2)".to_string();
        d2.disc_number = 2;
        stamp(&mut d2, 10);
        let mut d1 = fixture_track("Feature Test\\A1\\1-01.flac", "One", &["Feature Test"], 1);
        d1.album = "X (Disc 1)".to_string();
        stamp(&mut d1, 10);
        let keeper = insert_album(&pool, "lib1", &dir, &fixture_album(vec![d2.clone()]), 0).await.unwrap();
        let other = insert_album(&pool, "lib1", &dir, &fixture_album(vec![d1.clone()]), 1).await.unwrap();
        let (keeper_track,): (i64,) = sqlx::query_as("SELECT id FROM media_entry WHERE parent_id = ?")
            .bind(keeper)
            .fetch_one(&pool)
            .await
            .unwrap();
        let (other_track,): (i64,) = sqlx::query_as("SELECT id FROM media_entry WHERE parent_id = ?")
            .bind(other)
            .fetch_one(&pool)
            .await
            .unwrap();
        // The title the combine writes on the keeper.
        sqlx::query("INSERT INTO field_override (entity_id, field, tier, value) VALUES (?, 'title', 'user', 'X')")
            .bind(keeper)
            .execute(&pool)
            .await
            .unwrap();

        // The merge's rescan: both files on the keeper, disc 1 first, so the
        // derived title flips from "X (Disc 2)" to "X (Disc 1)".
        let existing_both = || -> HashMap<String, i64> {
            vec![
                ("Feature Test\\A1\\1-01.flac".to_string(), other_track),
                ("Feature Test\\A1\\2-01.flac".to_string(), keeper_track),
            ]
            .into_iter()
            .collect()
        };
        let merged = fixture_album(vec![d1.clone(), d2.clone()]);
        let snapshots = load_track_snapshots(&pool, "lib1").await.unwrap();
        let mut existing = existing_both();
        reconcile_album(&pool, "lib1", &dir, keeper, &merged, &mut existing, &snapshots).await.unwrap();
        assert_eq!(user_title(&pool, keeper).await.as_deref(), Some("X"), "a membership move is not a retag");
        let (tag_title,): (String,) = sqlx::query_as(
            "SELECT value FROM field_override WHERE entity_id = ? AND field = 'title' AND tier = 'tag'",
        )
        .bind(keeper)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(tag_title, "X (Disc 1)", "the derivation is still stored");

        // A real retag: disc 1's file changed on disk and now says "Y (Disc 1)".
        let mut d1b = d1.clone();
        d1b.album = "Y (Disc 1)".to_string();
        stamp(&mut d1b, 11);
        let retagged = fixture_album(vec![d1b, d2.clone()]);
        let snapshots = load_track_snapshots(&pool, "lib1").await.unwrap();
        let mut existing = existing_both();
        reconcile_album(&pool, "lib1", &dir, keeper, &retagged, &mut existing, &snapshots).await.unwrap();
        assert!(user_title(&pool, keeper).await.is_none(), "a file retag still moves the base");
    }

    /// A folder rename between scans: the hash-as-hint migration must keep
    /// the track's entry id AND carry the folder-keyed state — release pin,
    /// label pref, the album row itself — onto the new folder, against a
    /// REAL sqlite database.
    #[tokio::test]
    async fn folder_rename_migrates_identity_and_folder_keyed_state() {
        let dir = std::env::temp_dir().join(format!("wr-music-mv-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::db::create_app_pool(&dir.join("t.db")).await.unwrap();
        sqlx::query("INSERT INTO library (id, name, format) VALUES ('lib1', 'L', 'music')")
            .execute(&pool)
            .await
            .unwrap();

        // v1 on disk at "Feature Test\A1".
        let mut t1 = fixture_track("Feature Test\\A1\\01.flac", "Song", &["Feature Test"], 1);
        t1.audio_hash = Some("a:rename-me".to_string());
        let v1 = fixture_album(vec![t1]);
        let album_id = insert_album(&pool, "lib1", &dir, &v1, 0).await.unwrap();
        let (track_id_v1,): (i64,) =
            sqlx::query_as("SELECT id FROM media_entry WHERE parent_id = ?")
                .bind(album_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        // Folder-keyed state on the old folder: a pinned release + a label pref.
        sqlx::query(
            "INSERT INTO release_match (album_id, folder_path, mb_release_id, tier)
             VALUES (?, 'Feature Test\\A1', 'mbid-1', 'user')",
        )
        .bind(album_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO album_release_pref (album_id, folder_path, label, is_default)
             VALUES (?, 'Feature Test\\A1', 'My Label', 1)",
        )
        .bind(album_id)
        .execute(&pool)
        .await
        .unwrap();

        // The rescan sees the same audio under a RENAMED folder.
        let mut t2 = fixture_track("Feature Test\\B2\\01.flac", "Song", &["Feature Test"], 1);
        t2.audio_hash = Some("a:rename-me".to_string());
        let moved = ScannedAlbum {
            folder_rel: "Feature Test\\B2".to_string(),
            folder_abs: PathBuf::from(r"X:\m\Feature Test\B2"),
            releases: vec![ScannedRelease {
                label: None,
                folder_rel: "Feature Test\\B2".to_string(),
                folder_abs: PathBuf::from(r"X:\m\Feature Test\B2"),
                tracks: vec![t2],
                cue_pre_emphasis: false,
            }],
            default_release: 0,
            cover_files: None,
            key: "key:feature test\u{1f}a1".to_string(),
        };
        let artists = vec![ScannedArtist {
            title: "Feature Test".to_string(),
            albums: vec![moved],
            loose: vec![],
        }];
        let orphans = ScannedOrphans { albums: vec![], loose: vec![] };
        migrate_moved_folders(&pool, "lib1", &dir, &artists, &orphans).await.unwrap();

        // Track row followed its file — same id, new path.
        let (path_now,): (String,) = sqlx::query_as("SELECT file_path FROM track WHERE id = ?")
            .bind(track_id_v1)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(path_now, "Feature Test\\B2\\01.flac");
        // Album + every folder-keyed store re-keyed to the new folder.
        for (table, col) in [
            ("album", "folder_path"),
            ("album_release", "folder_path"),
            ("release_match", "folder_path"),
            ("album_release_pref", "folder_path"),
        ] {
            let key = if table == "album" { "id" } else { "album_id" };
            let (f,): (String,) = sqlx::query_as(&format!(
                "SELECT {col} FROM {table} WHERE {key} = ?"
            ))
            .bind(album_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(f, "Feature Test\\B2", "{table} must follow the rename");
        }
    }

    /// The path a library rescan takes for an already-imported album: the
    /// reconcile must rewrite credits, album_type, and track_meta from the
    /// fresh tags — against a REAL sqlite database.
    #[tokio::test]
    async fn reconcile_rewrites_credits_and_type() {
        let dir = std::env::temp_dir().join(format!("wr-music-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::db::create_app_pool(&dir.join("t.db")).await.unwrap();
        sqlx::query("INSERT INTO library (id, name, format) VALUES ('lib1', 'L', 'music')")
            .execute(&pool)
            .await
            .unwrap();

        let artist = ScannedArtist { title: "Feature Test".to_string(), albums: vec![], loose: vec![] };
        let artist_id = insert_artist_row(&pool, "lib1", &dir, &artist, 0).await.unwrap();

        // Initial import: one track, main credit only.
        let v1 = fixture_album(vec![fixture_track(
            "Feature Test\\A1\\01.flac",
            "Song",
            &["Feature Test"],
            1,
        )]);
        let _ = artist_id;
        let album_id = insert_album(&pool, "lib1", &dir, &v1, 0).await.unwrap();
        let credits: Vec<(String,)> = sqlx::query_as(
            "SELECT tc.name FROM track_credit tc JOIN media_entry me ON me.id = tc.track_id
             WHERE me.parent_id = ? ORDER BY tc.position",
        )
        .bind(album_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(credits, vec![("Feature Test".to_string(),)]);
        let (track_id_v1,): (i64,) =
            sqlx::query_as("SELECT id FROM media_entry WHERE parent_id = ?")
                .bind(album_id)
                .fetch_one(&pool)
                .await
                .unwrap();

        // "Rescan": same file path, fresh tags now carrying a feature credit.
        let v2 = fixture_album(vec![fixture_track(
            "Feature Test\\A1\\01.flac",
            "Song (feat. Guest One)",
            &["Feature Test", "Guest One"],
            1,
        )]);
        let mut existing: HashMap<String, i64> =
            vec![("Feature Test\\A1\\01.flac".to_string(), track_id_v1)].into_iter().collect();
        reconcile_album(&pool, "lib1", &dir, album_id, &v2, &mut existing, &HashMap::new()).await.unwrap();

        let credits: Vec<(String,)> = sqlx::query_as(
            "SELECT tc.name FROM track_credit tc JOIN media_entry me ON me.id = tc.track_id
             WHERE me.parent_id = ? ORDER BY tc.position",
        )
        .bind(album_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            credits,
            vec![("Feature Test".to_string(),), ("Guest One".to_string(),)],
            "rescan must rewrite credits for existing tracks"
        );
        // Track entry id (and thus play history) survived.
        let (track_id_v2,): (i64,) =
            sqlx::query_as("SELECT id FROM media_entry WHERE parent_id = ?")
                .bind(album_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(track_id_v1, track_id_v2);
        // album_type recomputed on reconcile (1 track = single).
        let (album_type,): (String,) = sqlx::query_as("SELECT album_type FROM album WHERE id = ?")
            .bind(album_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(album_type, "single");

        // Once MusicBrainz has provided credits (the track's mb tier), a
        // rescan's tag re-parse must NOT clobber them: the layer goes onto
        // the read before the reconcile, so the rows are written from the
        // effective credits.
        sqlx::query(
            "INSERT OR REPLACE INTO field_override (entity_id, field, tier, value)
             VALUES (?, 'credits', 'mb', '[\"Feature Test\",\"MB Only Guest\"]')",
        )
        .bind(track_id_v1)
        .execute(&pool)
        .await
        .unwrap();
        let overlaid = |album: &ScannedAlbum, layer: &tag_fields::ScanLayer| {
            let mut album = album.clone();
            for r in album.releases.iter_mut() {
                for t in r.tracks.iter_mut() {
                    if let Some(pl) = layer.by_path.get(&t.rel) {
                        tag_fields::overlay(t, pl);
                    }
                }
            }
            album
        };
        let layer = load_scan_layer(&pool, "lib1").await.unwrap();
        let v2_mb = overlaid(&v2, &layer);
        let mut existing: HashMap<String, i64> =
            vec![("Feature Test\\A1\\01.flac".to_string(), track_id_v1)].into_iter().collect();
        reconcile_album(&pool, "lib1", &dir, album_id, &v2_mb, &mut existing, &HashMap::new()).await.unwrap();
        let credits: Vec<(String,)> = sqlx::query_as(
            "SELECT name FROM track_credit WHERE track_id = ? ORDER BY position",
        )
        .bind(track_id_v1)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            credits,
            vec![("Feature Test".to_string(),), ("MB Only Guest".to_string(),)],
            "MB-provided credits must survive rescans"
        );

        // A punctuation-variant credit ("Feature. Test" vs the real artist
        // "Feature Test") must NOT spawn a lookalike artist — it becomes a
        // pending merge suggestion, and the raw credit string stays as
        // scanned (the alias layer resolves it once accepted).
        sqlx::query("UPDATE track_credit SET name = 'Feature. Test' WHERE track_id = ? AND position = 0")
            .bind(track_id_v1)
            .execute(&pool)
            .await
            .unwrap();
        ensure_credit_artists(&pool, "lib1").await.unwrap();
        let (raw,): (String,) = sqlx::query_as(
            "SELECT name FROM track_credit WHERE track_id = ? AND position = 0",
        )
        .bind(track_id_v1)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(raw, "Feature. Test", "raw credit strings are never rewritten");
        let (phantoms,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM artist WHERE title LIKE 'Feature%Test'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(phantoms, 1, "no punctuation-variant phantom artist");
        let (suggestion,): (String,) = sqlx::query_as(
            "SELECT status FROM mb_suggestion WHERE kind = 'artist_merge' AND target_key = 'feature. test'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(suggestion, "pending");
        // An alias resolves the variant: accepting the merge links the credit.
        let (artist_id,): (i64,) = sqlx::query_as("SELECT id FROM artist WHERE title = 'Feature Test'")
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO artist_alias (artist_id, name) VALUES (?, 'Feature. Test')")
            .bind(artist_id)
            .execute(&pool)
            .await
            .unwrap();
        // With the alias in place the name resolves, so ensure creates nothing
        // and the sweep guard sees the credit as referencing the real artist.
        let created = ensure_credit_artists(&pool, "lib1").await.unwrap();
        assert_eq!(created, 0);

        // ── User-tier overrides survive a rescan ──────────────────────────
        // Edits are stored in field_override and put onto the read before
        // grouping: the reconcile writes the effective values, never the
        // bare parse.
        sqlx::query(
            "INSERT INTO field_override (entity_id, field, tier, value) VALUES
             (?, 'title', 'user', 'My Better Title'),
             (?, 'credits', 'user', '[\"Feature Test\",\"Hand-Added Guest\"]'),
             (?, 'title', 'user', 'My Album Name')",
        )
        .bind(track_id_v1)
        .bind(track_id_v1)
        .bind(album_id)
        .execute(&pool)
        .await
        .unwrap();
        let layer = load_scan_layer(&pool, "lib1").await.unwrap();
        let v2_user = overlaid(&v2, &layer);
        let mut existing: HashMap<String, i64> =
            vec![("Feature Test\\A1\\01.flac".to_string(), track_id_v1)].into_iter().collect();
        reconcile_album(&pool, "lib1", &dir, album_id, &v2_user, &mut existing, &HashMap::new()).await.unwrap();
        let (title, sort_title): (String, String) =
            sqlx::query_as("SELECT title, sort_title FROM track WHERE id = ?")
                .bind(track_id_v1)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(title, "My Better Title", "user title must survive a rescan");
        assert_eq!(sort_title, "my better title");
        let credits: Vec<(String,)> = sqlx::query_as(
            "SELECT name FROM track_credit WHERE track_id = ? ORDER BY position",
        )
        .bind(track_id_v1)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            credits,
            vec![("Feature Test".to_string(),), ("Hand-Added Guest".to_string(),)],
            "user credits must survive a rescan"
        );
        let (album_title,): (String,) = sqlx::query_as("SELECT title FROM album WHERE id = ?")
            .bind(album_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(album_title, "My Album Name", "user album title must survive a rescan");

        // ── An external retag drops the edit on that field ────────────────
        // The file's title moved under the user's title edit: the overlay
        // keeps the file's value and the store sheds the edit; the credits
        // edit (a field whose tag didn't move) stays.
        let retagged = fixture_album(vec![fixture_track(
            "Feature Test\\A1\\01.flac",
            "Song (2026 Remaster)",
            &["Feature Test", "Guest One"],
            1,
        )]);
        let layer = load_scan_layer(&pool, "lib1").await.unwrap();
        let v3 = overlaid(&retagged, &layer);
        let mut existing: HashMap<String, i64> =
            vec![("Feature Test\\A1\\01.flac".to_string(), track_id_v1)].into_iter().collect();
        reconcile_album(&pool, "lib1", &dir, album_id, &v3, &mut existing, &HashMap::new()).await.unwrap();
        let (title,): (String,) = sqlx::query_as("SELECT title FROM track WHERE id = ?")
            .bind(track_id_v1)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(title, "Song (2026 Remaster)", "a retag at the source wins the field");
        let (edits,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM field_override WHERE entity_id = ? AND field = 'title' AND tier = 'user'",
        )
        .bind(track_id_v1)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(edits, 0, "the edit on a retagged field is dropped");

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Names → artist pages ──────────────────────────────────────────────

    #[test]
    fn one_name_however_it_was_typed() {
        for (a, b) in [
            ("Jay-Z", "JAY-Z"),
            ("Jay-Z", "Jay\u{2010}Z"),
            ("Jay-Z", "Jay\u{2011}Z"),
            ("Jay-Z", "Jay\u{2013}Z"),
            ("Guns N' Roses", "Guns N\u{2019} Roses"),
            ("Israel Kamakawiwo'ole", "Israel Kamakawiwo\u{2bb}ole"),
            ("\"Weird Al\" Yankovic", "\u{201c}Weird Al\u{201d} Yankovic"),
            ("Wait...", "Wait\u{2026}"),
            ("Nicki Minaj", "Nicki Minaj \u{200e}"),
            ("Nicki Minaj", "\u{feff}Nicki\u{a0}  Minaj "),
            ("BEYONC\u{c9}", "Beyonce\u{301}"),
        ] {
            assert!(same_name(a, b), "{a:?} and {b:?} are one name");
        }
        for (a, b) in [
            ("Jay-Z", "Jay Z"),
            ("AC/DC", "AC-DC"),
            ("Tyler, The Creator", "Tyler The Creator"),
            ("Beyonc\u{e9}", "Beyonce"),
            ("The Game", "Game"),
        ] {
            assert!(!same_name(a, b), "{a:?} and {b:?} are spelled differently");
        }
        assert_eq!(same_name_key("  "), "", "a blank names nobody");
        assert_ne!(same_name_key("\u{200e}"), "", "a name nobody can see is still not a blank one");
    }

    /// A library on disk: one album per entry with one song on it, as
    /// (folder, who it is credited to) — the first of them is the album's.
    fn albums_by(files: &[(&str, &[&str])]) -> ScanOutput {
        let files = files
            .iter()
            .map(|(folder, credits)| {
                let mut t = fixture_track(&format!("{folder}\\01.flac"), "Song", credits, 1);
                t.album = folder.to_string();
                t.tag_tier = tag_fields::snapshot(&t);
                (t, folder.to_string(), PathBuf::from(format!(r"X:\m\{folder}")))
            })
            .collect();
        assemble_albums(files, Path::new(r"X:\m"), &HashSet::new())
    }

    #[test]
    fn an_artist_is_called_what_most_albums_call_them() {
        let artists = |files: &[(&str, &[&str])]| -> Vec<String> {
            let out = albums_by(files);
            group_by_artist(out.albums, out.loose).0.into_iter().map(|a| a.title).collect()
        };
        assert_eq!(
            artists(&[("A", &["Jay-Z"]), ("B", &["Jay\u{2010}Z"]), ("C", &["Jay\u{2010}Z"])]),
            ["Jay\u{2010}Z"]
        );
        assert_eq!(
            artists(&[("A", &["Jay\u{2010}Z"]), ("B", &["Jay-Z"])]),
            ["Jay-Z"],
            "a tie reads the way a keyboard types it"
        );
        assert_eq!(artists(&[("A", &["Jay-Z"]), ("B", &["Jay Z"])]), ["Jay Z", "Jay-Z"]);
    }

    #[test]
    fn a_split_covers_every_typing_of_its_name() {
        let members = vec!["Jay-Z".to_string(), "Kanye West".to_string()];
        let splits: ArtistSplits = [(same_name_key("Jay-Z & Kanye West"), members.clone())].into();
        assert_eq!(split_members(&splits, "JAY\u{2010}Z  & Kanye West"), Some(members));
        assert_eq!(split_members(&splits, "Jay Z & Kanye West"), None);
    }

    /// An empty music library 'lib1' on a real database.
    pub(crate) async fn names_library(test: &str) -> (PathBuf, SqlitePool) {
        let dir = std::env::temp_dir().join(format!("wr-music-names-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::db::create_app_pool(&dir.join("t.db")).await.unwrap();
        sqlx::query("INSERT INTO library (id, name, format) VALUES ('lib1', 'L', 'music')")
            .execute(&pool)
            .await
            .unwrap();
        (dir, pool)
    }

    /// An artist page the tags once made.
    pub(crate) async fn page(pool: &SqlitePool, title: &str) -> i64 {
        let artist = ScannedArtist { title: title.to_string(), albums: vec![], loose: vec![] };
        insert_artist_row(pool, "lib1", Path::new(""), &artist, 0).await.unwrap()
    }

    /// A rescan that finds exactly these albums — of the whole library, or
    /// of the folders in `scope`.
    async fn rescan_scoped(
        pool: &SqlitePool,
        dir: &Path,
        scope: Option<&[&str]>,
        files: &[(&str, &[&str])],
    ) {
        let scope = scope.map(|f| ScanScope { folders: f.iter().map(|s| s.to_string()).collect() });
        let out = albums_by(files);
        reconcile_scanned(
            &RescanReport::Silent,
            pool,
            "lib1",
            dir,
            &AtomicBool::new(false),
            scope.as_ref(),
            out.albums,
            out.loose,
            false,
        )
        .await
        .unwrap();
    }

    pub(crate) async fn rescan(pool: &SqlitePool, dir: &Path, files: &[(&str, &[&str])]) {
        rescan_scoped(pool, dir, None, files).await;
    }

    /// Every page, oldest first.
    async fn all_pages(pool: &SqlitePool) -> Vec<(i64, String)> {
        sqlx::query_as("SELECT id, title FROM artist ORDER BY id").fetch_all(pool).await.unwrap()
    }

    /// The page every credit of this name links to — one, wherever the name
    /// is credited.
    async fn linked(pool: &SqlitePool, name: &str) -> Option<i64> {
        let ids: Vec<(Option<i64>,)> = sqlx::query_as(
            "SELECT artist_id FROM track_credit WHERE name = ?1
             UNION SELECT artist_id FROM album_artist_credit WHERE name = ?1",
        )
        .bind(name)
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(ids.len(), 1, "{name:?} links to one page");
        ids[0].0
    }

    async fn question(pool: &SqlitePool, about: &str) -> Option<String> {
        sqlx::query_as::<_, (String,)>(
            "SELECT status FROM mb_suggestion WHERE kind = 'artist_merge' AND target_key = ?",
        )
        .bind(same_name_key(about))
        .fetch_optional(pool)
        .await
        .unwrap()
        .map(|(status,)| status)
    }

    /// The library this rule came from (2026-12-22): one page "Jay Z", one
    /// with a typographic hyphen, and nine songs credited to a plain "Jay-Z"
    /// that linked to neither.
    #[tokio::test]
    async fn a_credit_links_to_its_name_however_it_was_typed() {
        let (dir, pool) = names_library("typed").await;
        let spaced = page(&pool, "Jay Z").await;
        let hyphen = page(&pool, "Jay\u{2010}Z").await;
        rescan(
            &pool,
            &dir,
            &[
                ("A", &["Kanye West", "Jay Z"]),
                ("B", &["Kanye West", "Jay\u{2010}Z"]),
                ("C", &["Kanye West", "Jay-Z"]),
                ("D", &["Kanye West", "Jay-Z"]),
            ],
        )
        .await;
        assert_eq!(linked(&pool, "Jay-Z").await, Some(hyphen));
        assert_eq!(linked(&pool, "Jay\u{2010}Z").await, Some(hyphen));
        assert_eq!(linked(&pool, "Jay Z").await, Some(spaced), "spelled differently: still its own page");
        assert_eq!(all_pages(&pool).await.len(), 3, "and Kanye West's");
        assert_eq!(question(&pool, "Jay Z").await.or(question(&pool, "Jay-Z").await).as_deref(), Some("pending"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_credit_without_a_page_links_to_the_closest() {
        let (dir, pool) = names_library("closest").await;
        let amp = page(&pool, "Martin O'Donnell & Michael Salvatori").await;
        page(&pool, "Martin O'Donnell/Michael Salvatori").await;
        page(&pool, "AC-DC").await;
        let slash = page(&pool, "AC/DC").await;
        let files: &[(&str, &[&str])] = &[
            ("A", &["Martin O'Donnell & Michael Salvatori"]),
            ("B", &["Martin O'Donnell/Michael Salvatori"]),
            ("C", &["Martin O'Donnell/Michael Salvatori"]),
            ("D", &["AC-DC"]),
            ("E", &["AC/DC"]),
            ("F", &["AC/DC"]),
            ("G", &["Someone", "Martin O'Donnell + Michael Salvatori", "AC DC"]),
        ];
        rescan(&pool, &dir, files).await;
        assert_eq!(
            linked(&pool, "Martin O'Donnell + Michael Salvatori").await,
            Some(amp),
            "one character away, against three"
        );
        assert_eq!(linked(&pool, "AC DC").await, Some(slash), "a tie goes to the one with more albums");
        assert_eq!(question(&pool, "AC DC").await.as_deref(), Some("pending"), "and it is asked about");

        // "They're different artists": the name gets a page of its own.
        sqlx::query("UPDATE mb_suggestion SET status = 'rejected' WHERE target_key = 'ac dc'")
            .execute(&pool)
            .await
            .unwrap();
        rescan(&pool, &dir, files).await;
        let own = linked(&pool, "AC DC").await.unwrap();
        assert!(all_pages(&pool).await.contains(&(own, "AC DC".to_string())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn new_names_get_one_page_per_look() {
        let (dir, pool) = names_library("new").await;
        rescan(
            &pool,
            &dir,
            &[
                ("A", &["Someone", "J Cole", "+/-"]),
                ("B", &["Someone", "J. Cole", "&"]),
                ("C", &["Someone", "J. Cole"]),
            ],
        )
        .await;
        let mut titles: Vec<String> = all_pages(&pool).await.into_iter().map(|(_, t)| t).collect();
        titles.sort();
        assert_eq!(
            titles,
            ["&", "+/-", "J. Cole", "Someone"],
            "the name credited most has the page; names made of marks aren't alike"
        );
        assert_eq!(linked(&pool, "J Cole").await, linked(&pool, "J. Cole").await);
        assert_eq!(question(&pool, "&").await, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two pages spelled alike are one question, whichever of them grows.
    #[tokio::test]
    async fn a_pair_of_pages_is_asked_about_once() {
        let (dir, pool) = names_library("pair").await;
        page(&pool, "Earth Wind & Fire").await;
        page(&pool, "Earth, Wind & Fire").await;
        rescan(
            &pool,
            &dir,
            &[("A", &["Earth Wind & Fire"]), ("B", &["Earth Wind & Fire"]), ("C", &["Earth, Wind & Fire"])],
        )
        .await;
        assert_eq!(question(&pool, "Earth, Wind & Fire").await.as_deref(), Some("pending"));
        rescan(
            &pool,
            &dir,
            &[("A", &["Earth Wind & Fire"]), ("B", &["Earth, Wind & Fire"]), ("C", &["Earth, Wind & Fire"])],
        )
        .await;
        assert_eq!(question(&pool, "Earth Wind & Fire").await, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two pages of one name, typed two ways: the older one keeps every
    /// credit, under the typing used most, and the other goes.
    #[tokio::test]
    async fn pages_of_one_name_become_one() {
        let (dir, pool) = names_library("one").await;
        let older = page(&pool, "Nicki Minaj \u{200e}").await;
        page(&pool, "Nicki Minaj").await;
        rescan(
            &pool,
            &dir,
            &[
                ("A", &["Nicki Minaj"]),
                ("B", &["Nicki Minaj"]),
                ("C", &["Nicki Minaj \u{200e}"]),
            ],
        )
        .await;
        assert_eq!(all_pages(&pool).await, [(older, "Nicki Minaj".to_string())]);
        assert_eq!(linked(&pool, "Nicki Minaj").await, Some(older));
        assert_eq!(linked(&pool, "Nicki Minaj \u{200e}").await, Some(older));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A page MusicBrainz renamed to another page's name is still its own
    /// artist: it takes nothing from the page the tags call that, and isn't
    /// swept for coming second.
    #[tokio::test]
    async fn a_renamed_page_takes_no_credits_from_its_namesake() {
        let (dir, pool) = names_library("renamed").await;
        let matched = page(&pool, "Jay Z").await;
        let tagged = page(&pool, "Jay-Z").await;
        for sql in [
            "UPDATE artist SET title = 'JAY\u{2010}Z', musicbrainz_id = 'mbid-jay' WHERE id = ?",
            "INSERT INTO field_override (entity_id, field, tier, value) VALUES (?, 'title', 'mb', 'JAY\u{2010}Z')",
            "INSERT INTO artist_alias (artist_id, name, source) VALUES (?, 'Jay Z', 'mb')",
        ] {
            sqlx::query(sql).bind(matched).execute(&pool).await.unwrap();
        }
        rescan(&pool, &dir, &[("A", &["Kanye West", "Jay Z"]), ("B", &["Kanye West", "Jay-Z"])]).await;
        assert_eq!(linked(&pool, "Jay Z").await, Some(matched));
        assert_eq!(linked(&pool, "Jay-Z").await, Some(tagged));

        rescan(&pool, &dir, &[("B", &["Kanye West", "Jay-Z"])]).await;
        let left: Vec<i64> = all_pages(&pool).await.into_iter().map(|(id, _)| id).collect();
        assert!(left.contains(&matched), "known to MusicBrainz, and the name is still credited");
        assert_eq!(linked(&pool, "Jay-Z").await, Some(tagged));

        // The page the tags made is gone: now the name means the other one.
        rescan(&pool, &dir, &[("A", &["Kanye West", "Jay Z"])]).await;
        assert!(!all_pages(&pool).await.iter().any(|(id, _)| *id == tagged));
        rescan(&pool, &dir, &[("B", &["Kanye West", "Jay-Z"])]).await;
        assert_eq!(linked(&pool, "Jay-Z").await, Some(matched));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A rescan of a few albums (every edit runs one) doesn't get to retype
    /// an artist's name while an album outside it still uses the current one.
    #[tokio::test]
    async fn a_partial_rescan_leaves_the_typing_in_use() {
        let (dir, pool) = names_library("partial").await;
        rescan(&pool, &dir, &[("A", &["Jay\u{2010}Z"]), ("B", &["Jay\u{2010}Z"])]).await;
        let title = || async { all_pages(&pool).await[0].1.clone() };
        rescan_scoped(&pool, &dir, Some(&["B"]), &[("B", &["Jay-Z"])]).await;
        assert_eq!(title().await, "Jay\u{2010}Z", "album A still says so");
        rescan_scoped(&pool, &dir, Some(&["A"]), &[("A", &["Jay-Z"])]).await;
        assert_eq!(title().await, "Jay-Z");
        assert_eq!(all_pages(&pool).await.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_look_alike_is_offered_only_when_there_is_one() {
        let (dir, pool) = names_library("offer").await;
        let dotted = page(&pool, "J. Cole").await;
        let offer = |except: i64| {
            let pool = pool.clone();
            async move {
                ArtistPages::load(&pool, "lib1").await.unwrap().only_look_alike("J Cole", except)
            }
        };
        assert_eq!(offer(-1).await, Some(dotted));
        assert_eq!(offer(dotted).await, None);
        page(&pool, "J-Cole").await;
        assert_eq!(offer(-1).await, None, "two of them: not for the app to choose");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a rescan's tail makes of a real library, on a COPY of its
    /// database (this writes):
    /// WR_DB_COPY=<file> cargo test --lib live_every_credit_has_a_page -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn live_every_credit_has_a_page() {
        let pool = crate::db::create_app_pool(Path::new(&std::env::var("WR_DB_COPY").unwrap())).await.unwrap();
        // The sweep deletes images under the cache it is given: an empty one.
        let cache = std::env::temp_dir().join(format!("wr-music-names-live-{}", std::process::id()));
        let libraries: Vec<(String, String)> =
            sqlx::query_as("SELECT id, name FROM library WHERE format = 'music'").fetch_all(&pool).await.unwrap();
        for (id, name) in libraries {
            let start = std::time::Instant::now();
            let swept = sweep_orphan_artists(&pool, &id, &cache).await.unwrap();
            let sweep = start.elapsed();
            let created = ensure_credit_artists(&pool, &id).await.unwrap();
            println!("{name}: {swept} pages gone, {created} new; sweep {sweep:?}, all {:?}", start.elapsed());
            assert_eq!(sweep_orphan_artists(&pool, &id, &cache).await.unwrap(), 0, "nothing left to sweep");
            assert_eq!(ensure_credit_artists(&pool, &id).await.unwrap(), 0, "nothing left to create");
            let (unlinked,): (i64,) = sqlx::query_as(
                "SELECT (SELECT COUNT(*) FROM track_credit c JOIN media_entry me ON me.id = c.track_id
                         WHERE me.library_id = ?1 AND c.artist_id IS NULL)
                      + (SELECT COUNT(*) FROM album_artist_credit c JOIN media_entry me ON me.id = c.album_id
                         WHERE me.library_id = ?1 AND c.artist_id IS NULL)",
            )
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(unlinked, 0, "{name}");
        }
    }

    #[test]
    fn credits_parse_mains_then_features() {
        // Feat clause in the artist tag.
        assert_eq!(
            parse_credits("Mac Miller feat. CeeLo Green", &[], "I'm Not Real"),
            vec!["Mac Miller", "CeeLo Green"]
        );
        // Feat clause in the title parenthetical — kept VERBATIM. Nothing
        // splits automatically ("&" is Earth, Wind & Fire's problem, not
        // ours); the user decomposes joint credits via split directives.
        assert_eq!(
            parse_credits("Eminem", &[], "Love The Way You Lie (feat. Rihanna & Dido)"),
            vec!["Eminem", "Rihanna & Dido"]
        );
        // Main credits never split on commas/ampersands (band names).
        assert_eq!(
            parse_credits("Earth, Wind & Fire", &[], "September"),
            vec!["Earth, Wind & Fire"]
        );
        // Multi-value ARTISTS frames merge in, de-duplicated case-insensitively.
        assert_eq!(
            parse_credits("JAY-Z & Kanye West", &["JAY-Z & Kanye West".to_string(), "Frank Ocean".to_string()], "No Church in the Wild (Ft. Frank Ocean)"),
            vec!["JAY-Z & Kanye West", "Frank Ocean"]
        );
        // "ft." variant, bracketed.
        assert_eq!(
            parse_credits("Kendrick Lamar", &[], "Money Trees [ft. Jay Rock]"),
            vec!["Kendrick Lamar", "Jay Rock"]
        );
        // Parenthesized feat clause glued into the ARTIST tag — must split,
        // never become an artist named "Frank Ocean (feat. Beyoncé)".
        assert_eq!(
            parse_credits("Frank Ocean (feat. Beyoncé)", &[], "Pink + White"),
            vec!["Frank Ocean", "Beyoncé"]
        );
        // Punctuation-blind identity keys.
        assert_eq!(credit_name_key("J. Cole"), credit_name_key("J Cole"));
        assert_eq!(credit_name_key("Jay-Z"), credit_name_key("Jay Z"));
        assert_ne!(credit_name_key("J. Cole"), credit_name_key("Jay Cole"));
        // MusicBrainz typographic punctuation folds into its ASCII class:
        // U+2010 hyphen, curly/modifier apostrophes.
        assert_eq!(credit_name_key("Jay\u{2010}Z"), credit_name_key("Jay-Z"));
        assert_eq!(credit_name_key("JAY\u{2010}Z"), credit_name_key("Jay-Z"));
        assert_eq!(
            credit_name_key("Martin O\u{2019}Donnell"),
            credit_name_key("Martin O'Donnell")
        );
        assert_eq!(
            credit_name_key("Martin O\u{02BC}Donnell"),
            credit_name_key("Martin O'Donnell")
        );
        // Joint-credit separator variants collapse together.
        assert_eq!(
            credit_name_key("Martin O'Donnell & Michael Salvatori"),
            credit_name_key("Martin O'Donnell/Michael Salvatori")
        );
        assert_eq!(
            credit_name_key("Martin O'Donnell and Michael Salvatori"),
            credit_name_key("Martin O'Donnell & Michael Salvatori")
        );
        // The clause itself stays whole — no automatic "&" splitting.
        assert_eq!(
            parse_credits("Frank Ocean (feat. Yung Lean & A$AP Rocky)", &[], "RAF"),
            vec!["Frank Ocean", "Yung Lean & A$AP Rocky"]
        );
    }

    /// Feat markers never define grouping identity; real joint names without
    /// a marker pass through verbatim (never auto-split on commas/&).
    #[test]
    fn album_artist_feats_strip_for_identity() {
        assert_eq!(
            strip_feats("XXXTENTACION Feat. Trippie Redd"),
            ("XXXTENTACION".to_string(), vec!["Trippie Redd".to_string()])
        );
        assert_eq!(
            strip_feats("Frank Ocean (feat. Beyoncé)"),
            ("Frank Ocean".to_string(), vec!["Beyoncé".to_string()])
        );
        assert_eq!(strip_feats("Earth, Wind & Fire"), ("Earth, Wind & Fire".to_string(), vec![]));
        assert_eq!(
            strip_feats("Martin O'Donnell & Michael Salvatori"),
            ("Martin O'Donnell & Michael Salvatori".to_string(), vec![])
        );
        assert_eq!(
            strip_feats("2 Chainz, Lil Wayne"),
            ("2 Chainz, Lil Wayne".to_string(), vec![])
        );
    }

    #[test]
    fn disc_folders_recognized() {
        assert_eq!(disc_folder_number("CD1"), Some(1));
        assert_eq!(disc_folder_number("cd 2"), Some(2));
        assert_eq!(disc_folder_number("Disc 03"), Some(3));
        assert_eq!(disc_folder_number("disk_4"), Some(4));
        assert_eq!(disc_folder_number("CD"), None);
        assert_eq!(disc_folder_number("Kid A (2021 Remaster)"), None);
        assert_eq!(disc_folder_number("Deluxe Edition"), None);
        // "CDs and rarities" must not read as disc folders.
        assert_eq!(disc_folder_number("CDs and rarities"), None);
        // A subtitle after the number is still a disc folder (Born Sinner's
        // "CD2 - Truly Yours 3", Stadium Arcadium's "Disc 1 (Jupiter)").
        assert_eq!(disc_folder_number("CD2 - Truly Yours 3"), Some(2));
        assert_eq!(disc_folder_number("Disc 1 (Jupiter)"), Some(1));
        assert_eq!(disc_folder_number("disc 2: Mars"), Some(2));
        // Digits running into letters, or a year, are not disc numbers.
        assert_eq!(disc_folder_number("cd2x"), None);
        assert_eq!(disc_folder_number("CD 2013"), None);
    }

    /// Pure tag grouping: same album tag across two folders = one album with
    /// two releases; two album keys inside one folder = two albums.
    #[test]
    fn assemble_groups_by_tags_not_folders() {
        let mk = |folder: &str, artist: &str, album: &str, title: &str, date: &str| {
            let t = ScannedTrack {
                rel: format!("{folder}\\{title}.flac"),
                abs: PathBuf::from(format!(r"X:\m\{folder}\{title}.flac")),
                title: title.to_string(),
                album_artist: artist.to_string(),
                album: album.to_string(),
                track_number: Some(1),
                disc_number: 1,
                date: Some(date.to_string()),
                duration_secs: 180,
                codec: "flac".to_string(),
                ..Default::default()
            };
            (t, folder.to_string(), PathBuf::from(format!(r"X:\m\{folder}")))
        };

        // Same album tag in two folders — TWO albums since 2026-10-19 (an
        // edition pair is suggested, not assumed) — plus a second album
        // artist hiding in one of the folders, which is its own album.
        let out = assemble_albums(
            vec![
                mk("Radiohead\\Kid A", "Radiohead", "Kid A", "Everything", "2000"),
                mk("Radiohead\\Kid A [MFSL]", "Radiohead", "Kid A", "Everything", "2021"),
                mk("Radiohead\\Kid A", "Thom Yorke", "The Eraser", "Analyse", "2006"),
            ],
            Path::new(r"X:\m"),
            &HashSet::new(),
        );
        assert!(out.loose.is_empty());
        let albums = out.albums;
        assert_eq!(albums.len(), 3);
        let kid_as: Vec<&ScannedAlbum> = albums.iter().filter(|a| album_title_of(a) == "Kid A").collect();
        assert_eq!(kid_as.len(), 2, "same tag across folders = two albums, a hint pairs them");
        assert!(kid_as.iter().all(|a| a.releases.len() == 1));
        assert!(kid_as.iter().all(|a| a.key.starts_with("key:")));

        // Artist grouping is by tag, wherever the files live.
        let (artists, orphans) = group_by_artist(albums, vec![]);
        assert_eq!(artists.len(), 2);
        assert_eq!(artists[0].title, "Radiohead");
        assert_eq!(artists[0].albums.len(), 2);
        assert_eq!(artists[1].title, "Thom Yorke");
        assert!(orphans.albums.is_empty() && orphans.loose.is_empty());
    }

    /// Joint album-artist tags splinter a folder into per-pair fragments at
    /// assembly; split directives must FUSE them back into one album — the
    /// combine dialog refuses same-identity albums on the promise that the
    /// scanner owns this case (the Bangarang EP shape).
    /// The credit vote is deterministic: a tie between different multi-artist
    /// credits goes to the earliest track, never to HashMap order (which
    /// flipped an album's identity between rescans and forgot its match).
    #[test]
    fn credit_vote_breaks_ties_by_track_order() {
        let mk = |credits: &[&str], n: i64| {
            let mut t = fixture_track(&format!("A1\\{n}.flac"), &format!("T{n}"), &["X"], n);
            t.album_artist = credits[0].to_string();
            t.album_artist_credits = if credits.len() >= 2 {
                credits.iter().map(|c| c.to_string()).collect()
            } else {
                Vec::new()
            };
            t
        };
        // Three duets, one vote each — and listed out of track order.
        let album = fixture_album(vec![
            mk(&["X", "C"], 3),
            mk(&["X", "A"], 1),
            mk(&["X", "B"], 2),
        ]);
        for _ in 0..20 {
            assert_eq!(album_credit_names(&album), vec!["X".to_string(), "A".to_string()]);
        }
        // A solo majority beats any duet.
        let album = fixture_album(vec![mk(&["X"], 1), mk(&["X"], 2), mk(&["X", "A"], 3)]);
        assert!(album_credit_names(&album).is_empty());
        // A duet majority is a joint album.
        let album = fixture_album(vec![mk(&["X", "A"], 1), mk(&["X", "A"], 2), mk(&["X"], 3)]);
        assert_eq!(album_credit_names(&album), vec!["X".to_string(), "A".to_string()]);
    }

    #[test]
    fn splits_fuse_joint_album_fragments() {
        let mk = |artist: &str, title: &str, n: i64| {
            let t = ScannedTrack {
                rel: format!("Skrillex\\Bangarang EP\\{title}.flac"),
                abs: PathBuf::from(format!(r"X:\m\Skrillex\Bangarang EP\{title}.flac")),
                title: title.to_string(),
                album_artist: artist.to_string(),
                album: "Bangarang EP".to_string(),
                track_number: Some(n),
                disc_number: 1,
                date: Some("2012".to_string()),
                duration_secs: 180,
                codec: "flac".to_string(),
                ..Default::default()
            };
            (t, "Skrillex\\Bangarang EP".to_string(), PathBuf::from(r"X:\m\Skrillex\Bangarang EP"))
        };
        let out = assemble_albums(
            vec![
                mk("Skrillex", "Right In", 1),
                mk("Skrillex", "Bangarang", 2),
                mk("Skrillex & The Doors", "Breakn' A Sweat", 3),
                mk("Skrillex & Wolfgang Gartner", "The Devil's Den", 4),
            ],
            Path::new(r"X:\m"),
            &HashSet::new(),
        );
        assert_eq!(out.albums.len(), 3, "raw tag pairs splinter the folder");

        let splits: ArtistSplits = [
            (
                "skrillex & the doors".to_string(),
                vec!["Skrillex".to_string(), "The Doors".to_string()],
            ),
            (
                "skrillex & wolfgang gartner".to_string(),
                vec!["Skrillex".to_string(), "Wolfgang Gartner".to_string()],
            ),
        ]
        .into_iter()
        .collect();
        let mut loose = out.loose;
        let albums = apply_artist_splits(&splits, out.albums, &mut loose);
        assert_eq!(albums.len(), 1, "post-split fragments fuse into one album");
        let a = &albums[0];
        assert_eq!(album_artist_of(a), "Skrillex");
        assert!(
            album_credit_names(a).is_empty(),
            "two solo tracks outvote two different one-off duets — a solo album"
        );
        assert_eq!(a.releases.len(), 1, "same folder = one release, not editions");
        let nums: Vec<i64> = a.releases[0].tracks.iter().filter_map(|t| t.track_number).collect();
        assert_eq!(nums, vec![1, 2, 3, 4]);
        assert_eq!(
            a.releases[0].tracks[2].album_artist_credits,
            vec!["Skrillex".to_string(), "The Doors".to_string()],
            "joint credit survives on the collab track"
        );
    }

    /// Booklet-scan dumps must not bury the cover or blow up the build:
    /// positively named art always survives, negatives sort last, and the
    /// pool caps out — but a folder of ONLY scans still yields its first
    /// pages instead of a blank card.
    #[test]
    fn cover_pool_ranks_and_caps() {
        assert_eq!(cover_name_rank("cover.jpg"), 0);
        assert_eq!(cover_name_rank("Folder.png"), 0);
        assert_eq!(cover_name_rank("IMG_4412.jpg"), 1);
        assert_eq!(cover_name_rank("Bad-25-Booklet-JP-06.jpg"), 2);
        assert_eq!(cover_name_rank("Back Cover.jpg"), 2, "negatives beat positives");

        let f = |n: &str| (n.to_string(), CoverSource::File(PathBuf::from(n)));
        // A scan dump plus one real cover: the cover leads, the pool caps.
        let mut list: Vec<(String, CoverSource)> =
            (1..=30).map(|i| f(&format!("Booklet-{i:02}.jpg"))).collect();
        list.push(f("cover.jpg"));
        let out = rank_and_cap(list);
        assert_eq!(out[0].0, "cover.jpg");
        assert_eq!(out.len(), MAX_POOLED_COVERS);
        // Nothing but scans: first pages survive rather than nothing.
        let only_scans: Vec<(String, CoverSource)> =
            (1..=148).map(|i| f(&format!("Booklet-{i:03}.jpg"))).collect();
        let out = rank_and_cap(only_scans);
        assert_eq!(out.len(), MAX_POOLED_COVERS);
        assert_eq!(out[0].0, "Booklet-001.jpg");
    }

    /// Tag-read + grouping against a real artist folder from the user's
    /// library. Assertions are deliberately loose — the library is being
    /// restructured — but tag-derived identity must hold. Skips silently when
    /// the drive isn't mounted. Override with MUSIC_TEST_DIR.
    #[test]
    fn real_folder_scans_from_tags() {
        let dir = std::env::var("MUSIC_TEST_DIR")
            .unwrap_or_else(|_| r"A:\public\media\music\Eminem".to_string());
        let base = PathBuf::from(&dir);
        if !base.exists() {
            eprintln!("skipping real_folder_scans_from_tags: {dir} not present");
            return;
        }
        let mut issues = Vec::new();
        let out = scan_base(&base, false, &mut issues, None, None, None, None, &HashSet::new(), |_, _, _| {})
            .expect("scan");
        assert!(issues.is_empty(), "well-tagged folder produced issues: {:?}",
            issues.iter().map(|i| format!("{}: {}", i.file_path, i.reason)).collect::<Vec<_>>());
        let albums = out.albums;
        assert!(!albums.is_empty(), "expected at least one album");
        for album in &albums {
            for release in &album.releases {
                assert!(!release.tracks.is_empty());
                for t in &release.tracks {
                    assert!(!t.title.is_empty());
                    assert!(t.track_number.unwrap_or(0) > 0);
                }
            }
        }
        // Artist identity is the tag; every album here should say Eminem.
        let (artists, _orphans) = group_by_artist(albums, out.loose);
        assert_eq!(artists.len(), 1, "one album-artist expected in this folder");
        assert_eq!(artists[0].title, "Eminem");
        // Disc folders (CD1/, disc 2/, …) must land as one multi-disc release.
        let multi_disc = artists[0].albums.iter().any(|a| {
            a.releases
                .iter()
                .any(|r| r.tracks.iter().any(|t| t.disc_number > 1))
        });
        assert!(multi_disc, "expected at least one multi-disc album");
    }
}

/// A track's play count as a column of a query over `track t`. A server
/// library's track shows the number its SERVER holds for the account —
/// every app of the account adds to it (play_sync.rs) — and none where
/// the server counts none. A local file shows this computer's real
/// listens.
pub(crate) const PLAY_COUNT_SQL: &str = "CASE WHEN t.file_path LIKE 'wrsrv://%'
         THEN COALESCE((SELECT rp.play_count FROM remote_track_play rp WHERE rp.track_id = t.id), 0)
         ELSE (SELECT COUNT(*) FROM music_play mp WHERE mp.track_id = t.id AND mp.scrobbled = 1) END";

#[derive(Debug, Serialize)]
pub struct RecentPlay {
    pub track_id: i64,
    pub track_title: String,
    /// For the untitled-track filename fallback (display-only convention).
    pub file_path: String,
    pub artist_name: Option<String>,
    pub album_id: Option<i64>,
    pub album_title: Option<String>,
    /// Album display cover (cached path), for tile surfaces.
    pub cover: Option<String>,
    /// For cross-library navigation from global surfaces (Home).
    pub library_id: String,
    pub started_at: String,
    pub scrobbled: bool,
}

/// Playback history, newest first — EVERY start counts here, however brief.
/// (Stats surfaces filter on scrobbled=1; this list deliberately doesn't.)
/// library_id None = across all libraries (the global now-playing panel).
/// include_dismissed: the panel's raw-history tab passes true; recency
/// surfaces (Home) omit it so "Remove from Recently listened to" sticks.
#[tauri::command]
pub async fn get_recent_music_plays(
    state: State<'_, AppState>,
    library_id: Option<String>,
    limit: Option<i64>,
    include_dismissed: Option<bool>,
) -> Result<Vec<RecentPlay>, String> {
    recent_music_plays(&state.app_db, library_id, limit.unwrap_or(50), include_dismissed.unwrap_or(false)).await
}

/// The plays behind `get_recent_music_plays`: this computer's own log,
/// plus — for a server library — each track's latest play made in ANOTHER
/// app of the account, at the time the server gives for it. The server
/// keeps only the latest play of a track, so such a track is listed once.
/// A server date belongs to another app when it is later than the one this
/// app read back after its own last play of the track, and doesn't fall
/// within a play in the log here (from two minutes before its start to
/// two minutes after its full length — the server dates a track heard to
/// its end by that end).
pub(crate) async fn recent_music_plays(
    pool: &SqlitePool,
    library_id: Option<String>,
    limit: i64,
    include_dismissed: bool,
) -> Result<Vec<RecentPlay>, String> {
    let dismiss_filter = if include_dismissed {
        ""
    } else {
        "AND NOT EXISTS (SELECT 1 FROM music_listen_dismiss d
                         WHERE d.track_id = t.id AND mp.started_at <= d.dismissed_at)"
    };
    let sql = format!(
        "SELECT t.id, t.title, t.file_path, tm.artist_name, me.parent_id, al.title, mp.started_at, mp.scrobbled,
                me.library_id, al.folder_path, al.selected_cover,
                COALESCE((SELECT 1 FROM loose_album la WHERE la.album_id = al.id), 0)
         FROM (
            SELECT id, track_id, started_at, scrobbled FROM music_play
            UNION ALL
            SELECT 0, rp.track_id, rp.last_played, 1 FROM remote_track_play rp
            WHERE rp.last_played IS NOT NULL
              AND (rp.own_played IS NULL OR rp.last_played > rp.own_played)
              AND NOT EXISTS (
                SELECT 1 FROM music_play own
                WHERE own.track_id = rp.track_id
                  AND rp.last_played >= datetime(own.started_at, '-120 seconds')
                  AND rp.last_played <= datetime(own.started_at,
                        '+' || (CAST(COALESCE(own.duration_secs, 0) AS INTEGER) + 120) || ' seconds'))
         ) mp
         JOIN track t ON t.id = mp.track_id
         JOIN media_entry me ON me.id = t.id
         LEFT JOIN track_meta tm ON tm.track_id = t.id
         LEFT JOIN album al ON al.id = me.parent_id
         WHERE (?1 IS NULL OR me.library_id = ?1)
           AND NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = me.parent_id)
           {dismiss_filter}
         ORDER BY mp.started_at DESC, mp.id DESC
         LIMIT ?2"
    );
    let rows: Vec<(i64, String, String, Option<String>, Option<i64>, Option<String>, String, i64, String, Option<String>, Option<String>, i64)> =
        sqlx::query_as(&sql)
            .bind(&library_id)
            .bind(limit)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;

    // Album covers for tile surfaces, cached per library (usually one).
    let mut covers_cache: HashMap<String, HashMap<String, Vec<String>>> = HashMap::new();
    let mut out = Vec::with_capacity(rows.len());
    for (track_id, track_title, file_path, artist_name, album_id, album_title, started_at, scrobbled, lib, album_folder, album_selected_cover, is_loose) in rows {
        // Loose tracks live under a HIDDEN container album — never surface it
        // (same nulling every other track surface applies).
        let loose = is_loose != 0;
        if !covers_cache.contains_key(&lib) {
            let map = crate::commands::get_all_cached_covers(pool, &lib)
                .await
                .map_err(|e| e.to_string())?;
            covers_cache.insert(lib.clone(), map);
        }
        let cover = if loose {
            None
        } else {
            album_folder.and_then(|folder| {
                let covers = covers_cache.get(&lib)?.get(&folder)?;
                match &album_selected_cover {
                    Some(sel) if covers.contains(sel) => Some(sel.clone()),
                    _ => covers.first().cloned(),
                }
            })
        };
        out.push(RecentPlay {
            track_id,
            track_title,
            file_path,
            artist_name,
            album_id: if loose { None } else { album_id },
            album_title: if loose { None } else { album_title },
            cover,
            library_id: lib,
            started_at,
            scrobbled: scrobbled != 0,
        });
    }
    Ok(out)
}
