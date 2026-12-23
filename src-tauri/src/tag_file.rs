//! Putting changed tags into an audio file without ever risking its audio.
//!
//! The new file is built in memory and compared with the original: the sound
//! has to be the same, byte for byte as a player would read it. Only then
//! does it go to disk, as a copy beside the original that is swapped in.
//! So a fault in the tag library, a crash or a full disk costs the write,
//! never the file.
//!
//! lofty 0.22 has two such faults with FLAC. In a file whose metadata doesn't
//! end in a PADDING block it overwrites an unrelated byte (a size used as a
//! position), and with no padding asked for it loses the mark that ends the
//! metadata. `end_in_padding` hands it only the shape it gets right.

use std::io::{Cursor, Seek};
use std::path::Path;

use lofty::config::WriteOptions;
use lofty::file::{FileType, TaggedFileExt};
use lofty::id3::v2::Id3v2Tag;
use lofty::probe::Probe;
use lofty::tag::{Tag, TagExt, TagType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::probe::Hint;

/// Change a file's tags. Nothing is left behind on failure, and the file is
/// then exactly as it was.
pub(crate) fn edit_tags(abs: &Path, edit: impl FnOnce(&mut Tag)) -> Result<(), String> {
    let original = std::fs::read(abs).map_err(|e| format!("couldn't be read: {e}"))?;
    // The readers and writers under this can panic on a malformed file; that
    // is one file's failure, not the end of the whole write.
    let changed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rewritten(&original, abs, edit)))
        .unwrap_or_else(|_| Err("its tags couldn't be rewritten (the file may be damaged)".to_string()))?;
    drop(original);
    swap_in(abs, &changed)
}

/// The file's bytes with its tags changed, checked against the original.
fn rewritten(original: &[u8], path: &Path, edit: impl FnOnce(&mut Tag)) -> Result<Vec<u8>, String> {
    let kind = FileType::from_path(path).ok_or("not a kind of file whose tags can be written")?;
    let mut bytes = original.to_vec();
    if kind == FileType::Flac {
        end_in_padding(&mut bytes)?;
    }
    let mut file = Cursor::new(bytes);
    let mut tagged = Probe::with_file_type(&mut file, kind).read().map_err(|e| e.to_string())?;
    if tagged.primary_tag_mut().is_none() {
        let tt = tagged.primary_tag_type();
        tagged.insert_tag(Tag::new(tt));
    }
    edit(tagged.primary_tag_mut().expect("tag just ensured"));
    for tag in tagged.tags() {
        file.rewind().map_err(|e| e.to_string())?;
        // ID3 goes by its own type: saved as a generic tag, lofty drops a
        // MusicBrainz recording id the file already had, and the language
        // and label of its comments.
        let saved = if tag.tag_type() == TagType::Id3v2 {
            Id3v2Tag::from(tag.clone()).save_to(&mut file, WriteOptions::default())
        } else {
            tag.save_to(&mut file, WriteOptions::default())
        };
        saved.map_err(|e| format!("tag write failed: {e}"))?;
    }
    let bytes = file.into_inner();

    let same = if kind == FileType::Flac {
        same_flac(original, &bytes)
    } else {
        let before = sound_of(original, path)
            .ok_or("not written: waverunner can't check this kind of file's audio afterwards")?;
        sound_of(&bytes, path) == Some(before)
    };
    if !same {
        return Err("not written: the audio wouldn't have come through unchanged".to_string());
    }
    Ok(bytes)
}

/// Copy → fill → rename. The copy (rather than a new file) keeps the
/// original's attributes; the original is never open for writing.
fn swap_in(abs: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let dir = abs.parent().ok_or("Invalid file path")?;
    let name = abs.file_name().ok_or("Invalid file path")?.to_string_lossy().to_string();
    let tmp = dir.join(format!(".wr-tmp-{name}"));
    let bak = dir.join(format!(".wr-bak-{name}"));

    let filled = (|| -> std::io::Result<()> {
        std::fs::copy(abs, &tmp)?;
        let mut f = std::fs::OpenOptions::new().write(true).truncate(true).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    if let Err(e) = filled {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("copy failed: {e}"));
    }
    if let Err(e) = std::fs::rename(abs, &bak) {
        // The file is in use (playing, being fingerprinted) or locked: it
        // stays as it is, and the copy goes.
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("backup failed: {e}"));
    }
    if let Err(e) = std::fs::rename(&tmp, abs) {
        let _ = std::fs::rename(&bak, abs);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("swap failed (original restored): {e}"));
    }
    let _ = std::fs::remove_file(&bak);
    Ok(())
}

