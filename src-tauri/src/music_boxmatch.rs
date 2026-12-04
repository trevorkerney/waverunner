//! Match-driven combine: a set of albums that are really ONE MusicBrainz
//! release (a box ripped per disc, an album split by its tags) is placed
//! onto that release's media track by track — the release is the template,
//! and the disc and track numbers fall out of it instead of being guessed
//! from folder order or typed by hand (user's ask, 2026-10-18).
//!
//! Pure: the caller (music_mb::plan_release_match) fetches the release and
//! loads the tracks, and hands over the matcher's own two witnesses — the
//! loose title check and the length window — so a plan here pairs exactly
//! what the pin will pair afterwards.
//!
//! The album is the unit. Each (album, own disc) part is placed on the
//! medium where most of its tracks find a free slot by title and length;
//! leftovers try the media after it, in order (one disc ripped as 1–24
//! across two media). Slots are claimed once, so two fragments of one disc
//! fill it between them and a duplicate title on another disc is resolved
//! by the album staying together.

use std::collections::{HashMap, HashSet};

/// One of our tracks, as the solver sees it.
pub(crate) struct OurTrack {
    pub id: i64,
    pub album_id: i64,
    pub title: String,
    pub runtime_secs: Option<i64>,
    /// Tag disc and number (untagged = 1 / 0): only used to keep an album's
    /// own discs apart and to order tracks within a part.
    pub disc: i64,
    pub number: i64,
    /// The MusicBrainz recordings AcoustID says this track IS (acoustid.rs)
    /// — the identity witness: a slot whose recording is among them pairs
    /// whatever the title and length say. Empty when unprinted or unknown.
    pub recordings: Vec<String>,
}

/// One slot of the release: a medium's track.
pub(crate) struct Slot {
    pub disc: i64,
    pub position: i64,
    pub title: String,
    pub length_ms: Option<i64>,
    /// The slot's recording id, for the identity witness.
    pub recording_id: Option<String>,
}

/// The identity witness: our track's prints name the slot's recording.
fn identity(t: &OurTrack, s: &Slot) -> bool {
    s.recording_id.as_ref().is_some_and(|r| t.recordings.iter().any(|x| x == r))
}

pub(crate) struct Placement {
    pub track_id: i64,
    pub disc: i64,
    pub position: i64,
    pub mb_title: String,
    /// Placed by the second pass — by length alone, on the one slot left
    /// for it on its album's medium (the title drifted: "(Love Theme from
    /// Attack of the Clones)" against MB's "(…Star Wars: Episode II)").
    /// The pin won't pair such a track on its own; the caller confirms it
    /// at its slot afterwards, as Accept does on the differ page.
    pub likely: bool,
}

pub(crate) struct Unplaced {
    pub track_id: i64,
    pub reason: String,
}

pub(crate) struct Plan {
    pub placements: Vec<Placement>,
    pub unplaced: Vec<Unplaced>,
}

/// The witnesses, borrowed from the matcher: does our title loosely match
/// MB's, and is the file's runtime within the window of MB's length (None
/// when either side has no length — which passes). `delta` ranks candidates
/// that both pass.
pub(crate) struct Witnesses<'a> {
    pub titles_match: &'a dyn Fn(&str, &str) -> bool,
    pub length_vetoes: &'a dyn Fn(Option<i64>, Option<i64>) -> bool,
    /// Within the tight window (5s) — the second pass's one witness.
    pub length_agrees: &'a dyn Fn(Option<i64>, Option<i64>) -> bool,
    pub length_delta_ms: &'a dyn Fn(Option<i64>, Option<i64>) -> Option<i64>,
}

