//! Shape hints — albums that look like ONE album.
//!
//! The scanner groups by tags, so a box ripped per film, a compilation whose
//! files name each track's group as ALBUMARTIST, or a two-disc set tagged
//! "(CD1)" / "(CD2)" lands as several albums. Nothing here changes that:
//! every hint is a suggestion the person confirms (or declines) from the
//! Albums page, which opens the ordinary Combine dialog with the group
//! picked. The detector runs at the end of every scan — full or scoped —
//! over facts the database already holds (no files, no network), and the
//! hints it finds are stored so the page reads them in one query.
//!
//! Three classes, each with its own evidence (user's framing, 2026-10-17):
//!
//! - `split_folder` — several albums whose files live in ONE folder and whose
//!   titles agree once punctuation and a disc tail are folded away. The
//!   folder is decisive: one folder, one title is as sure as tags get. Merge.
//! - `discs` — titles that differ only by a disc tail ("(CD1)", "[Disc 2]"),
//!   sibling subfolders of one album-ish folder (its name isn't the
//!   artist's) sharing a title stem, or several albums in ONE album-ish
//!   folder each tagged on a disc number of its own ("Death Magnetic" on
//!   disc 1, "Demo Magnetic" on disc 2 — a box whose discs are titled as
//!   their own albums), or — wherever they live — albums of one artist and
//!   one title, each wholly on a disc number of its own. Merge.
//! - `editions` — same artist, same title stem, an edition tail on at least
//!   one ("(Mono)", "(Deluxe)", "Bad 25"), in separate folders. Separate
//!   releases. Medium confidence by nature: this is also what two different
//!   works with one name look like, so two members matched to DIFFERENT
//!   MusicBrainz groups are never suggested (the So Far Gone lesson), and
//!   same title without a tail needs the same year. Nor are two albums
//!   without a single song in common ("Feuerfalter Part 01" and "Part 02"),
//!   unless title and year are both the same (see `may_be_one_album`).
//!
//! A hint is keyed on its MEMBER SET (sorted album ids): a dismissal ("keep
//! apart") answers exactly that group, and a different group — one more
//! fragment found, two of them merged by hand — is a new question.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tauri::State;

use crate::commands::fold_for_sort;
use crate::AppState;

pub const KIND_SPLIT_FOLDER: &str = "split_folder";
pub const KIND_DISCS: &str = "discs";
pub const KIND_EDITIONS: &str = "editions";

/// MusicBrainz's name for a compilation's credit — what a split compilation
/// is suggested under.
pub const VARIOUS_ARTISTS: &str = "Various Artists";

// ---------------------------------------------------------------------------
// Facts (one per real album) and the pure detector over them
// ---------------------------------------------------------------------------

/// What the detector knows about an album. Built from the database by
/// `load_facts`; the tests build them by hand.
#[derive(Clone, Debug)]
pub(crate) struct Fact {
    pub id: i64,
    pub title: String,
    /// Every folder the album's files live in — one per release, the
    /// default release's (album.folder_path) first. A four-release album
    /// is IN all four: a rule that reads folders sees it beside whatever
    /// else lives in any of them (their call, 2026-10-19 — before this the
    /// detector read album.folder_path alone, so a versions combine hid
    /// the box set's second disc unless the box was the default).
    pub folders: Vec<Folder>,
    pub year: Option<String>,
    /// Album-artist credit names in credit order.
    pub credits: Vec<String>,
    pub track_count: i64,
    /// (disc, track) of every numbered track — the merge collision test.
    pub slots: Vec<(i64, i64)>,
    /// Its songs, as `song_key` compares them. Empty = not known.
    pub songs: HashSet<String>,
    /// Effective MusicBrainz release-group id (user tier, else mb). In a
    /// server library, where nothing is matched here: the id the server
    /// read from the tags.
    pub group: Option<String>,
    /// A SERVER library only: the MusicBrainz release ids the server read
    /// from the tags of this album's releases — with `group`, what rule T
    /// goes by. Empty in a library of files, whose scanner has already
    /// filed albums of one tagged group together.
    pub tagged_releases: Vec<String>,
}

/// One folder an album's files live in (a release folder).
#[derive(Clone, Debug)]
pub(crate) struct Folder {
    /// Lowercased, forward slashes, no trailing slash — the comparison form.
    pub key: String,
    /// As written on disk (case kept), forward slashes — shown on the
    /// review rows and opened in Explorer from them.
    pub raw: String,
}

impl Folder {
    pub(crate) fn new(path: &str) -> Folder {
        Folder {
            key: folder_key(path),
            raw: path.replace('\\', "/").trim_end_matches('/').to_string(),
        }
    }
}