// ---------------------------------------------------------------------------
// FLAC
// ---------------------------------------------------------------------------

const PADDING: u8 = 1;
const COMMENTS: u8 = 4;
const PICTURE: u8 = 6;

struct Block {
    kind: u8,
    start: usize,
    end: usize,
}

/// A FLAC's metadata blocks, in order. None = not a well-formed chain.
fn flac_blocks(b: &[u8]) -> Option<Vec<Block>> {
    if !b.starts_with(b"fLaC") {
        return None;
    }
    let mut out = Vec::new();
    let mut at = 4usize;
    loop {
        let head = b.get(at..at + 4)?;
        let end = at + 4 + u32::from_be_bytes([0, head[1], head[2], head[3]]) as usize;
        if end > b.len() {
            return None;
        }
        out.push(Block { kind: head[0] & 0x7F, start: at, end });
        if head[0] & 0x80 != 0 {
            return Some(out);
        }
        at = end;
    }
}

/// Make PADDING the last metadata block, if it isn't already.
fn end_in_padding(b: &mut Vec<u8>) -> Result<(), String> {
    let blocks = flac_blocks(b).ok_or("not written: its FLAC header isn't laid out normally")?;
    let last = blocks.last().expect("a chain has a last block");
    if last.kind == PADDING {
        return Ok(());
    }
    let (start, end) = (last.start, last.end);
    b[start] &= 0x7F;
    let mut padding = vec![0u8; 4 + 1024];
    padding[..4].copy_from_slice(&[0x80 | PADDING, 0, 4, 0]);
    b.splice(end..end, padding);
    Ok(())
}

/// Everything but comments, pictures and padding is byte for byte the same,
/// there is one comment block, and no picture went missing.
fn same_flac(before: &[u8], after: &[u8]) -> bool {
    let (Some(a), Some(b)) = (flac_blocks(before), flac_blocks(after)) else { return false };
    let count = |blocks: &[Block], kind: u8| blocks.iter().filter(|x| x.kind == kind).count();
    fn kept<'a>(blocks: &[Block], bytes: &'a [u8]) -> Vec<(u8, &'a [u8])> {
        blocks
            .iter()
            .filter(|x| !matches!(x.kind, PADDING | COMMENTS | PICTURE))
            .map(|x| (x.kind, &bytes[x.start + 4..x.end]))
            .collect()
    }
    let sound = |blocks: &[Block]| blocks.last().map_or(0, |x| x.end);
    kept(&a, before) == kept(&b, after)
        && count(&b, COMMENTS) <= 1
        && count(&a, PICTURE) == count(&b, PICTURE)
        && before[sound(&a)..] == after[sound(&b)..]
}

// ---------------------------------------------------------------------------
// Everything else
// ---------------------------------------------------------------------------