pub(crate) fn solve(ours: &[OurTrack], slots: &[Slot], w: &Witnesses<'_>) -> Plan {
    // Candidate slots per track: identity, or both of the other witnesses.
    let candidates: HashMap<i64, Vec<usize>> = ours
        .iter()
        .map(|t| {
            let c: Vec<usize> = slots
                .iter()
                .enumerate()
                .filter(|(_, s)| {
                    identity(t, s)
                        || ((w.titles_match)(&t.title, &s.title) && !(w.length_vetoes)(t.runtime_secs, s.length_ms))
                })
                .map(|(i, _)| i)
                .collect();
            (t.id, c)
        })
        .collect();
    let media: Vec<i64> = {
        let mut m: Vec<i64> = slots.iter().map(|s| s.disc).collect::<HashSet<_>>().into_iter().collect();
        m.sort_unstable();
        m
    };

    // Parts: (album, own disc), biggest first — the most constrained claim
    // their medium before a two-track fragment can wander onto it.
    let mut parts: HashMap<(i64, i64), Vec<&OurTrack>> = HashMap::new();
    for t in ours {
        parts.entry((t.album_id, t.disc)).or_default().push(t);
    }
    let mut order: Vec<((i64, i64), Vec<&OurTrack>)> = parts.into_iter().collect();
    for (_, tracks) in order.iter_mut() {
        tracks.sort_by_key(|t| (t.number, t.id));
    }
    order.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));

    let mut taken: HashSet<usize> = HashSet::new();
    let mut placements = Vec::new();
    let mut unplaced = Vec::new();

    for (_, tracks) in order {
        // The medium where most of the part's tracks have a free slot.
        let free_on = |m: i64, taken: &HashSet<usize>| -> usize {
            tracks
                .iter()
                .filter(|t| candidates[&t.id].iter().any(|&i| slots[i].disc == m && !taken.contains(&i)))
                .count()
        };
        let best = media
            .iter()
            .map(|&m| (free_on(m, &taken), m))
            .max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)))
            .filter(|(n, _)| *n > 0)
            .map(|(_, m)| m);
        let Some(first_medium) = best else {
            for t in &tracks {
                unplaced.push(Unplaced {
                    track_id: t.id,
                    reason: if candidates[&t.id].is_empty() {
                        "no track of the release matches it by title and length".to_string()
                    } else {
                        "its only matches are on media already filled by other albums".to_string()
                    },
                });
            }
            continue;
        };
        // Place on that medium, then let leftovers run on to the media after
        // it (in order) while they keep landing.
        let mut pending: Vec<&OurTrack> = tracks.clone();
        let mut medium = first_medium;
        loop {
            let mut rest = Vec::new();
            for t in pending {
                let pick = candidates[&t.id]
                    .iter()
                    .copied()
                    .filter(|&i| slots[i].disc == medium && !taken.contains(&i))
                    .min_by_key(|&i| {
                        let delta = (w.length_delta_ms)(t.runtime_secs, slots[i].length_ms).unwrap_or(i64::MAX / 2);
                        // The slot the prints name wins over any lookalike.
                        (!identity(t, &slots[i]), delta, (slots[i].position - t.number).abs())
                    });
                match pick {
                    Some(i) => {
                        taken.insert(i);
                        placements.push(Placement {
                            track_id: t.id,
                            disc: slots[i].disc,
                            position: slots[i].position,
                            mb_title: slots[i].title.clone(),
                            likely: false,
                        });
                    }
                    None => rest.push(t),
                }
            }
            if rest.is_empty() {
                break;
            }
            let next = media.iter().copied().find(|&m| m > medium);
            match next {
                Some(m) if rest.iter().any(|t| candidates[&t.id].iter().any(|&i| slots[i].disc == m && !taken.contains(&i))) => {
                    medium = m;
                    pending = rest;
                }
                _ => {
                    for t in rest {
                        let on_medium = candidates[&t.id].iter().any(|&i| slots[i].disc == medium);
                        unplaced.push(Unplaced {
                            track_id: t.id,
                            reason: if candidates[&t.id].is_empty() {
                                "no track of the release matches it by title and length".to_string()
                            } else if on_medium {
                                format!("its match on disc {medium} is already taken")
                            } else {
                                format!("nothing on disc {medium} matches it by title and length")
                            },
                        });
                    }
                    break;
                }
            }
        }
    }
    // Second pass, lower confidence (user's call, 2026-10-19): a miss whose
    // album already sits on a medium, when that medium (or media) has
    // exactly ONE free slot its length agrees with — or exactly one free
    // slot at all that its length doesn't veto — takes it. Two possible
    // slots, or none, and it stays a miss for the user to place.
    let mut media_of_album: HashMap<i64, Vec<i64>> = HashMap::new();
    let album_of: HashMap<i64, i64> = ours.iter().map(|t| (t.id, t.album_id)).collect();
    for p in &placements {
        let m = media_of_album.entry(album_of[&p.track_id]).or_default();
        if !m.contains(&p.disc) {
            m.push(p.disc);
        }
    }
    let by_id: HashMap<i64, &OurTrack> = ours.iter().map(|t| (t.id, t)).collect();
    let mut still = Vec::with_capacity(unplaced.len());
    for u in unplaced {
        let t = by_id[&u.track_id];
        let Some(media) = media_of_album.get(&t.album_id) else {
            still.push(u);
            continue;
        };
        let free: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter(|(i, s)| media.contains(&s.disc) && !taken.contains(i) && !(w.length_vetoes)(t.runtime_secs, s.length_ms))
            .map(|(i, _)| i)
            .collect();
        let close: Vec<usize> = free.iter().copied().filter(|&i| (w.length_agrees)(t.runtime_secs, slots[i].length_ms)).collect();
        let pick = if close.len() == 1 {
            Some(close[0])
        } else if close.is_empty() && free.len() == 1 {
            Some(free[0])
        } else {
            None
        };
        match pick {
            Some(i) => {
                taken.insert(i);
                placements.push(Placement {
                    track_id: t.id,
                    disc: slots[i].disc,
                    position: slots[i].position,
                    mb_title: slots[i].title.clone(),
                    likely: true,
                });
            }
            None => still.push(u),
        }
    }
    placements.sort_by_key(|p| (p.disc, p.position));
    Plan { placements, unplaced: still }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(a: &str, b: &str) -> bool {
        let n = |s: &str| s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect::<String>();
        n(a) == n(b)
    }
    fn vetoes(r: Option<i64>, l: Option<i64>) -> bool {
        matches!((r, l), (Some(r), Some(l)) if (r * 1000 - l).abs() > 15000)
    }
    fn delta(r: Option<i64>, l: Option<i64>) -> Option<i64> {
        match (r, l) {
            (Some(r), Some(l)) => Some((r * 1000 - l).abs()),
            _ => None,
        }
    }
    fn agrees(r: Option<i64>, l: Option<i64>) -> bool {
        !matches!((r, l), (Some(r), Some(l)) if (r * 1000 - l).abs() > 5000)
    }
    fn w<'a>(t: &'a dyn Fn(&str, &str) -> bool, v: &'a dyn Fn(Option<i64>, Option<i64>) -> bool, d: &'a dyn Fn(Option<i64>, Option<i64>) -> Option<i64>) -> Witnesses<'a> {
        Witnesses { titles_match: t, length_vetoes: v, length_agrees: &agrees, length_delta_ms: d }
    }
    fn our(id: i64, album: i64, title: &str, secs: i64, disc: i64, number: i64) -> OurTrack {
        OurTrack { id, album_id: album, title: title.to_string(), runtime_secs: Some(secs), disc, number, recordings: Vec::new() }
    }
    fn slot(disc: i64, position: i64, title: &str, secs: i64) -> Slot {
        Slot { disc, position, title: title.to_string(), length_ms: Some(secs * 1000), recording_id: None }
    }

    #[test]
    fn the_prints_pair_a_track_the_title_and_length_would_refuse() {
        // Our file is titled nothing like MB's slot and runs 40s longer
        // (a different edit), but AcoustID says it IS that recording.
        let mut slots = vec![slot(1, 1, "Opening", 100), slot(1, 2, "Closing", 300)];
        slots[1].recording_id = Some("rec-closing".to_string());
        let mut ours = vec![our(1, 1, "Opening", 100, 1, 1), our(2, 1, "Track 02", 340, 1, 2)];
        ours[1].recordings = vec!["rec-closing".to_string()];
        let plan = solve(&ours, &slots, &w(&titles, &vetoes, &delta));
        assert!(plan.unplaced.is_empty());
        let p = plan.placements.iter().find(|p| p.track_id == 2).unwrap();
        assert_eq!((p.disc, p.position, p.likely), (1, 2, false));
    }

    #[test]
    fn the_prints_pick_between_two_same_titled_slots() {
        // "Intro" opens discs 1 and 2 at the same length; the print names
        // disc 2's recording.
        let mut slots = vec![slot(1, 1, "Intro", 60), slot(2, 1, "Intro", 60), slot(2, 2, "Song", 200)];
        slots[1].recording_id = Some("rec-intro-2".to_string());
        slots[0].recording_id = Some("rec-intro-1".to_string());
        let mut ours = vec![our(1, 9, "Intro", 60, 1, 1), our(2, 9, "Song", 200, 1, 2)];
        ours[0].recordings = vec!["rec-intro-2".to_string()];
        let plan = solve(&ours, &slots, &w(&titles, &vetoes, &delta));
        assert!(plan.unplaced.is_empty());
        assert!(plan.placements.iter().all(|p| p.disc == 2));
    }

    #[test]
    fn two_halves_of_a_box_land_on_their_own_media() {
        // Episode IV ripped as two albums, both tagged disc 1; the release
        // has them as media 5 and 6 (media 1–4 belong to other episodes).
        let slots = vec![
            slot(1, 1, "Main Title", 300),
            slot(5, 1, "20th Century Fox Fanfare", 22),
            slot(5, 2, "Main Title / Rebel Blockade Runner", 130),
            slot(6, 1, "The Battle of Yavin", 540),
            slot(6, 2, "The Throne Room / End Title", 330),
        ];
        let ours = vec![
            our(10, 1, "20th Century Fox Fanfare", 22, 1, 1),
            our(11, 1, "Main Title / Rebel Blockade Runner", 131, 1, 2),
            our(20, 2, "The Battle of Yavin", 539, 1, 1),
            our(21, 2, "The Throne Room / End Title", 331, 1, 2),
        ];
        let plan = solve(&ours, &slots, &w(&titles, &vetoes, &delta));
        assert!(plan.unplaced.is_empty());
        let disc_of = |id: i64| plan.placements.iter().find(|p| p.track_id == id).unwrap().disc;
        assert_eq!((disc_of(10), disc_of(11)), (5, 5));
        assert_eq!((disc_of(20), disc_of(21)), (6, 6));
    }

    #[test]
    fn fragments_of_one_disc_fill_it_between_them() {
        let slots = vec![slot(1, 1, "A", 100), slot(1, 2, "B", 100), slot(1, 3, "C", 100)];
        let ours = vec![our(1, 7, "A", 100, 1, 1), our(2, 8, "B", 100, 1, 2), our(3, 9, "C", 100, 1, 3)];
        let plan = solve(&ours, &slots, &w(&titles, &vetoes, &delta));
        assert!(plan.unplaced.is_empty());
        assert!(plan.placements.iter().all(|p| p.disc == 1));
        let pos: Vec<i64> = plan.placements.iter().map(|p| p.position).collect();
        assert_eq!(pos, vec![1, 2, 3]);
    }

    #[test]
    fn a_duplicate_title_is_settled_by_length_and_album_cohesion() {
        // "Main Title" on discs 1 and 3; our album is disc 3's by its other
        // track, and its "Main Title" runtime fits disc 3's.
        let slots = vec![
            slot(1, 1, "Main Title", 300),
            slot(3, 1, "Main Title", 95),
            slot(3, 2, "Duel of the Fates", 255),
        ];
        let ours = vec![our(1, 4, "Main Title", 96, 1, 1), our(2, 4, "Duel of the Fates", 254, 1, 2)];
        let plan = solve(&ours, &slots, &w(&titles, &vetoes, &delta));
        assert!(plan.unplaced.is_empty());
        assert!(plan.placements.iter().all(|p| p.disc == 3));
    }

    #[test]
    fn one_tagged_disc_spanning_two_media_runs_on() {
        let slots = vec![slot(1, 1, "A", 100), slot(1, 2, "B", 100), slot(2, 1, "C", 100), slot(2, 2, "D", 100)];
        let ours = vec![
            our(1, 1, "A", 100, 1, 1),
            our(2, 1, "B", 100, 1, 2),
            our(3, 1, "C", 100, 1, 3),
            our(4, 1, "D", 100, 1, 4),
        ];
        let plan = solve(&ours, &slots, &w(&titles, &vetoes, &delta));
        assert!(plan.unplaced.is_empty());
        let disc_of = |id: i64| plan.placements.iter().find(|p| p.track_id == id).unwrap().disc;
        assert_eq!([disc_of(1), disc_of(2), disc_of(3), disc_of(4)], [1, 1, 2, 2]);
    }

    #[test]
    fn a_track_the_release_lacks_is_reported_not_guessed() {
        let slots = vec![slot(1, 1, "A", 100), slot(1, 2, "B", 100)];
        let ours = vec![our(1, 1, "A", 100, 1, 1), our(2, 1, "Bonus Remix", 200, 1, 2)];
        let plan = solve(&ours, &slots, &w(&titles, &vetoes, &delta));
        assert_eq!(plan.placements.len(), 1);
        assert_eq!(plan.unplaced.len(), 1);
        assert_eq!(plan.unplaced[0].track_id, 2);
        assert!(plan.unplaced[0].reason.contains("no track of the release"));
    }

    #[test]
    fn a_drifted_title_takes_the_one_slot_left_on_its_disc_as_likely() {
        // The album sits on disc 2 by its other tracks; "Across the Stars"
        // is spelled differently on MB, but it's the only slot left there
        // and the lengths agree.
        let slots = vec![
            slot(2, 1, "Zam the Assassin", 300),
            slot(2, 2, "Across the Stars (Love Theme from Star Wars: Episode II)", 333),
            slot(3, 1, "Battle of the Heroes", 230),
        ];
        let ours = vec![
            our(1, 2, "Zam the Assassin", 300, 1, 1),
            our(2, 2, "Across The Stars (Love Theme from Attack Of The Clones)", 333, 1, 2),
        ];
        let plan = solve(&ours, &slots, &w(&titles, &vetoes, &delta));
        assert!(plan.unplaced.is_empty());
        let p = plan.placements.iter().find(|p| p.track_id == 2).unwrap();
        assert_eq!((p.disc, p.position, p.likely), (2, 2, true));
        assert!(!plan.placements.iter().find(|p| p.track_id == 1).unwrap().likely);
    }

    #[test]
    fn two_possible_slots_stay_a_miss() {
        let slots = vec![slot(1, 1, "A", 100), slot(1, 2, "X", 200), slot(1, 3, "Y", 200)];
        let ours = vec![our(1, 1, "A", 100, 1, 1), our(2, 1, "Something Else", 200, 1, 2)];
        let plan = solve(&ours, &slots, &w(&titles, &vetoes, &delta));
        assert_eq!(plan.unplaced.len(), 1);
        assert_eq!(plan.unplaced[0].track_id, 2);
    }

    #[test]
    fn a_length_veto_keeps_a_same_titled_track_off() {
        let slots = vec![slot(1, 1, "Intro", 60)];
        let ours = vec![our(1, 1, "Intro", 400, 1, 1)];
        let plan = solve(&ours, &slots, &w(&titles, &vetoes, &delta));
        assert!(plan.placements.is_empty());
        assert_eq!(plan.unplaced.len(), 1);
    }
}