impl Fact {
    /// The album's folder a rule is looking at: `key` itself, or one of
    /// its subfolders (a box rule's parent), else the default release's.
    fn folder_under(&self, key: &str) -> &Folder {
        self.folders
            .iter()
            .find(|d| d.key == key || parent_of(&d.key) == key)
            .unwrap_or(&self.folders[0])
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Hint {
    /// Digest of the sorted member ids — what a dismissal is keyed on.
    pub key: String,
    pub kind: String,
    /// "merge" | "versions" — what the combine dialog opens on.
    pub mode: String,
    /// "high" | "medium".
    pub confidence: String,
    /// One line for the card: why these look like one album.
    pub reason: String,
    /// The album artist the combined album should carry, when the evidence
    /// names one (a shared main artist, or Various Artists). None = the
    /// keeper's own credit.
    pub album_artist: Option<String>,
    /// mode 'merge', when the members' discs would collide as tagged: the
    /// disc number each member's tracks take (from the folder order or the
    /// titles' disc tails), written with the combine. (album_id, disc).
    pub disc_map: Option<Vec<(i64, i64)>>,
    /// The folder the hint is about (shared folder, or the parent), for
    /// display.
    pub folder: String,
    pub member_ids: Vec<i64>,
}

/// Fold a title to its comparison form: punctuation and accents folded,
/// then everything that isn't a letter or digit becomes a space, runs
/// collapsed. "HIStory- Past, Present And Future, Book I (Disc 2)" and
/// "HIStory: Past, Present and Future, Book I (Disc 1)" meet here once the
/// disc tail is cut.
pub(crate) fn norm_key(s: &str) -> String {
    let folded = fold_for_sort(s);
    let mut out = String::with_capacity(folded.len());
    let mut space = true;
    for c in folded.chars() {
        if c.is_alphanumeric() {
            out.push(c);
            space = false;
        } else if !space {
            out.push(' ');
            space = true;
        }
    }
    out.trim_end().to_string()
}

fn leaf_of(folder: &str) -> &str {
    folder.rsplit('/').next().unwrap_or(folder)
}

fn parent_of(folder: &str) -> &str {
    match folder.rfind('/') {
        Some(i) => &folder[..i],
        None => "",
    }
}

/// "all eyez on me cd1" / "… cd 1" / "… disc 2" / "… disk 2" → (stem, n).
/// Only disc words — "Vol." and "Part" name separate works more often than
/// discs of one.
pub(crate) fn disc_split(norm: &str) -> Option<(String, u32)> {
    let toks: Vec<&str> = norm.split_whitespace().collect();
    let n = toks.len();
    let is_disc_word = |t: &str| matches!(t, "cd" | "disc" | "disk");
    // "… disc 2"
    if n >= 3 && is_disc_word(toks[n - 2]) {
        if let Ok(d) = toks[n - 1].parse::<u32>() {
            if d > 0 && d < 100 {
                return Some((toks[..n - 2].join(" "), d));
            }
        }
    }
    // "… cd2"
    if n >= 2 {
        let last = toks[n - 1];
        for w in ["disc", "disk", "cd"] {
            if let Some(rest) = last.strip_prefix(w) {
                if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                    if let Ok(d) = rest.parse::<u32>() {
                        if d > 0 && d < 100 {
                            return Some((toks[..n - 1].join(" "), d));
                        }
                    }
                }
            }
        }
    }
    None
}

/// The disc a title says it is, wherever it says so: "… (Disc 2)", "… (Disc
/// 2: The Later Years)", "… CD2 (Remastered)". `disc_split` reads only the
/// title's end; this tries every shorter beginning of it too, longest first.
fn named_disc(norm: &str) -> Option<i64> {
    let toks: Vec<&str> = norm.split_whitespace().collect();
    (1..=toks.len()).rev().find_map(|n| disc_split(&toks[..n].join(" "))).map(|(_, d)| i64::from(d))
}

/// A trailing bracketed tail — "(Mono)", "[Remastered]", "(Live Wembley
/// July 16, 1988)" → (stem's comparison form, the tail as written). None
/// when the tail is a disc marker (that's `disc_split`'s) or there is no
/// bracket.
pub(crate) fn bracket_split(raw: &str) -> Option<(String, String)> {
    let t = raw.trim();
    let closers = [(')', '('), (']', '[')];
    for (close, open) in closers {
        if t.ends_with(close) {
            if let Some(i) = t.rfind(open) {
                let tail = t[i + 1..t.len() - 1].trim();
                let stem = t[..i].trim();
                if tail.is_empty() || stem.is_empty() {
                    return None;
                }
                let tail_norm = norm_key(tail);
                // A disc tail isn't an edition.
                if disc_split(&format!("x {tail_norm}")).is_some() || tail_norm.parse::<u32>().is_ok() {
                    return None;
                }
                return Some((norm_key(stem), tail.to_string()));
            }
        }
    }
    None
}

/// `bracket_split`, or a two-digit anniversary number ("Bad 25") →
/// (stem, "25"). The anniversary reading pairs ACROSS folders (editions);
/// inside one folder only the bracket counts — "Bad 25" and "Bad 25
/// (Bonus Material)" are one album there.
pub(crate) fn edition_split(raw: &str) -> Option<(String, String)> {
    if let Some(found) = bracket_split(raw) {
        return Some(found);
    }
    let t = raw.trim();
    // "Bad 25", "Thriller 40": a short number after the name.
    let norm = norm_key(t);
    let toks: Vec<&str> = norm.split_whitespace().collect();
    if toks.len() >= 2 {
        let last = toks[toks.len() - 1];
        if last.len() == 2 && last.chars().all(|c| c.is_ascii_digit()) {
            return Some((toks[..toks.len() - 1].join(" "), last.to_string()));
        }
    }
    None
}

/// "The Lady Sings: God Bless the Child" → "the lady sings". The part
/// before the first colon or spaced dash, when both halves have words.
pub(crate) fn colon_split(raw: &str) -> Option<String> {
    let folded = fold_for_sort(raw);
    let cut = folded.find(": ").or_else(|| folded.find(" - "));
    let i = cut?;
    let stem = norm_key(&folded[..i]);
    let rest = norm_key(&folded[i + 2..]);
    if stem.is_empty() || rest.is_empty() {
        return None;
    }
    Some(stem)
}

/// The words every title starts with, when that's at least two words and
/// not the whole of every title ("Star Wars Episode I…", "Star Wars Episode
/// II…" → "star wars episode"). None otherwise.
fn common_prefix(norms: &[String]) -> Option<String> {
    let first: Vec<&str> = norms.first()?.split_whitespace().collect();
    let mut n = first.len();
    for t in norms.iter().skip(1) {
        let toks: Vec<&str> = t.split_whitespace().collect();
        let mut k = 0;
        while k < n && k < toks.len() && toks[k] == first[k] {
            k += 1;
        }
        n = k;
        if n == 0 {
            return None;
        }
    }
    if n < 2 {
        return None;
    }
    let stem = first[..n].join(" ");
    if stem.len() < 6 {
        return None;
    }
    Some(stem)
}

/// A folder leaf's leading sequence number — "1 - Buffalo Springfield
/// (Mono)", "02. Episode II", "3_Something" — the disc-order convention
/// rippers use for a box's subfolders.
fn leading_number(leaf: &str) -> Option<u32> {
    let t = leaf.trim_start();
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() > 2 {
        return None;
    }
    let rest = &t[digits.len()..];
    let sep = rest.trim_start();
    if sep.is_empty() || !sep.starts_with(['-', '.', '_', ')', ':', '–']) {
        return None;
    }
    digits.parse().ok()
}

/// The disc number a subfolder's name gives: its leading number, or the
/// whole name when a number is all there is of it ("1", "02").
fn folder_number(leaf: &str) -> Option<u32> {
    leading_number(leaf).or_else(|| {
        let t = leaf.trim();
        let bare = t.len() <= 2 && t.chars().all(|c| c.is_ascii_digit());
        if bare { t.parse().ok().filter(|n| *n > 0) } else { None }
    })
}

fn is_various(name: &str) -> bool {
    matches!(norm_key(name).as_str(), "various artists" | "various" | "va" | "v a" | "various artist")
}

/// The credit key an edition pairing matches on: the first credit's
/// comparison form, every Various Artists spelling made one.
fn artist_key(f: &Fact) -> String {
    match f.credits.first() {
        Some(c) if is_various(c) => "various artists".to_string(),
        Some(c) => norm_key(c),
        None => String::new(),
    }
}

/// For a split folder: the album artist the merged album should carry. A
/// main artist every credit begins with ("Skrillex" under "Skrillex & The
/// Doors"), else Various Artists at three or more distinct credits, else
/// nothing (the keeper's credit stands).
fn suggested_artist(members: &[&Fact]) -> Option<String> {
    let firsts: Vec<(String, &str)> = members
        .iter()
        .filter_map(|f| f.credits.first().map(|c| (norm_key(c), c.as_str())))
        .filter(|(k, _)| !k.is_empty())
        .collect();
    if firsts.is_empty() {
        return None;
    }
    let distinct: HashSet<&str> = firsts.iter().map(|(k, _)| k.as_str()).collect();
    if distinct.len() <= 1 {
        return None;
    }
    // The shortest first credit, when every other starts with it as whole
    // words.
    let (short_key, short_name) = firsts.iter().min_by_key(|(k, _)| k.len()).cloned().unwrap();
    let all_start = firsts.iter().all(|(k, _)| {
        k == &short_key || k.starts_with(&format!("{short_key} "))
    });
    if all_start && !is_various(short_name) {
        return Some(short_name.to_string());
    }
    if distinct.len() >= 3 {
        return Some(VARIOUS_ARTISTS.to_string());
    }
    None
}

fn key_of(ids: &[i64]) -> String {
    let joined: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
    format!("{:016x}", xxhash_rust::xxh3::xxh3_64(joined.join(",").as_bytes()))
}

/// Two members claim one (disc, track) slot — a merge would be refused.
/// `disc_map` reads the slots as they'd be after the discs it assigns: a
/// member's first disc lands on its number and the rest follow.
fn slots_collide(members: &[&Fact], disc_map: Option<&[(i64, i64)]>) -> bool {
    let mut seen: HashSet<(i64, i64)> = HashSet::new();
    for f in members {
        let shift = disc_map
            .and_then(|m| m.iter().find(|(id, _)| *id == f.id))
            .and_then(|(_, to)| first_disc(f).map(|from| to - from))
            .unwrap_or(0);
        let mut own: HashSet<(i64, i64)> = HashSet::new();
        for (d, n) in &f.slots {
            let s = (d + shift, *n);
            if own.insert(s) && !seen.insert(s) {
                return true;
            }
        }
    }
    false
}

/// A merge hint whose discs still land on one another with the numbers it
/// carries: nothing about the files says which album is which disc.
fn discs_overlap(mode: &str, members: &[&Fact], disc_map: Option<&[DiscAssignView]>) -> bool {
    let map: Option<Vec<(i64, i64)>> = disc_map.map(|m| m.iter().map(|d| (d.album_id, d.disc_no)).collect());
    mode == "merge" && slots_collide(members, map.as_deref())
}

/// The lowest disc a member's tracks sit on; None when none are numbered.
fn first_disc(f: &Fact) -> Option<i64> {
    f.slots.iter().map(|(d, _)| *d).min()
}

/// The disc each member's tracks sit on, when that is ONE disc.
fn single_disc(f: &Fact) -> Option<i64> {
    let discs: HashSet<i64> = f.slots.iter().map(|(d, _)| *d).collect();
    if discs.len() == 1 { discs.into_iter().next() } else { None }
}

/// A disc assignment from per-member numbers (folder order, disc tails):
/// where each member's first disc lands, listed only for the members that
/// would move. None when a member has no number to go by; empty when
/// nothing moves.
fn disc_assignment(members: &[&Fact], numbers: &[Option<i64>]) -> Option<Vec<(i64, i64)>> {
    let mut out = Vec::new();
    for (f, n) in members.iter().zip(numbers) {
        let n = (*n)?;
        let Some(own) = first_disc(f) else { continue };
        if own != n {
            out.push((f.id, n));
        }
    }
    Some(out)
}

/// Distinct MusicBrainz groups among the members — two or more means the
/// library already knows these are different albums.
fn distinct_groups(members: &[&Fact]) -> usize {
    members.iter().filter_map(|f| f.group.as_deref()).collect::<HashSet<_>>().len()
}

/// A song's title as two releases of one album are compared by: without its
/// endings — "(Extended Mix)", "[2015 Remaster]", "- Remastered 2009" —
/// since an edition can carry one on every track. "" for an untitled song.
fn song_key(title: &str) -> String {
    let cut = |t: &str| crate::music_mb::strip_trailing_qualifiers(t).unwrap_or_else(|| t.trim().to_string());
    let mut t = cut(title);
    if let Some((song, ending)) = t.rsplit_once(" - ") {
        let names_a_version = norm_key(ending).split(' ').any(|w| {
            matches!(w, "remaster" | "remastered" | "version" | "mix" | "mono" | "stereo" | "live" | "edit")
        });
        if names_a_version && !song.trim().is_empty() {
            t = cut(song);
        }
    }
    let key = norm_key(&t);
    // "?" is a title too, and nothing is left of it above.
    if key.is_empty() { title.trim().to_lowercase() } else { key }
}

/// Could these be releases of ONE album, going by their songs? Not when they
/// have none in common (2026-12-22, their go: Battlefield 3 and its Premium
/// Edition, two Weezers, Feuerfalter Part 01 and 02 — every pair without a
/// song in common they had been asked about was two albums, and every one
/// they combined shared at least four). Same title AND same year still
/// counts: that is also a two-disc set whose files all say disc 1.
fn may_be_one_album(a: &Fact, b: &Fact) -> bool {
    a.songs.is_empty()
        || b.songs.is_empty()
        || !a.songs.is_disjoint(&b.songs)
        || (a.year.is_some() && a.year == b.year && norm_key(&a.title) == norm_key(&b.title))
}

/// The members of an editions group that belong together by their songs,
/// each linked to at least one other; whoever is left alone is dropped.
fn by_songs(members: Vec<(&Fact, Option<String>)>) -> Vec<Vec<(&Fact, Option<String>)>> {
    let mut sets: Vec<Vec<(&Fact, Option<String>)>> = Vec::new();
    for m in members {
        let (with, apart): (Vec<_>, Vec<_>) =
            sets.into_iter().partition(|set| set.iter().any(|(f, _)| may_be_one_album(f, m.0)));
        let mut joined: Vec<_> = with.into_iter().flatten().collect();
        joined.push(m);
        sets = apart;
        sets.push(joined);
    }
    sets.retain(|set| set.len() >= 2);
    sets
}

/// The reason with how many songs ALL of the members have. Left out where an
/// album's songs aren't known, and where three or more share none across the
/// board (each still shares some with another).
fn with_song_count(reason: String, members: &[&Fact]) -> String {
    let Some((first, rest)) = members.split_first() else { return reason };
    if members.iter().any(|f| f.songs.is_empty()) {
        return reason;
    }
    match first.songs.iter().filter(|s| rest.iter().all(|f| f.songs.contains(*s))).count() {
        0 if members.len() > 2 => reason,
        0 => format!("{reason} · no songs in common"),
        n => format!("{reason} · {}", plural(n, "song in common", "songs in common")),
    }
}

/// `discs`: an assignment that would number the members' discs, with a
/// word for where the numbers come from. Used only when the merge would
/// collide without it. When it collides even so, the hint still offers a
/// merge and carries the numbers as a starting point — the combine dialog
/// lets the person set each album's disc by hand (a box whose halves share
/// a folder number, 2026-10-18), and the card and the dialog offer Match as
/// one release, which takes the numbers from MusicBrainz (2026-12-23; see
/// `discs_overlap`). With no numbers at all: separate releases.
fn make_hint(
    kind: &str,
    mode: &str,
    confidence: &str,
    reason: String,
    album_artist: Option<String>,
    discs: Option<(Vec<(i64, i64)>, &str)>,
    folder: &str,
    members: &[&Fact],
) -> Hint {
    let mut ids: Vec<i64> = members.iter().map(|f| f.id).collect();
    ids.sort_unstable();
    let mut disc_map = None;
    let (mode, confidence, reason) = if mode == "merge" && slots_collide(members, None) {
        match discs {
            Some((map, from)) if !map.is_empty() && !slots_collide(members, Some(&map)) => {
                let reason = format!("{reason} · discs numbered from {from}");
                disc_map = Some(map);
                ("merge".to_string(), confidence.to_string(), reason)
            }
            Some((map, from)) if !map.is_empty() => {
                let reason = format!("{reason} · disc numbers from {from} overlap");
                disc_map = Some(map);
                ("merge".to_string(), "medium".to_string(), reason)
            }
            _ => (
                "versions".to_string(),
                "medium".to_string(),
                format!("{reason} · tracks share disc and track numbers, so a merge needs renumbering first"),
            ),
        }
    } else {
        (mode.to_string(), confidence.to_string(), reason)
    };
    Hint {
        key: key_of(&ids),
        kind: kind.to_string(),
        mode,
        confidence,
        reason,
        album_artist,
        disc_map,
        folder: folder.to_string(),
        member_ids: ids,
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The detector proper: pure over the facts, so it's testable and runs the
/// same whether a scan or a test calls it.
pub(crate) fn detect(facts: &[Fact]) -> Vec<Hint> {
    let mut hints: Vec<Hint> = Vec::new();
    let mut taken: HashSet<i64> = HashSet::new();
    // Members of a split-folder hint (A). The box rule (B2) may list them
    // too — a box whose Episode IV folder holds two half-albums shows all
    // nine from the start, with the halves' own pair hints beside it — so
    // those two kinds overlap; everything else keeps to one hint.
    let mut taken_by_a: HashSet<i64> = HashSet::new();
    // Members of a one-folder box (A2): each is a whole disc titled as its
    // own album, so the one whose title has editions elsewhere still pairs
    // with them (C) — the box set's "Death Magnetic" beside the remasters.
    let mut box_discs: HashSet<i64> = HashSet::new();
    let norm_of: HashMap<i64, String> = facts.iter().map(|f| (f.id, norm_key(&f.title))).collect();
    // The disc-less stem of a title (its own form when it has no disc tail).
    let stem_of: HashMap<i64, String> = facts
        .iter()
        .map(|f| {
            let n = &norm_of[&f.id];
            (f.id, disc_split(n).map(|(s, _)| s).unwrap_or_else(|| n.clone()))
        })
        .collect();

    // ── T. The tags' own word (a server library) ──────────────────────
    // Albums the server keeps apart whose tags name ONE MusicBrainz release
    // group and a DIFFERENT release each: an original and its deluxe
    // edition, as surely as tags can say it. In a library of files the
    // scanner files these together itself; a server's albums are the
    // server's, so here it is a suggestion like any other. Two albums
    // carrying the SAME release id are parts of one release (its discs,
    // split) — not this rule's; the disc rules below read those.
    let mut by_tagged: HashMap<&str, Vec<&Fact>> = HashMap::new();
    for f in facts {
        if f.tagged_releases.is_empty() {
            continue;
        }
        if let Some(g) = f.group.as_deref().filter(|g| !g.is_empty()) {
            by_tagged.entry(g).or_default().push(f);
        }
    }
    let mut tagged: Vec<(&str, Vec<&Fact>)> = by_tagged.into_iter().filter(|(_, v)| v.len() >= 2).collect();
    tagged.sort_by(|a, b| a.0.cmp(b.0));
    for (_, members) in tagged {
        let mut releases: HashSet<&str> = HashSet::new();
        if !members.iter().all(|f| f.tagged_releases.iter().all(|r| releases.insert(r.as_str()))) {
            continue;
        }
        let folder = parent_of(&members[0].folders[0].key).to_string();
        for f in &members {
            taken.insert(f.id);
        }
        hints.push(make_hint(
            KIND_EDITIONS,
            "versions",
            "high",
            with_song_count("Tags name one MusicBrainz release group, a different release each".to_string(), &members),
            None,
            None,
            &folder,
            &members,
        ));
    }

    // ── A. Several albums in one folder, one title ────────────────────
    // Inside ONE folder a bracketed tail folds too (one folder is one album,
    // the rule's own premise): a box whose discs are tagged "… (1951-1955)",
    // "… (1955-1957)" is one hint, and the tails become the disc names the
    // combine dialog suggests. Across folders a tail still marks an edition
    // (class C).
    let folder_stem = |f: &Fact| -> String {
        let base = bracket_split(&f.title).map(|(s, _)| s).unwrap_or_else(|| norm_of[&f.id].clone());
        disc_split(&base).map(|(s, _)| s).unwrap_or(base)
    };
    let mut by_folder: HashMap<&str, Vec<&Fact>> = HashMap::new();
    for f in facts {
        for d in &f.folders {
            by_folder.entry(d.key.as_str()).or_default().push(f);
        }
    }
    let mut folders: Vec<(&str, Vec<&Fact>)> = by_folder.into_iter().filter(|(_, v)| v.len() >= 2).collect();
    folders.sort_by(|a, b| a.0.cmp(b.0));
    for (folder, albums) in folders {
        let mut by_stem: HashMap<String, Vec<&Fact>> = HashMap::new();
        for f in &albums {
            by_stem.entry(folder_stem(f)).or_default().push(f);
        }
        let mut stems: Vec<(String, Vec<&Fact>)> = by_stem.into_iter().filter(|(_, v)| v.len() >= 2).collect();
        stems.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, members) in stems {
            let members: Vec<&Fact> = members.into_iter().filter(|f| !taken.contains(&f.id)).collect();
            if members.len() < 2 {
                continue;
            }
            let credits: HashSet<String> = members.iter().map(|f| artist_key(f)).collect();
            let titles: HashSet<&str> = members.iter().map(|f| norm_of[&f.id].as_str()).collect();
            let title_part = if titles.len() == 1 {
                "tagged with one title in one folder".to_string()
            } else {
                // The tails that tell the titles apart, a few of them.
                let mut tails: Vec<String> = members
                    .iter()
                    .filter_map(|f| bracket_split(&f.title).map(|(_, t)| t))
                    .collect();
                tails.sort();
                tails.dedup();
                let shown: Vec<String> = tails.iter().take(4).map(|t| format!("“{t}”")).collect();
                if shown.is_empty() {
                    format!("in one folder, {} spellings of one title", titles.len())
                } else {
                    format!(
                        "in one folder, one title with tails {}{}",
                        shown.join(", "),
                        if tails.len() > 4 { ", …" } else { "" }
                    )
                }
            };
            let reason = if credits.len() > 1 {
                format!(
                    "{} {title_part}, under {} album-artist spellings",
                    plural(members.len(), "album", "albums"),
                    credits.len()
                )
            } else {
                format!("{} {title_part}", plural(members.len(), "album", "albums"))
            };
            let artist = suggested_artist(&members);
            for f in &members {
                taken.insert(f.id);
                taken_by_a.insert(f.id);
            }
            // Both discs' files tagged disc 1 under "… (Disc 1)" / "… (Disc
            // 2)" titles: the titles number them, as in B1 (2026-12-22 —
            // these were offered as separate releases). One whose title
            // doesn't say stays on the disc its files give.
            let named: Vec<Option<i64>> =
                members.iter().map(|f| named_disc(&norm_of[&f.id]).or_else(|| first_disc(f))).collect();
            let discs_from_titles = disc_assignment(&members, &named).map(|m| (m, "the titles' disc tails"));
            hints.push(make_hint(KIND_SPLIT_FOLDER, "merge", "high", reason, artist, discs_from_titles, folder, &members));
        }

        // ── A2. One folder, different titles, each album on its own disc ──
        // The files' own word, as B2 reads it for subfolders: a box whose
        // discs are tagged as different albums and ripped into one folder
        // ("Death Magnetic" on disc 1, "Demo Magnetic" on disc 2 under the
        // box set's folder, 2026-10-19). The scanner lifts each album to
        // the folder its files share, so "Disc 1" / "Disc 2" subfolders
        // never reach B2, and the titles never meet in A. Not an artist's
        // folder: its name is none of the credit names. Whatever A took
        // above stays taken — the rest of the folder is read on its own.
        let rest: Vec<&Fact> = albums.iter().copied().filter(|f| !taken.contains(&f.id)).collect();
        if rest.len() < 2 {
            continue;
        }
        let leaf = norm_key(leaf_of(folder));
        if leaf.is_empty() || rest.iter().any(|f| f.credits.iter().any(|c| norm_key(c) == leaf)) {
            continue;
        }
        let own_disc: Vec<Option<i64>> = rest.iter().map(|f| single_disc(f)).collect();
        let discs_distinct = own_disc.iter().all(|d| d.is_some())
            && own_disc.iter().collect::<HashSet<_>>().len() == own_disc.len();
        if !discs_distinct || distinct_groups(&rest) >= 2 {
            continue;
        }
        let mut members = rest;
        members.sort_by_key(|f| single_disc(f));
        let discs: Vec<String> = members.iter().filter_map(|f| single_disc(f)).map(|d| d.to_string()).collect();
        let reason = format!(
            "{} in one folder, each on a disc number of its own ({})",
            plural(members.len(), "album", "albums"),
            discs.join(", ")
        );
        let artist = suggested_artist(&members);
        for f in &members {
            taken.insert(f.id);
            taken_by_a.insert(f.id);
            box_discs.insert(f.id);
        }
        hints.push(make_hint(KIND_DISCS, "merge", "high", reason, artist, None, folder, &members));
    }

    // ── B1. Titles that say which disc they are ───────────────────────
    let mut by_disc_stem: HashMap<(String, String), Vec<(&Fact, u32)>> = HashMap::new();
    for f in facts {
        if taken.contains(&f.id) {
            continue;
        }
        if let Some((stem, d)) = disc_split(&norm_of[&f.id]) {
            by_disc_stem.entry((artist_key(f), stem)).or_default().push((f, d));
        }
    }
    let mut disc_groups: Vec<((String, String), Vec<(&Fact, u32)>)> =
        by_disc_stem.into_iter().filter(|(_, v)| v.len() >= 2).collect();
    disc_groups.sort_by(|a, b| a.0.cmp(&b.0));
    for ((_, _stem), mut members) in disc_groups {
        members.sort_by_key(|(_, d)| *d);
        let facts_only: Vec<&Fact> = members.iter().map(|(f, _)| *f).collect();
        if distinct_groups(&facts_only) >= 2 {
            continue;
        }
        let discs: Vec<String> = members.iter().map(|(_, d)| d.to_string()).collect();
        let reason = format!("Titles name discs {} of one set", discs.join(", "));
        let folder = parent_of(&facts_only[0].folders[0].key).to_string();
        // Files all tagged disc 1 under "(CD1)" / "(CD2)" titles: the tails
        // number them.
        let tail_numbers: Vec<Option<i64>> = members.iter().map(|(_, d)| Some(*d as i64)).collect();
        let discs_from_tails = disc_assignment(&facts_only, &tail_numbers).map(|m| (m, "the titles' disc tails"));
        for f in &facts_only {
            taken.insert(f.id);
        }
        hints.push(make_hint(KIND_DISCS, "merge", "high", reason, None, discs_from_tails, &folder, &facts_only));
    }

    // ── B2. Sibling subfolders of one album-ish folder ────────────────
    // An album AT the parent joins its subfolder siblings (a main folder
    // with a "Bonus Disc" inside it).
    let mut by_parent: HashMap<String, Vec<&Fact>> = HashMap::new();
    for f in facts {
        if taken.contains(&f.id) && !taken_by_a.contains(&f.id) {
            continue;
        }
        for d in &f.folders {
            let p = parent_of(&d.key);
            if !p.is_empty() {
                by_parent.entry(p.to_string()).or_default().push(f);
            }
            by_parent.entry(d.key.clone()).or_default().push(f);
        }
    }
    let mut parents: Vec<(String, Vec<&Fact>)> = by_parent
        .into_iter()
        .filter(|(p, v)| !p.is_empty() && v.len() >= 2)
        .collect();
    parents.sort_by(|a, b| a.0.cmp(&b.0));
    for (parent, albums) in parents {
        // Subfolders (or the album at the parent itself); members of a
        // split-folder pair stay eligible (see taken_by_a).
        let mut members: Vec<&Fact> = albums
            .into_iter()
            .filter(|f| !taken.contains(&f.id) || taken_by_a.contains(&f.id))
            .collect();
        members.sort_by_key(|f| f.id);
        members.dedup_by_key(|f| f.id);
        if members.len() < 2 {
            continue;
        }
        // Two albums in one subfolder (a split pair) are one disc folder:
        // the group needs at least two distinct folders to be a box.
        let distinct_folders: HashSet<&str> =
            members.iter().map(|f| f.folder_under(&parent).key.as_str()).collect();
        if distinct_folders.len() < 2 {
            continue;
        }
        // The parent is an album-ish folder, not an artist's: its name is
        // none of the members' credit names.
        let leaf = norm_key(leaf_of(&parent));
        if leaf.is_empty()
            || members.iter().any(|f| f.credits.iter().any(|c| norm_key(c) == leaf))
        {
            continue;
        }
        let norms: Vec<String> = members.iter().map(|f| stem_of[&f.id].clone()).collect();
        let all_same = norms.iter().all(|n| n == &norms[0]);
        let colon: Vec<Option<String>> = members.iter().map(|f| colon_split(&f.title)).collect();
        let colon_same = colon.iter().all(|c| c.is_some() && c == &colon[0]);
        let edition: Vec<Option<String>> =
            members.iter().map(|f| edition_split(&f.title).map(|(s, _)| s)).collect();
        let edition_same = edition.iter().all(|e| e.is_some() && e == &edition[0]);
        let prefix = common_prefix(&norms);
        // The files' own word: every member on ONE disc number, all of them
        // different — a box ripped per disc, whatever the discs are titled
        // ("Buffalo Springfield (Mono)" … "Last Time Around (Stereo)" under
        // "What's That Sound"). Numbered subfolders ("1 - …", "2 - …") say
        // the same with less certainty.
        let own_disc: Vec<Option<i64>> = members.iter().map(|f| single_disc(f)).collect();
        let discs_distinct = own_disc.iter().all(|d| d.is_some())
            && own_disc.iter().collect::<HashSet<_>>().len() == own_disc.len();
        // Folder numbers are per FOLDER: two half-albums in "04. Episode
        // IV" share the 4.
        let numbers: Vec<Option<i64>> = members
            .iter()
            .map(|f| folder_number(leaf_of(&f.folder_under(&parent).raw)).map(i64::from))
            .collect();
        let folders_numbered = numbers.iter().all(|n| n.is_some()) && {
            let by_folder: HashMap<&str, Option<i64>> = members
                .iter()
                .zip(&numbers)
                .map(|(f, n)| (f.folder_under(&parent).key.as_str(), *n))
                .collect();
            by_folder.values().collect::<HashSet<_>>().len() == by_folder.len()
        };
        // They suggest a box by themselves only as "1 - …", "2 - …". A bare
        // number can be an album's whole title ("19", "21", "25"), so those
        // number the discs of a box something else points to (2026-12-22),
        // and point to none.
        let numbered = folders_numbered
            && members.iter().all(|f| leading_number(leaf_of(&f.folder_under(&parent).raw)).is_some());
        let (stem, confidence, how) = if all_same {
            (Some(norms[0].clone()), "high", "one title")
        } else if colon_same {
            (colon[0].clone(), "high", "one title before the colon")
        } else if discs_distinct {
            (None, "high", "each subfolder on a disc number of its own")
        } else if edition_same {
            (edition[0].clone(), "medium", "one title with edition tails")
        } else if let Some(p) = prefix {
            (Some(p), "medium", "titles sharing their first words")
        } else if numbered {
            (None, "medium", "numbered subfolders")
        } else {
            continue;
        };
        if distinct_groups(&members) >= 2 {
            continue;
        }
        // The folder named after the stem is the stronger read.
        let confidence = if confidence == "medium" && stem.as_deref().is_some_and(|s| leaf.contains(s)) {
            "high"
        } else {
            confidence
        };
        let reason = format!(
            "{} inside one album folder (“{}”), {how}",
            plural(members.len(), "subfolder", "subfolders"),
            leaf_of(&parent)
        );
        // The set's title is the combine dialog's to suggest, from the
        // members' titles alone — never the box folder's name (their call,
        // 2026-10-19: a ripper's decoration, and the cleaner was a guess).
        // Numbered folders can number the discs when the files don't.
        let discs_from_folders = if folders_numbered {
            disc_assignment(&members, &numbers).map(|m| (m, "the folder order"))
        } else {
            None
        };
        for f in &members {
            taken.insert(f.id);
        }
        hints.push(make_hint(KIND_DISCS, "merge", confidence, reason, None, discs_from_folders, &parent, &members));
    }

    // ── C. Editions: same artist, same stem, an edition tail ──────────
    let mut by_edition: HashMap<(String, String), Vec<(&Fact, Option<String>)>> = HashMap::new();
    for f in facts {
        // A one-folder box's discs are whole albums: the one titled like
        // editions elsewhere is offered with them too (see box_discs).
        if taken.contains(&f.id) && !box_discs.contains(&f.id) {
            continue;
        }
        let (stem, tail) = match edition_split(&f.title) {
            Some((s, t)) => (s, Some(t)),
            None => (norm_of[&f.id].clone(), None),
        };
        if stem.is_empty() {
            continue;
        }
        by_edition.entry((artist_key(f), stem)).or_default().push((f, tail));
    }
    let mut edition_groups: Vec<((String, String), Vec<(&Fact, Option<String>)>)> =
        by_edition.into_iter().filter(|(k, v)| !k.0.is_empty() && v.len() >= 2).collect();
    edition_groups.sort_by(|a, b| a.0.cmp(&b.0));
    for ((_, _stem), members) in edition_groups {
        let facts_only: Vec<&Fact> = members.iter().map(|(f, _)| *f).collect();
        // Separate folders only — one folder is A's case. A member is in
        // every folder it has a release in, so none may be shared.
        let mut seen: HashSet<&str> = HashSet::new();
        if facts_only.iter().any(|f| f.folders.iter().any(|d| !seen.insert(d.key.as_str()))) {
            continue;
        }
        if distinct_groups(&facts_only) >= 2 {
            continue;
        }
        let years_of = |members: &[&Fact]| -> Vec<String> {
            let mut years: Vec<String> = members.iter().filter_map(|f| f.year.clone()).filter(|y| !y.is_empty()).collect();
            years.sort_unstable();
            years.dedup();
            years
        };
        // The files' own word, where no folder says it (as A2 and B2 read it
        // where one does): one title, no edition tail, and every album
        // wholly on a disc number of its own — the discs of one set, not
        // editions of it (2026-12-21: a server keeping a set's two disc
        // folders as two albums, each tagged with its own disc number,
        // was offered as separate releases). Two editions are each a whole
        // album and both start at disc 1, so they never read this way. A
        // one-folder box's disc (box_discs) is here for its editions
        // elsewhere, and its disc number is its place in the box.
        let own_disc: Vec<Option<i64>> = facts_only.iter().map(|f| single_disc(f)).collect();
        let discs_distinct = members.iter().all(|(_, tail)| tail.is_none())
            && !facts_only.iter().any(|f| box_discs.contains(&f.id))
            && own_disc.iter().all(|d| d.is_some())
            && own_disc.iter().collect::<HashSet<_>>().len() == own_disc.len();
        if discs_distinct {
            let mut members = facts_only;
            members.sort_by_key(|f| single_disc(f));
            let discs: Vec<String> = members.iter().filter_map(|f| single_disc(f)).map(|d| d.to_string()).collect();
            // Years that disagree leave room for two works of one name.
            let confidence = if years_of(&members).len() <= 1 { "high" } else { "medium" };
            let reason = format!("Same title, each on a disc number of its own ({})", discs.join(", "));
            let folder = parent_of(&members[0].folders[0].key).to_string();
            for f in &members {
                taken.insert(f.id);
            }
            hints.push(make_hint(KIND_DISCS, "merge", confidence, reason, None, None, &folder, &members));
            continue;
        }
        // Same tags in separate folders used to FUSE at scan time; since
        // 2026-10-19 (user's call) the scanner keeps them apart and this is
        // where they're offered — likely with one year, possible otherwise
        // (So Far Gone: 2009 and 2019 are the EP and the mixtape, two
        // albums, which only a person can say).
        for members in by_songs(members) {
            let facts_only: Vec<&Fact> = members.iter().map(|(f, _)| *f).collect();
            let mut tails: Vec<String> =
                members.iter().filter_map(|(_, t)| t.as_ref()).map(|t| format!("“{t}”")).collect();
            tails.sort();
            tails.dedup();
            let years = years_of(&facts_only);
            let same_year = years.len() == 1 && facts_only.iter().all(|f| f.year.as_deref().is_some_and(|y| !y.is_empty()));
            let (confidence, reason) = if !tails.is_empty() {
                ("medium", format!("Same title with edition tails {}", tails.join(", ")))
            } else if same_year {
                ("high", format!("Same title and year ({}) in separate folders", years[0]))
            } else if years.is_empty() {
                ("medium", "Same title in separate folders".to_string())
            } else {
                ("medium", format!("Same title in separate folders ({})", years.join(", ")))
            };
            let reason = with_song_count(reason, &facts_only);
            let folder = parent_of(&facts_only[0].folders[0].key).to_string();
            for f in &facts_only {
                taken.insert(f.id);
            }
            hints.push(make_hint(KIND_EDITIONS, "versions", confidence, reason, None, None, &folder, &facts_only));
        }
    }

    hints
}

// ---------------------------------------------------------------------------
// Facts from the database, hints into it
// ---------------------------------------------------------------------------

fn folder_key(p: &str) -> String {
    p.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

/// The folder a member's files sit in below its album folder `under` (key
/// form), as written on disk: "Disc 1" for a box whose disc folders the
/// scanner folded into one album. None when the files sit in the folder
/// itself or spread over several subfolders. Files elsewhere (another
/// release's folder) don't count. Segments are compared case-insensitively
/// — the key is lowercased, the dirs aren't.
fn subfolder_of(track_dirs: &[String], under: &str) -> Option<String> {
    let under: Vec<&str> = under.split('/').filter(|s| !s.is_empty()).collect();
    let mut common: Option<Vec<String>> = None;
    for raw in track_dirs {
        let segs: Vec<&str> = raw.split(['\\', '/']).filter(|s| !s.is_empty()).collect();
        if segs.len() < under.len() || !segs.iter().zip(&under).all(|(a, b)| a.to_lowercase() == *b) {
            continue;
        }
        let rest: Vec<String> = segs[under.len()..].iter().map(|s| s.to_string()).collect();
        common = Some(match common {
            None => rest,
            Some(c) => c
                .into_iter()
                .zip(rest)
                .take_while(|(a, b)| a.to_lowercase() == b.to_lowercase())
                .map(|(a, _)| a)
                .collect(),
        });
    }
    common.filter(|c| !c.is_empty()).map(|c| c.join("/"))
}

/// A SERVER library: the folder the server keeps each release's files in,
/// for the rules that read folders. An album made from a server's album
/// has only a made-up folder here ("srv-<id>", one per server album), so
/// those rules saw nothing: a set whose two disc folders the server keeps
/// as two albums read as two editions, where a library of files says discs
/// (2026-12-21). Read ONLY to say which kind of suggestion a group is —
/// nothing on a server library is combined here, and what the files need is
/// fixed in the files.
///
/// `rows` = (album, the release's made-up folder, one of its tracks' paths
/// on the server). The answer is keyed the same way, and holds a release
/// only when the server gave a path for every one of its tracks and they
/// sit in one folder, or in folders side by side (their parent, then — the
/// scanner lifts an album to the folder its files share, too). The folders
/// are given from where the library's files start (the part of the path
/// they all share), as a library of files gives its own from its root.
fn server_folders(rows: &[(i64, String, Option<String>)]) -> HashMap<(i64, String), String> {
    fn segments(path: &str) -> Vec<&str> {
        path.split(['\\', '/']).filter(|s| !s.is_empty()).collect()
    }
    // Each release's track folders; None once a track has no path.
    let mut dirs: HashMap<(i64, &str), Option<Vec<Vec<&str>>>> = HashMap::new();
    for (album_id, folder, path) in rows {
        let entry = dirs.entry((*album_id, folder.as_str())).or_insert_with(|| Some(Vec::new()));
        let dir = path.as_deref().map(segments).and_then(|mut segs| {
            segs.pop()?; // the file's own name
            Some(segs)
        });
        match (entry.as_mut(), dir) {
            (Some(list), Some(dir)) => {
                if !list.contains(&dir) {
                    list.push(dir);
                }
            }
            _ => *entry = None,
        }
    }
    let mut found: Vec<((i64, &str), Vec<&str>)> = Vec::new();
    for (key, list) in dirs {
        let Some(list) = list else { continue };
        let one = match list.as_slice() {
            [] => continue,
            [only] => only.clone(),
            [first, rest @ ..] => {
                let parent = &first[..first.len().saturating_sub(1)];
                if parent.is_empty() || rest.iter().any(|d| d.len() != first.len() || &d[..d.len() - 1] != parent) {
                    continue;
                }
                parent.to_vec()
            }
        };
        found.push((key, one));
    }
    // What every folder starts with: the library's root on the server.
    let mut root: Option<Vec<&str>> = None;
    for (_, dir) in &found {
        root = Some(match root {
            None => dir.clone(),
            Some(r) => r.into_iter().zip(dir).take_while(|(a, b)| a == *b).map(|(a, _)| a).collect(),
        });
    }
    let skip = root.map(|r| r.len()).unwrap_or(0);
    found
        .into_iter()
        .map(|((album_id, folder), dir)| ((album_id, folder.to_string()), dir[skip..].join("/")))
        .collect()
}

pub(crate) async fn load_facts(pool: &SqlitePool, library_id: &str) -> Result<Vec<Fact>, String> {
    let rows: Vec<(i64, String, String, Option<String>)> = sqlx::query_as(
        "SELECT al.id, al.title, al.folder_path, al.release_date FROM album al
         JOIN media_entry me ON me.id = al.id
         WHERE me.library_id = ?
           AND NOT EXISTS (SELECT 1 FROM loose_album la WHERE la.album_id = al.id)
           AND NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = al.id)",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let credit_rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT ac.album_id, ac.name FROM album_artist_credit ac
         JOIN media_entry me ON me.id = ac.album_id
         WHERE me.library_id = ? ORDER BY ac.album_id, ac.position",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut credits: HashMap<i64, Vec<String>> = HashMap::new();
    for (id, name) in credit_rows {
        credits.entry(id).or_default().push(name);
    }
    let track_rows: Vec<(i64, Option<i64>, Option<i64>, String)> = sqlx::query_as(
        "SELECT me.parent_id, t.disc_number, t.track_number, t.title FROM track t
         JOIN media_entry me ON me.id = t.id
         WHERE me.library_id = ? AND me.parent_id IS NOT NULL",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut counts: HashMap<i64, i64> = HashMap::new();
    let mut slots: HashMap<i64, Vec<(i64, i64)>> = HashMap::new();
    let mut songs: HashMap<i64, HashSet<String>> = HashMap::new();
    for (album_id, disc, track, title) in track_rows {
        *counts.entry(album_id).or_insert(0) += 1;
        let song = song_key(&title);
        if !song.is_empty() {
            songs.entry(album_id).or_default().insert(song);
        }
        if let Some(n) = track {
            slots.entry(album_id).or_default().push((disc.unwrap_or(1), n));
        }
    }
    let group_rows: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT fo.entity_id, fo.tier, fo.value FROM field_override fo
         JOIN album al ON al.id = fo.entity_id
         JOIN media_entry me ON me.id = al.id
         WHERE me.library_id = ? AND fo.field = 'mb_release_group_id'
           AND fo.tier IN ('user', 'mb') AND fo.value <> ''",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut groups: HashMap<i64, (String, String)> = HashMap::new();
    for (id, tier, value) in group_rows {
        let replace = match groups.get(&id) {
            Some((t, _)) => t != "user" && tier == "user",
            None => true,
        };
        if replace {
            groups.insert(id, (tier, value));
        }
    }
    // Every release's folder: a combined album lives in all of them.
    let release_rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT ar.album_id, ar.folder_path FROM album_release ar
         JOIN media_entry me ON me.id = ar.album_id
         WHERE me.library_id = ? AND ar.folder_path <> ''",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut release_folders: HashMap<i64, Vec<String>> = HashMap::new();
    for (id, path) in release_rows {
        release_folders.entry(id).or_default().push(path);
    }
    // A server library is matched to nothing here, and its albums are the
    // server's: what its tags say about MusicBrainz is all there is to go
    // by (rule T, and the "these are different albums" block).
    let mut tagged_groups: HashMap<i64, String> = HashMap::new();
    let mut tagged_releases: HashMap<i64, Vec<String>> = HashMap::new();
    let mut server_dirs: HashMap<(i64, String), String> = HashMap::new();
    let remote = crate::remote::is_remote(pool, library_id).await;
    if remote {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT al.id, al.mb_release_group_id FROM album al
             JOIN media_entry me ON me.id = al.id
             WHERE me.library_id = ? AND al.mb_release_group_id IS NOT NULL AND al.mb_release_group_id <> ''",
        )
        .bind(library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
        tagged_groups = rows.into_iter().map(|(id, g)| (id, g.to_lowercase())).collect();
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT DISTINCT ar.album_id, lower(ar.mb_release_id) FROM album_release ar
             JOIN media_entry me ON me.id = ar.album_id
             WHERE me.library_id = ? AND ar.mb_release_id IS NOT NULL AND ar.mb_release_id <> ''
             ORDER BY 1, 2",
        )
        .bind(library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
        for (id, release) in rows {
            tagged_releases.entry(id).or_default().push(release);
        }
        // Where the server keeps each release's files (see server_folders).
        let rows: Vec<(i64, String, Option<String>)> = sqlx::query_as(
            "SELECT ar.album_id, ar.folder_path, r.path FROM album_release ar
             JOIN track_release tr ON tr.release_id = ar.id
             LEFT JOIN remote_track r ON r.track_id = tr.track_id
             JOIN media_entry me ON me.id = ar.album_id
             WHERE me.library_id = ?",
        )
        .bind(library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
        server_dirs = server_folders(&rows);
    }
    // A release's folder as the rules read it: on a server library, the
    // server's own where it is known. Where it isn't, the made-up one still
    // keeps the album apart from every other, and there is no folder name
    // to show for it.
    let folder_of = |album_id: i64, path: &str| match server_dirs.get(&(album_id, path.to_string())) {
        Some(dir) => Folder::new(dir),
        None if remote => Folder { key: folder_key(path), raw: String::new() },
        None => Folder::new(path),
    };
    Ok(rows
        .into_iter()
        .map(|(id, title, folder_path, release_date)| {
            // The default release's folder first, then the others in order.
            let mut folders = vec![folder_of(id, &folder_path)];
            let mut more = release_folders.remove(&id).unwrap_or_default();
            more.sort();
            for path in more {
                let d = folder_of(id, &path);
                if !folders.iter().any(|x| x.key == d.key) {
                    folders.push(d);
                }
            }
            Fact {
                id,
                title,
                folders,
                year: release_date.map(|d| d.chars().take(4).collect()).filter(|y: &String| !y.is_empty()),
                credits: credits.remove(&id).unwrap_or_default(),
                track_count: counts.get(&id).copied().unwrap_or(0),
                slots: slots.remove(&id).unwrap_or_default(),
                songs: songs.remove(&id).unwrap_or_default(),
                group: groups.remove(&id).map(|(_, v)| v).or_else(|| tagged_groups.remove(&id)),
                tagged_releases: tagged_releases.remove(&id).unwrap_or_default(),
            }
        })
        .collect())
}

/// Do all of these albums already sit in ONE release group of the server's
/// plugin (`linked`: album id → the groups it is in)?
fn already_linked(members: &[i64], linked: &HashMap<i64, HashSet<String>>) -> bool {
    let Some(first) = members.first().and_then(|id| linked.get(id)) else { return false };
    first.iter().any(|group| members.iter().all(|id| linked.get(id).is_some_and(|g| g.contains(group))))
}

/// Are this library's hints shown at all? A library of files: always. A
/// server library: only where accepting one has somewhere to go — the
/// server's plugin holds release groups and this account may change them.
async fn hints_shown(pool: &SqlitePool, library_id: &str) -> bool {
    if !crate::remote::is_remote(pool, library_id).await {
        return true;
    }
    let plugin = crate::remote::plugin_state(pool, library_id).await;
    plugin.release_groups && plugin.can_edit
}

/// Recompute the library's hints. Runs at the end of every scan, and after
/// anything else that changes what the detector reads.
pub(crate) async fn refresh_hints(pool: &SqlitePool, library_id: &str) -> Result<usize, String> {
    let found = recompute(pool, library_id).await?;
    // The last open one may just have gone, with a queued pass waiting for it.
    crate::pass_gate::check_queued();
    Ok(found)
}

/// Run the detector and bring the stored set in step: rows whose member set
/// is gone leave, new ones arrive, changed ones update in place (their
/// created_at stays).
async fn recompute(pool: &SqlitePool, library_id: &str) -> Result<usize, String> {
    let facts = load_facts(pool, library_id).await?;
    let mut hints = detect(&facts);
    // A server library: albums already linked as releases of one album in
    // the server's plugin, and not yet built as one here (the library's
    // next refresh does that), are not suggested again.
    let linked = crate::remote::album_groups(pool, library_id).await?;
    hints.retain(|h| !already_linked(&h.member_ids, &linked));
    let keep: HashSet<&str> = hints.iter().map(|h| h.key.as_str()).collect();
    let stored: Vec<(String,)> = sqlx::query_as("SELECT key FROM album_shape_hint WHERE library_id = ?")
        .bind(library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    for (key,) in stored {
        if !keep.contains(key.as_str()) {
            sqlx::query("DELETE FROM album_shape_hint WHERE library_id = ? AND key = ?")
                .bind(library_id)
                .bind(&key)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    for h in &hints {
        let members = serde_json::to_string(&h.member_ids).map_err(|e| e.to_string())?;
        let disc_map = match &h.disc_map {
            Some(m) => Some(serde_json::to_string(m).map_err(|e| e.to_string())?),
            None => None,
        };
        sqlx::query(
            "INSERT INTO album_shape_hint (library_id, key, kind, mode, confidence, reason, album_artist, disc_map, folder, member_ids)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(library_id, key) DO UPDATE SET
               kind = excluded.kind, mode = excluded.mode, confidence = excluded.confidence,
               reason = excluded.reason, album_artist = excluded.album_artist,
               disc_map = excluded.disc_map,
               folder = excluded.folder, member_ids = excluded.member_ids",
        )
        .bind(library_id)
        .bind(&h.key)
        .bind(&h.kind)
        .bind(&h.mode)
        .bind(&h.confidence)
        .bind(&h.reason)
        .bind(&h.album_artist)
        .bind(&disc_map)
        .bind(&h.folder)
        .bind(&members)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    }
    Ok(hints.len())
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct ShapeCredit {
    pub name: String,
    /// The artist's page, when the library has one for the name.
    pub artist_id: Option<i64>,
}

#[derive(Serialize)]
pub struct ShapeMember {
    pub album_id: i64,
    pub title: String,
    /// The credit line as the card shows it (" · " between names).
    pub credit: String,
    /// The same credit, one entry per name, each linkable when it has a page.
    pub credits: Vec<ShapeCredit>,
    /// Folder leaf — tells same-titled members apart.
    pub folder: String,
    /// The subfolder its files sit in below that folder ("Disc 1"), when
    /// the scanner folded one into the album folder; None when the files
    /// sit in the folder itself or across several subfolders.
    pub subfolder: Option<String>,
    /// Library-relative path of that folder line (album folder, plus the
    /// subfolder when there is one), forward slashes — what the row's
    /// folder link opens in Explorer.
    pub folder_rel: String,
    pub year: Option<String>,
    pub track_count: i64,
    /// Match-state dot (music_mb::album_dot_states), when known.
    pub mb_state: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DiscAssignView {
    pub album_id: i64,
    pub disc_no: i64,
}

/// A hint without its members hydrated — what rides the Albums page's grid
/// payload (commands::EntriesResponse), so the banner and the card pills
/// render in the same commit as the cards. The page's entries carry the
/// members' titles; the review dialog fetches the full view when opened.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ShapeHintLite {
    pub key: String,
    pub kind: String,
    pub mode: String,
    pub confidence: String,
    pub reason: String,
    pub album_artist: Option<String>,
    pub disc_map: Option<Vec<DiscAssignView>>,
    pub member_ids: Vec<i64>,
}

/// The detector's rules, as a number. Bump it when a rule changes: stored
/// hints were computed by the old rules, and the next read recomputes them
/// instead of showing stale cards until a scan happens to run (seen
/// 2026-10-18: a rule change left the old two-member Bad 25 card up).
pub const DETECTOR_VERSION: i64 = 14;

/// Hint rows are computed at scan end; a library scanned before the
/// detector existed (or before its current rules) has none, or stale ones.
/// The first read at this detector version recomputes and remembers that
/// it did (library_setting), so the page never needs a rescan to catch up.
async fn ensure_computed(pool: &SqlitePool, library_id: &str) -> Result<(), String> {
    let done: Option<(String,)> = sqlx::query_as(
        "SELECT value FROM library_setting WHERE library_id = ? AND key = 'shape_hints_computed'",
    )
    .bind(library_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    let want = DETECTOR_VERSION.to_string();
    if done.is_some_and(|(v,)| v == want) {
        return Ok(());
    }
    recompute(pool, library_id).await?;
    sqlx::query(
        "INSERT INTO library_setting (library_id, key, value) VALUES (?, 'shape_hints_computed', ?)
         ON CONFLICT(library_id, key) DO UPDATE SET value = excluded.value",
    )
    .bind(library_id)
    .bind(&want)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn parse_disc_map(s: Option<String>) -> Option<Vec<DiscAssignView>> {
    s.and_then(|s| {
        serde_json::from_str::<Vec<(i64, i64)>>(&s)
            .ok()
            .map(|m| m.into_iter().map(|(album_id, disc_no)| DiscAssignView { album_id, disc_no }).collect())
    })
}

/// The library's open hints, members as ids only. Likely first, then the
/// smaller group (the card pill shows the first hint an album is in).
pub(crate) async fn lite_hints(pool: &SqlitePool, library_id: &str) -> Result<Vec<ShapeHintLite>, String> {
    if !hints_shown(pool, library_id).await {
        return Ok(Vec::new());
    }
    ensure_computed(pool, library_id).await?;
    let rows: Vec<(String, String, String, String, String, Option<String>, Option<String>, String)> =
        sqlx::query_as(
            "SELECT h.key, h.kind, h.mode, h.confidence, h.reason, h.album_artist, h.disc_map, h.member_ids
             FROM album_shape_hint h
             WHERE h.library_id = ?
               AND NOT EXISTS (SELECT 1 FROM album_shape_dismiss d WHERE d.library_id = h.library_id AND d.key = h.key)",
        )
        .bind(library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    let mut out: Vec<ShapeHintLite> = rows
        .into_iter()
        .map(|(key, kind, mode, confidence, reason, album_artist, disc_map, member_ids)| ShapeHintLite {
            key,
            kind,
            mode,
            confidence,
            reason,
            album_artist,
            disc_map: parse_disc_map(disc_map),
            member_ids: serde_json::from_str(&member_ids).unwrap_or_default(),
        })
        .filter(|h| h.member_ids.len() >= 2)
        .collect();
    out.sort_by(|a, b| {
        let rank = |c: &str| if c == "high" { 0 } else { 1 };
        rank(&a.confidence)
            .cmp(&rank(&b.confidence))
            .then_with(|| a.member_ids.len().cmp(&b.member_ids.len()))
            .then_with(|| a.member_ids.cmp(&b.member_ids))
    });
    Ok(out)
}

/// How many suggestions still want an answer — what the matching pass waits
/// for (pass_gate.rs). Exactly the ones the combines page lists: a hint down
/// to one living album has nothing left to answer and no card to answer it
/// on, so it can't be what holds a pass up.
pub(crate) async fn open_count(pool: &SqlitePool, library_id: &str) -> Result<i64, String> {
    let open = lite_hints(pool, library_id).await?;
    if open.is_empty() {
        return Ok(0);
    }
    let albums: HashSet<i64> = sqlx::query_scalar(
        "SELECT al.id FROM album al JOIN media_entry me ON me.id = al.id
         WHERE me.library_id = ?
           AND NOT EXISTS (SELECT 1 FROM loose_album la WHERE la.album_id = al.id)
           AND NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = al.id)",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?
    .into_iter()
    .collect();
    let living = |h: &&ShapeHintLite| h.member_ids.iter().filter(|id| albums.contains(id)).count() >= 2;
    Ok(open.iter().filter(living).count() as i64)
}

#[derive(Serialize)]
pub struct ShapeHintView {
    pub key: String,
    pub kind: String,
    pub mode: String,
    pub confidence: String,
    pub reason: String,
    pub album_artist: Option<String>,
    /// mode 'merge': disc numbers the members' tracks take with the
    /// combine (see Hint::disc_map). None = the discs as tagged.
    pub disc_map: Option<Vec<DiscAssignView>>,
    /// The discs land on one another even with those numbers: the card
    /// leads with Match as one release. Read off the albums as they are
    /// now, not stored with the hint.
    pub overlap: bool,
    /// Folder leaf the hint is about.
    pub folder: String,
    pub member_ids: Vec<i64>,
    pub members: Vec<ShapeMember>,
}

#[derive(Serialize)]
pub struct ShapeHints {
    pub hints: Vec<ShapeHintView>,
    /// Groups the person declined ("keep apart") — offered for reconsideration.
    pub dismissed: i64,
}

/// The library's open hints, high confidence first, members in title order.
#[tauri::command]
pub async fn get_album_shape_hints(state: State<'_, AppState>, library_id: String) -> Result<ShapeHints, String> {
    let pool = &state.app_db;
    if !hints_shown(pool, &library_id).await {
        return Ok(ShapeHints { hints: Vec::new(), dismissed: 0 });
    }
    ensure_computed(pool, &library_id).await?;
    let rows: Vec<(String, String, String, String, String, Option<String>, Option<String>, String, String)> = sqlx::query_as(
        "SELECT h.key, h.kind, h.mode, h.confidence, h.reason, h.album_artist, h.disc_map, h.folder, h.member_ids
         FROM album_shape_hint h
         WHERE h.library_id = ?
           AND NOT EXISTS (SELECT 1 FROM album_shape_dismiss d WHERE d.library_id = h.library_id AND d.key = h.key)",
    )
    .bind(&library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let (dismissed,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM album_shape_dismiss d
         WHERE d.library_id = ? AND EXISTS (SELECT 1 FROM album_shape_hint h WHERE h.library_id = d.library_id AND h.key = d.key)",
    )
    .bind(&library_id)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    let facts = load_facts(pool, &library_id).await?;
    let by_id: HashMap<i64, &Fact> = facts.iter().map(|f| (f.id, f)).collect();
    let dots = crate::music_mb::album_dot_states(pool, &library_id).await?;
    // The credit rows with their artist ids — the review list links names.
    let credit_rows: Vec<(i64, String, Option<i64>)> = sqlx::query_as(
        "SELECT ac.album_id, ac.name, ac.artist_id FROM album_artist_credit ac
         JOIN media_entry me ON me.id = ac.album_id
         WHERE me.library_id = ? ORDER BY ac.album_id, ac.position",
    )
    .bind(&library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut credits_by_album: HashMap<i64, Vec<ShapeCredit>> = HashMap::new();
    for (album_id, name, artist_id) in credit_rows {
        credits_by_album.entry(album_id).or_default().push(ShapeCredit { name, artist_id });
    }
    // Where each member's files sit: the disc subfolders the scanner folds
    // into one album folder ("Disc 1", "Disc 2") are what tell a box's two
    // discs apart on the review rows (their ask, 2026-10-19).
    let member_ids: Vec<i64> = {
        let mut v: Vec<i64> = rows
            .iter()
            .flat_map(|r| serde_json::from_str::<Vec<i64>>(&r.8).unwrap_or_default())
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let mut dirs_by_album: HashMap<i64, Vec<String>> = HashMap::new();
    if !member_ids.is_empty() {
        let marks = vec!["?"; member_ids.len()].join(",");
        let sql = format!(
            "SELECT me.parent_id, t.file_path FROM track t
             JOIN media_entry me ON me.id = t.id
             WHERE me.parent_id IN ({marks})"
        );
        let mut q = sqlx::query_as::<_, (i64, String)>(&sql);
        for id in &member_ids {
            q = q.bind(*id);
        }
        let track_rows = q.fetch_all(pool).await.map_err(|e| e.to_string())?;
        for (album_id, path) in track_rows {
            let dir = match path.rfind(['\\', '/']) {
                Some(i) => path[..i].to_string(),
                None => String::new(),
            };
            let list = dirs_by_album.entry(album_id).or_default();
            if !list.contains(&dir) {
                list.push(dir);
            }
        }
    }
    let mut hints = Vec::with_capacity(rows.len());
    for (key, kind, mode, confidence, reason, album_artist, disc_map, folder, member_ids) in rows {
        let ids: Vec<i64> = serde_json::from_str(&member_ids).unwrap_or_default();
        let disc_map = parse_disc_map(disc_map);
        let member_facts: Vec<&Fact> = ids.iter().filter_map(|id| by_id.get(id).copied()).collect();
        let overlap = discs_overlap(&mode, &member_facts, disc_map.as_deref());
        let mut members: Vec<ShapeMember> = ids
            .iter()
            .filter_map(|id| by_id.get(id))
            .map(|f| {
                // The member's folder the hint is about (a combined album
                // has several), as written on disk, and the subfolder its
                // files sit in below it when the scanner folded one in.
                let own = f.folder_under(&folder);
                let dirs = dirs_by_album.get(&f.id).map(Vec::as_slice).unwrap_or(&[]);
                let subfolder = subfolder_of(dirs, &own.key);
                let folder_rel = match &subfolder {
                    Some(s) => format!("{}/{s}", own.raw),
                    None => own.raw.clone(),
                };
                ShapeMember {
                    album_id: f.id,
                    title: f.title.clone(),
                    credit: f.credits.join(" · "),
                    credits: credits_by_album.remove(&f.id).unwrap_or_default(),
                    folder: leaf_of(&own.raw).to_string(),
                    subfolder,
                    folder_rel,
                    year: f.year.clone(),
                    track_count: f.track_count,
                    mb_state: dots.get(&f.id).map(|s| s.to_string()),
                }
            })
            .collect();
        if members.len() < 2 {
            continue; // a member vanished since the last scan — the next one drops the row
        }
        members.sort_by(|a, b| fold_for_sort(&a.title).cmp(&fold_for_sort(&b.title)).then(a.album_id.cmp(&b.album_id)));
        hints.push(ShapeHintView {
            key,
            kind,
            mode,
            confidence,
            reason,
            album_artist,
            disc_map,
            overlap,
            folder: leaf_of(&folder).to_string(),
            member_ids: ids,
            members,
        });
    }
    // Likely first, then the smaller group (a pair before the box that
    // also lists its members — the card pill shows the first hint an
    // album is in), then by title.
    hints.sort_by(|a, b| {
        let rank = |c: &str| if c == "high" { 0 } else { 1 };
        rank(&a.confidence)
            .cmp(&rank(&b.confidence))
            .then_with(|| a.members.len().cmp(&b.members.len()))
            .then_with(|| fold_for_sort(&a.members[0].title).cmp(&fold_for_sort(&b.members[0].title)))
    });
    Ok(ShapeHints { hints, dismissed })
}

/// "Keep apart": a standing no for exactly this group of albums.
#[tauri::command]
pub async fn dismiss_album_shape_hint(state: State<'_, AppState>, library_id: String, key: String) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO album_shape_dismiss (library_id, key) VALUES (?, ?)
         ON CONFLICT(library_id, key) DO UPDATE SET dismissed_at = datetime('now')",
    )
    .bind(&library_id)
    .bind(&key)
    .execute(&state.app_db)
    .await
    .map_err(|e| e.to_string())?;
    // It may have been the last one a queued pass was waiting for.
    crate::pass_gate::check_queued();
    Ok(())
}

/// Forget every "keep apart" in the library — the dismissed groups come back.
#[tauri::command]
pub async fn restore_album_shape_hints(state: State<'_, AppState>, library_id: String) -> Result<i64, String> {
    let res = sqlx::query("DELETE FROM album_shape_dismiss WHERE library_id = ?")
        .bind(&library_id)
        .execute(&state.app_db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(res.rows_affected() as i64)
}

/// Recompute on demand (the review dialog's refresh): the same pass a scan
/// ends with.
#[tauri::command]
pub async fn refresh_album_shape_hints(state: State<'_, AppState>, library_id: String) -> Result<usize, String> {
    refresh_hints(&state.app_db, &library_id).await
}

// ---------------------------------------------------------------------------
// Tests — the detector over hand-built facts
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(id: i64, title: &str, folder: &str, year: &str, credits: &[&str], slots: &[(i64, i64)]) -> Fact {
        Fact {
            id,
            title: title.to_string(),
            folders: vec![Folder::new(folder)],
            year: if year.is_empty() { None } else { Some(year.to_string()) },
            credits: credits.iter().map(|c| c.to_string()).collect(),
            track_count: slots.len() as i64,
            slots: slots.to_vec(),
            songs: HashSet::new(),
            group: None,
            tagged_releases: Vec::new(),
        }
    }

    /// The same album as a SERVER library's: what its tags say about
    /// MusicBrainz — one release group, and a release id per release.
    fn tagged(mut f: Fact, group: &str, releases: &[&str]) -> Fact {
        f.group = Some(group.to_string());
        f.tagged_releases = releases.iter().map(|r| r.to_string()).collect();
        f
    }

    #[test]
    fn tags_naming_one_group_suggest_releases_on_a_server_library() {
        // Nothing else pairs these: different titles, years and folders.
        let facts = vec![
            tagged(fact(1, "First Light", "srv-a", "2001", &["Aurora Vale"], &slots(1, 1, 5)), "rg-1", &["rel-1"]),
            tagged(fact(2, "First Light: The Sessions", "srv-b", "2011", &["Aurora Vale"], &slots(1, 1, 7)), "rg-1", &["rel-2"]),
            tagged(fact(3, "Collected", "srv-c", "2015", &["Aurora Vale"], &slots(1, 1, 5)), "rg-2", &["rel-3"]),
        ];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 1, "{hints:?}");
        let h = &hints[0];
        assert_eq!((h.kind.as_str(), h.mode.as_str(), h.confidence.as_str()), (KIND_EDITIONS, "versions", "high"));
        assert_eq!(h.member_ids, vec![1, 2]);
        assert!(h.reason.contains("MusicBrainz release group"), "{}", h.reason);
    }

    #[test]
    fn one_tagged_release_in_two_albums_is_not_two_releases() {
        // The same release id on both: its discs, split by the server —
        // not for the tags rule, whatever the disc rules make of it.
        let facts = vec![
            tagged(fact(1, "Box", "srv-a", "2001", &["Aurora Vale"], &slots(1, 1, 5)), "rg-1", &["rel-1"]),
            tagged(fact(2, "Box", "srv-b", "2001", &["Aurora Vale"], &slots(2, 1, 5)), "rg-1", &["rel-1"]),
        ];
        assert!(detect(&facts).iter().all(|h| !h.reason.contains("MusicBrainz release group")));
    }

    #[test]
    fn tags_naming_different_groups_block_a_suggestion() {
        // Same title and artist would pair as editions; the tags say they
        // are different albums.
        let plain = vec![
            fact(1, "Greatest Hits", "srv-a", "1990", &["Brass Lantern"], &slots(1, 1, 5)),
            fact(2, "Greatest Hits", "srv-b", "2004", &["Brass Lantern"], &slots(1, 1, 5)),
        ];
        assert_eq!(detect(&plain).len(), 1);
        let told: Vec<Fact> = plain
            .into_iter()
            .map(|f| {
                let (group, release) = (format!("rg-{}", f.id), format!("rel-{}", f.id));
                tagged(f, &group, &[release.as_str()])
            })
            .collect();
        assert!(detect(&told).is_empty());
    }

    #[test]
    fn albums_linked_in_one_group_are_not_suggested_again() {
        let linked: HashMap<i64, HashSet<String>> = [
            (1, HashSet::from(["g1".to_string()])),
            (2, HashSet::from(["g1".to_string(), "g2".to_string()])),
            (3, HashSet::from(["g2".to_string()])),
        ]
        .into_iter()
        .collect();
        assert!(already_linked(&[1, 2], &linked));
        assert!(already_linked(&[2, 3], &linked));
        // No one group holds all three; and album 4 is in none.
        assert!(!already_linked(&[1, 2, 3], &linked));
        assert!(!already_linked(&[1, 4], &linked));
        assert!(!already_linked(&[], &linked));
    }

    fn slots(disc: i64, from: i64, to: i64) -> Vec<(i64, i64)> {
        (from..=to).map(|n| (disc, n)).collect()
    }

    /// The same album with a release in one more folder (a versions
    /// combine); the first folder stays the default release's.
    fn also_in(mut f: Fact, folder: &str) -> Fact {
        f.folders.push(Folder::new(folder));
        f
    }

    #[test]
    fn subfolder_is_where_the_files_sit_below_the_album_folder() {
        let under = "metallica/box";
        let one = vec!["Metallica\\Box\\Disc 1".to_string()];
        assert_eq!(subfolder_of(&one, under).as_deref(), Some("Disc 1"));
        let both = vec!["Metallica\\Box\\Disc 1".to_string(), "Metallica\\Box\\Disc 2".to_string()];
        assert_eq!(subfolder_of(&both, under), None);
        let flat = vec!["Metallica\\Box".to_string()];
        assert_eq!(subfolder_of(&flat, under), None);
        // Another release's files, elsewhere, don't count.
        let mixed = vec!["Metallica\\Box\\Disc 1".to_string(), "Metallica\\Remaster".to_string()];
        assert_eq!(subfolder_of(&mixed, under).as_deref(), Some("Disc 1"));
    }

    #[test]
    fn disc_tails_parse() {
        assert_eq!(disc_split("all eyez on me cd1"), Some(("all eyez on me".to_string(), 1)));
        assert_eq!(disc_split("the complete commodore recordings disc 2"), Some(("the complete commodore recordings".to_string(), 2)));
        assert_eq!(disc_split("greatest hits vol 2"), None);
        assert_eq!(disc_split("cd 2"), None);
    }

    #[test]
    fn edition_tails_parse() {
        assert_eq!(edition_split("Buffalo Springfield (Mono)"), Some(("buffalo springfield".to_string(), "Mono".to_string())));
        assert_eq!(edition_split("Bad 25"), Some(("bad".to_string(), "25".to_string())));
        assert_eq!(edition_split("All Eyez On Me (CD1)"), None);
        assert_eq!(edition_split("Thriller"), None);
    }

    #[test]
    fn split_folder_with_shared_main_artist() {
        let f = "Skrillex/Bangarang EP";
        let facts = vec![
            fact(1, "Bangarang EP", f, "2012", &["Skrillex"], &[(1, 1), (1, 3), (1, 5)]),
            fact(2, "Bangarang EP", f, "2012", &["Skrillex & The Doors"], &[(1, 2)]),
            fact(3, "Bangarang EP", f, "2012", &["Skrillex & Wolfgang Gartner"], &[(1, 4)]),
            fact(4, "Bangarang EP", f, "2012", &["Skrillex, 12th Planet & Kill The Noise"], &[(1, 6)]),
        ];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 1);
        let h = &hints[0];
        assert_eq!(h.kind, KIND_SPLIT_FOLDER);
        assert_eq!(h.mode, "merge");
        assert_eq!(h.confidence, "high");
        assert_eq!(h.member_ids, vec![1, 2, 3, 4]);
        assert_eq!(h.album_artist.as_deref(), Some("Skrillex"));
    }

    #[test]
    fn split_compilation_suggests_various_artists() {
        let f = "Various/The Doo Wop Box II";
        let facts = vec![
            fact(1, "The Doo Wop Box II: 101 More Vocal Group Gems (1951-1955)", f, "1996", &["The Cardinals"], &[(1, 1)]),
            fact(2, "The Doo Wop Box II: 101 More Vocal Group Gems (1951-1955)", f, "1996", &["The Clovers"], &[(1, 2)]),
            fact(3, "The Doo Wop Box II: 101 More Vocal Group Gems (1951-1955)", f, "1996", &["The Counts"], &[(1, 3)]),
        ];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].album_artist.as_deref(), Some(VARIOUS_ARTISTS));
        assert_eq!(hints[0].mode, "merge");
    }

    #[test]
    fn one_folder_folds_bracketed_tails_into_one_hint() {
        let f = "Various/The Doo Wop Box II [Rhino Records]";
        let t = |tail: &str| format!("The Doo Wop Box II: 101 More Vocal Group Gems ({tail})");
        let facts = vec![
            fact(1, &t("1951-1955"), f, "1996", &["The Cardinals"], &[(1, 1)]),
            fact(2, &t("1951-1955"), f, "1996", &["The Clovers"], &[(1, 2)]),
            fact(3, &t("1955-1957"), f, "1996", &["The Bobbettes"], &[(2, 1)]),
            fact(4, &t("1957-1960"), f, "1996", &["The Crests"], &[(3, 1)]),
            fact(5, &t("1960-1963"), f, "1996", &["The Chimes"], &[(4, 1)]),
        ];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 1, "{hints:?}");
        let h = &hints[0];
        assert_eq!(h.kind, KIND_SPLIT_FOLDER);
        assert_eq!(h.mode, "merge");
        assert_eq!(h.member_ids, vec![1, 2, 3, 4, 5]);
        assert_eq!(h.album_artist.as_deref(), Some(VARIOUS_ARTISTS));
        assert!(h.reason.contains("1951-1955"), "{}", h.reason);
    }

    #[test]
    fn one_folder_keeps_the_plain_title_with_its_bracketed_siblings() {
        let f = "Michael Jackson/Michael Jackson - Bad 25 (2012) {EICP 1541~4} [FLAC]";
        let a = &["Michael Jackson"];
        let facts = vec![
            fact(1, "Bad", "Michael Jackson/Michael Jackson - Bad (1987)", "1987", a, &slots(1, 1, 11)),
            fact(2, "Bad 25", f, "2012", a, &slots(1, 1, 11)),
            fact(3, "Bad 25 (Bonus Material)", f, "2012", a, &slots(2, 1, 14)),
            fact(4, "Bad 25 (Live Wembley July 16, 1988)", f, "2012", a, &slots(3, 1, 16)),
        ];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 1, "{hints:?}");
        let h = &hints[0];
        assert_eq!(h.kind, KIND_SPLIT_FOLDER);
        assert_eq!(h.mode, "merge");
        // The three in the box folder; "Bad" waits for the next recompute.
        assert_eq!(h.member_ids, vec![2, 3, 4]);
    }

    #[test]
    fn one_folder_different_titles_on_their_own_discs_is_a_box() {
        // Death Magnetic's limited box: disc 1 tagged as the album, disc 2
        // as "Demo Magnetic", both lifted to the box folder — beside three
        // remasters of the album in folders of their own.
        let a = &["Metallica"];
        let b = "Metallica/Metallica - Death Magnetic [Limited Edition Box Set] (2008) [FLAC] {00602517804609}";
        let facts = vec![
            fact(1, "Death Magnetic", "Metallica/Death Magnetic (Marckiii Remaster)", "2008", a, &slots(1, 1, 10)),
            fact(2, "Death Magnetic", "Metallica/Death Magnetic (Moderus III Remaster)", "2008", a, &slots(1, 1, 10)),
            fact(3, "Death Magnetic", b, "2008", a, &slots(1, 1, 10)),
            fact(4, "Demo Magnetic", b, "2008", a, &slots(2, 1, 10)),
            fact(5, "Death Magnetic", "Metallica/Death Magnetic (Red Vendetta Remaster)", "2008", a, &slots(1, 1, 10)),
        ];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 2, "{hints:?}");
        let pair = hints.iter().find(|h| h.kind == KIND_DISCS).expect("the box pair");
        assert_eq!(pair.mode, "merge");
        assert_eq!(pair.confidence, "high");
        assert_eq!(pair.member_ids, vec![3, 4]);
        assert!(pair.reason.contains("(1, 2)"), "{}", pair.reason);
        assert_eq!(pair.album_artist, None);
        // The box set's album is still one of the editions.
        let editions = hints.iter().find(|h| h.kind == KIND_EDITIONS).expect("the editions");
        assert_eq!(editions.mode, "versions");
        assert_eq!(editions.member_ids, vec![1, 2, 3, 5]);
    }

    #[test]
    fn a_combined_album_is_in_every_release_folder() {
        // The four Death Magnetics combined as separate releases with a
        // remaster as the default: the box folder is still one of the
        // album's folders, so the demo disc there is offered against it
        // (their ask, 2026-10-19 — "it should be able to see every release").
        let a = &["Metallica"];
        let b = "Metallica/Metallica - Death Magnetic [Limited Edition Box Set] (2008) [FLAC] {00602517804609}";
        let mut dm = fact(3, "Death Magnetic", "Metallica/Death Magnetic (Marckiii Remaster)", "2008", a, &slots(1, 1, 10).repeat(4));
        for f in ["Metallica/Death Magnetic (Moderus III Remaster)", b, "Metallica/Death Magnetic (Red Vendetta Remaster)"] {
            dm = also_in(dm, f);
        }
        let facts = vec![dm, fact(4, "Demo Magnetic", b, "2008", a, &slots(2, 1, 10))];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 1, "{hints:?}");
        let h = &hints[0];
        assert_eq!(h.kind, KIND_DISCS);
        assert_eq!(h.mode, "merge");
        assert_eq!(h.member_ids, vec![3, 4]);
        assert_eq!(h.folder, folder_key(b));
    }

    #[test]
    fn editions_need_every_release_folder_apart() {
        // "Bad" with a release in the Bad 25 box folder beside "Bad 25":
        // they share a folder, so the editions pairing stands down.
        let a = &["Michael Jackson"];
        let b = "Michael Jackson/Michael Jackson - Bad 25 (2012) {EICP 1541~4} [FLAC]";
        let bad = also_in(fact(1, "Bad", "Michael Jackson/Michael Jackson - Bad (1987)", "1987", a, &slots(1, 1, 11)), b);
        let facts = vec![bad, fact(2, "Bad 25", b, "2012", a, &slots(1, 1, 11))];
        assert!(detect(&facts).is_empty(), "{:?}", detect(&facts));
    }

    #[test]
    fn one_folder_different_titles_need_their_own_discs_and_an_album_folder() {
        let a = &["Metallica"];
        // Both on disc 1: two albums that happen to share a folder.
        let f = "Metallica/Rips";
        let facts = vec![
            fact(1, "Ride the Lightning", f, "1984", a, &slots(1, 1, 8)),
            fact(2, "Master of Puppets", f, "1986", a, &slots(1, 1, 8)),
        ];
        assert!(detect(&facts).is_empty(), "{:?}", detect(&facts));
        // Discs 1 and 2, but loose in the artist's own folder.
        let f = "Metallica";
        let facts = vec![
            fact(1, "Ride the Lightning", f, "1984", a, &slots(1, 1, 8)),
            fact(2, "Master of Puppets", f, "1986", a, &slots(2, 1, 8)),
        ];
        assert!(detect(&facts).is_empty(), "{:?}", detect(&facts));
    }

    #[test]
    fn disc_titles_merge_even_in_separate_folders() {
        let facts = vec![
            fact(1, "All Eyez On Me (CD1)", "2Pac/All Eyez On Me/CD1", "1996", &["2Pac"], &slots(1, 1, 13)),
            fact(2, "All Eyez On Me (CD2)", "2Pac/All Eyez On Me/CD2", "1996", &["2Pac"], &slots(2, 1, 14)),
        ];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].kind, KIND_DISCS);
        assert_eq!(hints[0].mode, "merge");
        assert_eq!(hints[0].confidence, "high");
    }

    #[test]
    fn disc_titles_in_one_folder_number_the_discs() {
        // Both discs' files say disc 1; only the titles tell them apart.
        let p = "Jack Wall/Jack Wall - 2012 - Call of Duty Black Ops 2 OST [FLAC]";
        let a = &["Jack Wall"];
        let mut facts = vec![
            fact(1, "Call of Duty: Black Ops 2 (Disc 1)", p, "2012", a, &slots(1, 1, 25)),
            fact(2, "Call of Duty: Black Ops 2 (Disc 2)", p, "2012", a, &slots(1, 1, 24)),
        ];
        let only = |facts: &[Fact]| {
            let mut hints = detect(facts);
            assert_eq!(hints.len(), 1, "{hints:?}");
            hints.remove(0)
        };
        let h = only(&facts);
        assert_eq!((h.kind.as_str(), h.mode.as_str(), h.confidence.as_str()), (KIND_SPLIT_FOLDER, "merge", "high"));
        assert_eq!(h.disc_map.as_deref(), Some(&[(2, 2)][..]));
        assert!(h.reason.ends_with("discs numbered from the titles' disc tails"), "{}", h.reason);

        // Said by the second disc alone: the first keeps its files' number.
        facts[0].title = "Call of Duty: Black Ops 2".to_string();
        let h = only(&facts);
        assert_eq!((h.mode.as_str(), h.disc_map.as_deref()), ("merge", Some(&[(2, 2)][..])));

        // Said by neither: nothing to number them by.
        facts[1].title = "Call of Duty: Black Ops 2 (Extras)".to_string();
        let h = only(&facts);
        assert_eq!((h.mode.as_str(), h.disc_map), ("versions", None));
    }

    #[test]
    fn a_title_names_its_disc_wherever_it_says_it() {
        let named = |title: &str| named_disc(&norm_key(title));
        assert_eq!(named("I am... Sasha Fierce (Disc 2)"), Some(2));
        assert_eq!(named("The Lady Sings (Disc 3: The Later Years)"), Some(3));
        assert_eq!(named("All Eyez On Me CD1 (Remastered)"), Some(1));
        assert_eq!(named("Call of Duty: Black Ops 2"), None);
        assert_eq!(named(""), None);
    }

    #[test]
    fn a_bare_number_for_a_folder_numbers_a_box_but_suggests_none() {
        let p = "Xzibit/Xzibit - Man vs Machine (2002) [FLAC]";
        let hints = detect(&[
            fact(1, "Man vs Machine", &format!("{p}/1"), "2002", &["Xzibit"], &slots(1, 1, 16)),
            fact(2, "Man vs Machine", &format!("{p}/2"), "2002", &["Xzibit"], &slots(1, 1, 3)),
        ]);
        assert_eq!(hints.len(), 1, "{hints:?}");
        let h = &hints[0];
        assert_eq!((h.kind.as_str(), h.mode.as_str(), h.confidence.as_str()), (KIND_DISCS, "merge", "high"));
        assert_eq!(h.disc_map.as_deref(), Some(&[(2, 2)][..]));
        assert!(h.reason.ends_with("discs numbered from the folder order"), "{}", h.reason);

        // Three albums whose titles happen to be numbers.
        let hints = detect(&[
            fact(1, "19", "Pop/Studio Albums/19", "2008", &["Adele"], &slots(1, 1, 12)),
            fact(2, "21", "Pop/Studio Albums/21", "2011", &["Adele"], &slots(1, 1, 11)),
            fact(3, "25", "Pop/Studio Albums/25", "2015", &["Adele"], &slots(1, 1, 11)),
        ]);
        assert!(hints.is_empty(), "{hints:?}");
    }

    #[test]
    fn colon_subtitles_under_one_album_folder_are_discs() {
        let p = "Billie Holiday/The Lady Sings";
        let facts = vec![
            fact(1, "The Lady Sings: God Bless the Child", &format!("{p}/Disc A"), "2001", &["Billie Holiday"], &slots(1, 1, 10)),
            fact(2, "The Lady Sings: Lover Man", &format!("{p}/Disc B"), "2001", &["Billie Holiday"], &slots(1, 1, 10)),
            fact(3, "The Lady Sings: Strange Fruit", &format!("{p}/Disc C"), "2001", &["Billie Holiday"], &slots(1, 1, 10)),
        ];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 1);
        let h = &hints[0];
        assert_eq!(h.kind, KIND_DISCS);
        // Every disc numbered 1 — a merge needs renumbering, so versions.
        assert_eq!(h.mode, "versions");
    }

    #[test]
    fn leading_numbers_parse() {
        assert_eq!(leading_number("1 - Buffalo Springfield (Mono)"), Some(1));
        assert_eq!(leading_number("02. Episode II"), Some(2));
        assert_eq!(leading_number("1999"), None);
    }

    #[test]
    fn a_box_ripped_per_disc_is_one_set_and_the_standalone_stays_out() {
        let bx = "Buffalo Springfield/Buffalo Springfield - What's That Sound - Complete Albums Collection (2018) [FLAC]";
        let a = &["Buffalo Springfield"];
        let facts = vec![
            fact(1, "Buffalo Springfield", "Buffalo Springfield/Buffalo Springfield - Buffalo Springfield [1997 ATCO Mono-Stereo Remaster]", "1966", a, &slots(1, 1, 24)),
            fact(2, "Buffalo Springfield (Mono)", &format!("{bx}/1 - Buffalo Springfield (Mono)"), "1966", a, &slots(1, 1, 13)),
            fact(3, "Buffalo Springfield (Stereo)", &format!("{bx}/2 - Buffalo Springfield (Stereo)"), "1966", a, &slots(2, 1, 12)),
            fact(4, "Buffalo Springfield Again (Mono)", &format!("{bx}/3 - Buffalo Springfield Again (Mono)"), "1967", a, &slots(3, 1, 10)),
            fact(5, "Buffalo Springfield Again (Stereo)", &format!("{bx}/4 - Buffalo Springfield Again (Stereo)"), "1967", a, &slots(4, 1, 10)),
            fact(6, "Last Time Around (Stereo)", &format!("{bx}/5 - Last Time Around (Stereo)"), "1968", a, &slots(5, 1, 12)),
        ];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 1, "{hints:?}");
        let h = &hints[0];
        assert_eq!(h.kind, KIND_DISCS);
        assert_eq!(h.mode, "merge");
        assert_eq!(h.confidence, "high");
        assert_eq!(h.member_ids, vec![2, 3, 4, 5, 6]);
    }

    #[test]
    fn numbered_folders_number_the_discs_when_the_files_dont() {
        let bx = "Stevie Ray Vaughan/Stevie Ray Vaughan – Texas Hurricane Boxset {2014 APO} (FLAC) [16-44]";
        let a = &["Stevie Ray Vaughan & Double Trouble"];
        let facts = vec![
            fact(1, "Texas Flood (2014 AP Hybrid SACD)", &format!("{bx}/1. Texas Flood (1983) [SACD]"), "1983", a, &slots(1, 1, 15)),
            fact(2, "Couldn't Stand The Weather (2014 AP Hybrid SACD)", &format!("{bx}/2. Couldn't Stand The Weather (1984) [SACD]"), "1984", a, &slots(1, 1, 13)),
            fact(3, "Soul To Soul (2014 AP Hybrid SACD)", &format!("{bx}/3. Soul To Soul (1985) [SACD]"), "1985", a, &slots(1, 1, 13)),
        ];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 1, "{hints:?}");
        let h = &hints[0];
        assert_eq!(h.kind, KIND_DISCS);
        assert_eq!(h.mode, "merge", "{}", h.reason);
        // Disc 1 stays as it is; the others move.
        assert_eq!(h.disc_map.as_deref(), Some(&[(2, 2), (3, 3)][..]));
        assert!(h.reason.contains("folder order"), "{}", h.reason);
        assert!(!overlaps(h, &facts));
    }

    /// What the suggestions page works out for a hint's card.
    fn overlaps(h: &Hint, facts: &[Fact]) -> bool {
        let members: Vec<&Fact> = facts.iter().filter(|f| h.member_ids.contains(&f.id)).collect();
        let map: Option<Vec<DiscAssignView>> = h
            .disc_map
            .as_ref()
            .map(|m| m.iter().map(|&(album_id, disc_no)| DiscAssignView { album_id, disc_no }).collect());
        discs_overlap(&h.mode, &members, map.as_deref())
    }

    #[test]
    fn a_box_lists_the_halves_a_split_pair_also_claims() {
        let bx = "John Williams/Star Wars. The Ultimate Soundtrack Collection (Sony Classical 88875167301, 2016)";
        let a = &["John Williams"];
        let facts = vec![
            fact(1, "Star Wars - Episode I The Phantom Menace", &format!("{bx}/01. Episode I"), "1999", a, &slots(1, 1, 17)),
            fact(2, "Star Wars Episode II: Attack Of The Clones", &format!("{bx}/02. Episode II"), "2002", a, &slots(1, 1, 13)),
            fact(3, "Star Wars, Episode IV: A New Hope", &format!("{bx}/04. Episode IV"), "1977", a, &slots(1, 1, 13)),
            fact(4, "Star Wars, Episode IV - A New Hope (OMPS)", &format!("{bx}/04. Episode IV"), "1977", a, &slots(2, 1, 11)),
            fact(5, "Interviews with John Williams and Harrison Ford", &format!("{bx}/07. Bonus Disc"), "2016", a, &slots(11, 1, 5)),
        ];
        let hints = detect(&facts);
        let pair = hints.iter().find(|h| h.kind == KIND_SPLIT_FOLDER).expect("the Episode IV pair");
        assert_eq!(pair.member_ids, vec![3, 4]);
        let bx_hint = hints.iter().find(|h| h.kind == KIND_DISCS).expect("the box");
        assert_eq!(bx_hint.member_ids, vec![1, 2, 3, 4, 5]);
        // The halves share folder 04 — both would take disc 4 and collide,
        // so the box offers a merge with the folder numbers as a starting
        // point for the dialog's per-album disc fields.
        assert_eq!(bx_hint.mode, "merge");
        assert_eq!(bx_hint.confidence, "medium");
        assert!(bx_hint.reason.contains("overlap"), "{}", bx_hint.reason);
        let map = bx_hint.disc_map.as_ref().expect("folder numbers carried");
        assert!(map.contains(&(4, 4)), "{map:?}"); // side 2 (disc 2) → 4
        assert!(map.contains(&(5, 7)), "{map:?}"); // bonus (disc 11) → 7
        // The card leads with Match as one release for the box, not the pair.
        assert!(overlaps(bx_hint, &facts));
        assert!(!overlaps(pair, &facts));
    }

    #[test]
    fn editions_in_the_artist_root_are_versions() {
        let facts = vec![
            fact(1, "Buffalo Springfield (Mono)", "Buffalo Springfield/Buffalo Springfield (Mono)", "1966", &["Buffalo Springfield"], &slots(1, 1, 12)),
            fact(2, "Buffalo Springfield (Stereo)", "Buffalo Springfield/Buffalo Springfield (Stereo)", "1966", &["Buffalo Springfield"], &slots(1, 1, 12)),
            fact(3, "Buffalo Springfield", "Buffalo Springfield/Buffalo Springfield", "1966", &["Buffalo Springfield"], &slots(1, 1, 12)),
        ];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].kind, KIND_EDITIONS);
        assert_eq!(hints[0].mode, "versions");
        assert_eq!(hints[0].member_ids, vec![1, 2, 3]);
    }

    #[test]
    fn same_title_different_years_without_tails_is_a_possible_pairing() {
        // The scanner no longer fuses these (2026-10-19); the pairing is
        // offered as POSSIBLE — the years disagree, and So Far Gone's two
        // are in fact the EP and the mixtape.
        let facts = vec![
            fact(1, "So Far Gone", "Drake/So Far Gone (2009)", "2009", &["Drake"], &slots(1, 1, 17)),
            fact(2, "So Far Gone", "Drake/So Far Gone (2019)", "2019", &["Drake"], &slots(1, 1, 18)),
        ];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 1);
        assert_eq!((hints[0].kind.as_str(), hints[0].mode.as_str(), hints[0].confidence.as_str()), (KIND_EDITIONS, "versions", "medium"));
        assert!(hints[0].reason.contains("2009, 2019"), "{}", hints[0].reason);
    }

    /// An album with these songs, in a folder of its own.
    fn album_of(id: i64, title: &str, year: &str, songs: &[&str]) -> Fact {
        let mut f = fact(id, title, &format!("Band/{id}"), year, &["Band"], &slots(1, 1, songs.len() as i64));
        f.songs = songs.iter().map(|s| song_key(s)).collect();
        f
    }

    #[test]
    fn albums_without_a_song_in_common_are_not_editions() {
        let parts = [
            album_of(1, "Feuerfalter Part 01", "2013", &["Everybody Wants to Go", "Hashtag"]),
            album_of(2, "Feuerfalter Part 02", "2014", &["Tempelhof", "Purple Noise"]),
        ];
        assert!(detect(&parts).is_empty(), "{:?}", detect(&parts));

        // The blue one is an album of its own; the green one has an edition.
        let hints = detect(&[
            album_of(1, "Weezer", "1994", &["My Name Is Jonas", "Say It Ain't So"]),
            album_of(2, "Weezer (The Green Album)", "2001", &["Hash Pipe", "Island in the Sun", "Photograph"]),
            album_of(3, "Weezer (Deluxe Edition)", "2001", &["Hash Pipe", "Island in the Sun (Live)", "Sugar Booger"]),
        ]);
        assert_eq!(hints.len(), 1, "{hints:?}");
        assert_eq!(hints[0].member_ids, vec![2, 3]);
        assert_eq!(
            hints[0].reason,
            "Same title with edition tails “Deluxe Edition”, “The Green Album” · 2 songs in common"
        );
    }

    #[test]
    fn one_title_and_year_stays_suggested_without_a_song_in_common() {
        // It may be a set with both discs tagged disc 1.
        let hints = detect(&[
            album_of(1, "The Set", "2003", &["One", "Two"]),
            album_of(2, "The Set", "2003", &["Three", "Four"]),
        ]);
        assert_eq!(hints.len(), 1, "{hints:?}");
        assert_eq!(hints[0].reason, "Same title and year (2003) in separate folders · no songs in common");
        // Another year, and nothing says they belong together.
        let hints = detect(&[
            album_of(1, "The Set", "2003", &["One", "Two"]),
            album_of(2, "The Set", "2011", &["Three", "Four"]),
        ]);
        assert!(hints.is_empty(), "{hints:?}");
    }

    #[test]
    fn songs_compare_without_their_endings() {
        for title in ["Strobe", "Strobe (Extended Mix)", "STROBE [Live] (2015 Remaster)", "Strobe - Remastered 2009"] {
            assert_eq!(song_key(title), "strobe", "{title}");
        }
        assert_eq!(song_key("Part One - The Beginning"), norm_key("Part One - The Beginning"));
        assert_eq!(song_key("(Intro)"), "intro");
        assert_eq!(song_key("?"), "?");
        assert_eq!(song_key(" "), "");
    }

    #[test]
    fn same_title_and_year_in_separate_folders_is_likely() {
        let facts = vec![
            fact(1, "Kid A", "Radiohead/Kid A", "2000", &["Radiohead"], &slots(1, 1, 10)),
            fact(2, "Kid A", "Radiohead/Kid A [MFSL]", "2000", &["Radiohead"], &slots(1, 1, 10)),
        ];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].confidence, "high");
        assert_eq!(hints[0].mode, "versions");
    }

    #[test]
    fn same_title_on_disc_numbers_of_their_own_is_one_set() {
        // A server library's albums, no folder known for either: one title,
        // one artist, a year — and the tags put each wholly on its own disc.
        let a = &["Alexandre Desplat"];
        let set = || {
            vec![
                fact(1, "The Hallows", "srv-a", "2010", a, &slots(2, 1, 6)),
                fact(2, "The Hallows", "srv-b", "2010", a, &slots(1, 1, 26)),
            ]
        };
        let hints = detect(&set());
        assert_eq!(hints.len(), 1, "{hints:?}");
        let h = &hints[0];
        assert_eq!((h.kind.as_str(), h.mode.as_str(), h.confidence.as_str()), (KIND_DISCS, "merge", "high"));
        assert_eq!(h.member_ids, vec![1, 2]);
        assert!(h.reason.contains("disc number of its own (1, 2)"), "{}", h.reason);

        // Years that disagree: still discs by the tags, but only possible.
        let mut facts = set();
        facts[0].year = Some("2011".to_string());
        let hints = detect(&facts);
        assert_eq!((hints[0].kind.as_str(), hints[0].confidence.as_str()), (KIND_DISCS, "medium"));

        // An edition tail says editions, whatever the discs.
        let mut facts = set();
        facts[0].title = "The Hallows (Deluxe)".to_string();
        let hints = detect(&facts);
        assert_eq!(hints[0].kind, KIND_EDITIONS);

        // One of them spread over two discs is a whole album of its own.
        let mut facts = set();
        facts[1].slots.extend(slots(2, 1, 3));
        let hints = detect(&facts);
        assert_eq!(hints[0].kind, KIND_EDITIONS);
    }

    #[test]
    fn a_servers_folders_are_read_from_its_track_paths() {
        let row = |album: i64, folder: &str, path: Option<&str>| (album, folder.to_string(), path.map(str::to_string));
        let rows = vec![
            // Two disc folders of one set, kept as two albums.
            row(1, "srv-a", Some("/media/music/John Williams/Hallows (2010)/CD 1/01 Obliviate.flac")),
            row(1, "srv-a", Some("/media/music/John Williams/Hallows (2010)/CD 1/02 Snape.flac")),
            row(2, "srv-b", Some("/media/music/John Williams/Hallows (2010)/CD 2/01 Voldemort.flac")),
            // One album over two disc folders: the folder they share.
            row(3, "srv-c", Some("/media/music/2Pac/All Eyez On Me/CD1/01.flac")),
            row(3, "srv-c", Some("/media/music/2Pac/All Eyez On Me/CD2/01.flac")),
            // A Windows server's path.
            row(4, "srv-d", Some("\\media\\music\\Radiohead\\Kid A\\01.flac")),
            // A track with no path: nothing is said for its release.
            row(5, "srv-e", Some("/media/music/Drake/So Far Gone/01.flac")),
            row(5, "srv-e", None),
            // Files in folders that aren't side by side: nothing either.
            row(6, "srv-f", Some("/media/music/Mix/A/01.flac")),
            row(6, "srv-f", Some("/media/music/Other/Deep/B/01.flac")),
        ];
        let dirs = server_folders(&rows);
        let at = |album: i64, folder: &str| dirs.get(&(album, folder.to_string())).map(String::as_str);
        // From where the library's files start ("/media/music").
        assert_eq!(at(1, "srv-a"), Some("John Williams/Hallows (2010)/CD 1"));
        assert_eq!(at(2, "srv-b"), Some("John Williams/Hallows (2010)/CD 2"));
        assert_eq!(at(3, "srv-c"), Some("2Pac/All Eyez On Me"));
        assert_eq!(at(4, "srv-d"), Some("Radiohead/Kid A"));
        assert_eq!(at(5, "srv-e"), None);
        assert_eq!(at(6, "srv-f"), None);

        // Read as folders, the two disc folders are what a library of files
        // would say of them: subfolders of one album folder.
        let a = &["Alexandre Desplat"];
        let facts = vec![
            fact(1, "The Hallows", at(1, "srv-a").unwrap(), "2010", a, &slots(1, 1, 26)),
            fact(2, "The Hallows", at(2, "srv-b").unwrap(), "2010", a, &slots(2, 1, 6)),
        ];
        let hints = detect(&facts);
        assert_eq!(hints.len(), 1, "{hints:?}");
        assert_eq!((hints[0].kind.as_str(), hints[0].mode.as_str(), hints[0].confidence.as_str()), (KIND_DISCS, "merge", "high"));
        assert!(hints[0].reason.contains("inside one album folder"), "{}", hints[0].reason);
    }

    #[test]
    fn different_musicbrainz_groups_are_never_paired() {
        let mut a = fact(1, "Thriller (Deluxe)", "MJ/Thriller (Deluxe)", "1982", &["Michael Jackson"], &slots(1, 1, 9));
        let mut b = fact(2, "Thriller", "MJ/Thriller", "1982", &["Michael Jackson"], &slots(1, 1, 9));
        a.group = Some("g1".to_string());
        b.group = Some("g2".to_string());
        assert!(detect(&[a, b]).is_empty());
    }

    #[test]
    fn key_is_the_member_set() {
        let a = detect(&[
            fact(5, "X (CD1)", "a/x", "", &["A"], &slots(1, 1, 2)),
            fact(9, "X (CD2)", "a/x", "", &["A"], &slots(2, 1, 2)),
        ]);
        let b = detect(&[
            fact(9, "X (CD2)", "a/x", "", &["A"], &slots(2, 1, 2)),
            fact(5, "X (CD1)", "a/x", "", &["A"], &slots(1, 1, 2)),
        ]);
        assert_eq!(a[0].key, b[0].key);
    }
}