/// The encoded audio as a player finds it: how many packets, and a hash of
/// them all. Read through the container, so an index pointing at the wrong
/// place (MP4) shows up as different sound. None = can't be read.
fn sound_of(bytes: &[u8], path: &Path) -> Option<(u64, u64)> {
    let source = MediaSourceStream::new(Box::new(Cursor::new(bytes.to_vec())), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .format(&hint, source, &Default::default(), &Default::default())
        .ok()?
        .format;
    let mut hash = xxhash_rust::xxh3::Xxh3::new();
    let mut packets = 0u64;
    while let Ok(p) = format.next_packet() {
        hash.update(&(p.data.len() as u64).to_le_bytes());
        hash.update(&p.data);
        packets += 1;
    }
    (packets > 0).then(|| (packets, hash.digest()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lofty::tag::{Accessor, ItemKey};

    fn block(kind: u8, last: bool, content: &[u8]) -> Vec<u8> {
        let mut out = vec![kind | if last { 0x80 } else { 0 }];
        out.extend(&(content.len() as u32).to_be_bytes()[1..]);
        out.extend(content);
        out
    }

    fn comments(items: &[&str]) -> Vec<u8> {
        let mut out = 4u32.to_le_bytes().to_vec();
        out.extend(b"test");
        out.extend((items.len() as u32).to_le_bytes());
        for i in items {
            out.extend((i.len() as u32).to_le_bytes());
            out.extend(i.as_bytes());
        }
        out
    }

    fn stream_info() -> Vec<u8> {
        let mut out = vec![0x10, 0x00, 0x10, 0x00, 0, 0, 0, 0, 0, 0];
        out.extend([0x0A, 0xC4, 0x42, 0xF0, 0x00, 0x00, 0xAC, 0x44]);
        out.extend([7u8; 16]);
        out
    }

    fn flac(blocks: &[(u8, Vec<u8>)]) -> Vec<u8> {
        let mut out = b"fLaC".to_vec();
        for (i, (kind, content)) in blocks.iter().enumerate() {
            out.extend(block(*kind, i + 1 == blocks.len(), content));
        }
        out.extend((0..5000u32).map(|n| (n * 31 % 251) as u8)); // stands in for the audio
        out
    }

    /// Every order of blocks a real FLAC comes in, padding last or not.
    #[test]
    fn a_flac_comes_through_whatever_its_last_block() {
        let info = || (0u8, stream_info());
        let seek = || (3u8, (0..180u8).collect::<Vec<u8>>());
        let app = || (2u8, b"riffsome application data".to_vec());
        let notes = || (COMMENTS, comments(&["TITLE=Old", "MYOWNTAG=keep me", "ARTIST=A"]));
        let pad = |n: usize| (PADDING, vec![0u8; n]);
        for shape in [
            vec![info()],
            vec![info(), notes()],
            vec![info(), seek(), notes()],
            vec![info(), notes(), seek()],
            vec![info(), seek(), notes(), app()],
            vec![info(), notes(), pad(40)],
            vec![info(), notes(), pad(40), seek()],
            vec![info(), pad(9), seek(), notes(), pad(0)],
        ] {
            let kinds: Vec<u8> = shape.iter().map(|(k, _)| *k).collect();
            let before = flac(&shape);
            let path = Path::new("x.flac");
            let mut after = before.clone();
            // Longer, shorter, then the same again.
            for title in ["A much longer title than the one that was there", "T", "T"] {
                after = rewritten(&after, path, |t| t.set_title(title.to_string())).unwrap_or_else(|e| panic!("{kinds:?}: {e}"));
                assert!(same_flac(&before, &after), "{kinds:?}");
                let text = String::from_utf8_lossy(&after).to_string();
                assert!(text.contains(&format!("TITLE={title}")), "{kinds:?}");
                assert!(!text.contains("TITLE=Old"), "{kinds:?}");
                assert_eq!(text.contains("MYOWNTAG=keep me"), kinds.contains(&COMMENTS), "{kinds:?}");
            }
        }
    }

    #[test]
    fn damage_is_noticed() {
        let before = flac(&[(0, stream_info()), (3, vec![5; 90]), (COMMENTS, comments(&["TITLE=Old"])), (PADDING, vec![0; 8])]);
        assert!(same_flac(&before, &before));
        let seek_byte = 4 + 4 + 34 + 4 + 10;
        for at in [20, seek_byte, before.len() - 1, before.len() - 4999] {
            let mut bad = before.clone();
            bad[at] ^= 1;
            assert!(!same_flac(&before, &bad), "byte {at}");
        }
        // The end-of-metadata mark gone, and a byte of audio short.
        let mut unmarked = before.clone();
        let last = flac_blocks(&before).unwrap().last().unwrap().start;
        unmarked[last] &= 0x7F;
        assert!(!same_flac(&before, &unmarked));
        assert!(!same_flac(&before, &before[..before.len() - 1]));
    }

    #[test]
    fn a_file_that_cant_be_written_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("wr-tagfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.flac");
        // An ID3 tag in front of the FLAC, which FLAC files shouldn't have.
        let mut bytes = b"ID3\x04\x00\x00\x00\x00\x00\x00".to_vec();
        bytes.extend(flac(&[(0, stream_info())]));
        std::fs::write(&path, &bytes).unwrap();
        assert!(edit_tags(&path, |t| t.set_title("x".into())).is_err());
        std::fs::write(&path, flac(&[(0, stream_info())])).unwrap();
        let good = std::fs::read(&path).unwrap();
        // A panic part-way is that file's failure and nothing more.
        assert!(edit_tags(&path, |_| panic!("on purpose")).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), good);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no working copies left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Changing an MP3's title leaves every other frame as it was, the ones
    /// waverunner has no idea about included.
    #[test]
    fn an_mp3_keeps_its_other_frames() {
        use lofty::config::ParseOptions;
        use lofty::file::AudioFile;
        use lofty::id3::v2::{
            BinaryFrame, CommentFrame, ExtendedTextFrame, Frame, FrameId, UniqueFileIdentifierFrame,
        };
        use lofty::TextEncoding::UTF8;
        let mut frame = vec![0xFF, 0xFB, 0x90, 0x00];
        frame.resize(417, 0);
        let mut file = Cursor::new(frame.repeat(38));

        let binary = |id: &'static str, data: &[u8]| {
            Frame::Binary(BinaryFrame::new(FrameId::new(id).unwrap(), data.to_vec()))
        };
        let mut tag = Id3v2Tag::new();
        tag.set_title("Old".into());
        tag.set_artist("A & B".into());
        tag.set_track(3);
        tag.set_track_total(12);
        tag.insert(Frame::Comment(CommentFrame::new(UTF8, *b"deu", "Notiz".into(), "Hallo".into())));
        tag.insert(Frame::UserText(ExtendedTextFrame::new(UTF8, "MYOWNTAG".to_string(), "keep me".to_string())));
        tag.insert(Frame::UserText(ExtendedTextFrame::new(UTF8, "ARTISTS".to_string(), "A\0B".to_string())));
        tag.insert(Frame::UniqueFileIdentifier(UniqueFileIdentifierFrame::new(
            "http://musicbrainz.org".into(),
            b"22222222-2222-2222-2222-222222222222".to_vec(),
        )));
        tag.insert(Frame::UniqueFileIdentifier(UniqueFileIdentifierFrame::new("someone else".into(), b"1".to_vec())));
        tag.insert(binary("GEOB", &[0, 1, 2, 3]));
        tag.save_to(&mut file, WriteOptions::default()).unwrap();
        let before = file.into_inner();

        let frames = |bytes: &[u8]| {
            let f = lofty::mpeg::MpegFile::read_from(&mut Cursor::new(bytes), ParseOptions::new()).unwrap();
            let mut out: Vec<String> = f
                .id3v2()
                .unwrap()
                .into_iter()
                .map(|f| format!("{f:?}"))
                .filter(|f| !f.contains("TIT2"))
                .collect();
            out.sort();
            out
        };
        assert_eq!(frames(&before).len(), 8);
        let after = rewritten(&before, Path::new("x.mp3"), |t| t.set_title("New".into())).unwrap();
        assert_eq!(frames(&after), frames(&before));
        let read = Probe::with_file_type(Cursor::new(after), FileType::Mpeg).read().unwrap();
        assert_eq!(read.primary_tag().unwrap().title().as_deref(), Some("New"));
    }

    /// Someone's own files, in memory only: nothing is written anywhere.
    /// WR_FILES=<text file, one path per line> cargo test --lib real_files -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_files() {
        let (mut fine, mut unpadded) = (0, 0);
        for line in std::fs::read_to_string(std::env::var("WR_FILES").unwrap()).unwrap().lines() {
            let path = Path::new(line);
            let bytes = std::fs::read(path).unwrap();
            if flac_blocks(&bytes).is_some_and(|b| b.last().unwrap().kind != PADDING) {
                unpadded += 1;
            }
            match rewritten(&bytes, path, |t| t.set_album("A title of another length entirely".into())) {
                Ok(_) => fine += 1,
                Err(e) => println!("{line}: {e}"),
            }
        }
        println!("{fine} fine; {unpadded} FLACs didn't end in padding");
    }

    /// Real files of every kind, made and decoded by ffmpeg: the decoded
    /// sound is the same before and after, twice over.
    /// cargo test --lib every_kind_of_file -- --ignored --nocapture
    #[test]
    #[ignore]
    fn every_kind_of_file() {
        let dir = std::env::temp_dir().join(format!("wr-tagkinds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ffmpeg = |args: &[&str]| {
            let out = std::process::Command::new("ffmpeg").args(["-v", "error", "-y"]).args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        let source = dir.join("source.wav");
        let source = source.to_str().unwrap();
        ffmpeg(&["-f", "lavfi", "-i", "sine=frequency=300:beep_factor=4:duration=4", "-ac", "2", source]);
        let decoded = |p: &Path| ffmpeg(&["-i", p.to_str().unwrap(), "-map", "0:a", "-f", "md5", "-"]);

        let mut wrong = Vec::new();
        let kinds: &[(&str, &[&str])] = &[
            ("tagged.flac", &["-c:a", "flac", "-metadata", "title=Old"]),
            ("bare.flac", &["-c:a", "flac", "-fflags", "+bitexact"]),
            ("tagged.mp3", &["-c:a", "libmp3lame", "-metadata", "title=Old"]),
            ("bare.mp3", &["-c:a", "libmp3lame", "-id3v2_version", "0"]),
            ("aac.m4a", &["-c:a", "aac", "-metadata", "title=Old"]),
            ("aac-faststart.m4a", &["-c:a", "aac", "-movflags", "+faststart", "-metadata", "title=Old"]),
            ("aac-bare-faststart.m4a", &["-c:a", "aac", "-movflags", "+faststart", "-map_metadata", "-1", "-fflags", "+bitexact"]),
            ("alac.m4a", &["-c:a", "alac", "-metadata", "title=Old"]),
            ("alac-faststart.m4a", &["-c:a", "alac", "-movflags", "+faststart"]),
            ("bare.wav", &["-c:a", "pcm_s16le", "-fflags", "+bitexact"]),
            ("info.wav", &["-c:a", "pcm_s24le", "-metadata", "title=Old"]),
            ("a.ogg", &["-c:a", "libvorbis", "-metadata", "title=Old"]),
            ("a.opus", &["-c:a", "libopus", "-metadata", "title=Old"]),
        ];
        for (name, args) in kinds {
            let path = dir.join(name);
            let mut all = vec!["-i", source];
            all.extend(*args);
            all.push(path.to_str().unwrap());
            ffmpeg(&all);
            let before = decoded(&path);
            // Grows well past any padding, then shrinks, then grows again.
            for title in ["long ".repeat(900), "Short".to_string(), "Middling ".repeat(60).trim().to_string()] {
                let title = title.trim().to_string();
                if let Err(e) = edit_tags(&path, |t| {
                    t.set_title(title.clone());
                    t.insert_text(ItemKey::Mood, "Calm".into());
                }) {
                    wrong.push(format!("{name}: {e}"));
                    break;
                }
                if decoded(&path) != before {
                    wrong.push(format!("{name}: DIFFERENT SOUND"));
                }
                let read = Probe::open(&path).unwrap().read().unwrap();
                if read.primary_tag().and_then(|t| t.title().map(|s| s.to_string())) != Some(title) {
                    wrong.push(format!("{name}: title doesn't read back"));
                }
            }
        }
        // AIFF: lofty doesn't get these right, or the check can't tell. Either
        // way the file must be left exactly as it was.
        let aiff = dir.join("a.aiff");
        ffmpeg(&["-i", source, "-c:a", "pcm_s16be", "-write_id3v2", "1", "-metadata", "title=Old", aiff.to_str().unwrap()]);
        let (before, sound) = (std::fs::read(&aiff).unwrap(), decoded(&aiff));
        match edit_tags(&aiff, |t| t.set_title("New".into())) {
            Ok(()) => assert_eq!(decoded(&aiff), sound),
            Err(e) => {
                println!("aiff: {e}");
                assert_eq!(std::fs::read(&aiff).unwrap(), before);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
