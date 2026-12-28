//! What is in an MKV file: its tracks, and which of them stay.
use crate::ebml::{CRC32, DAMAGED, Element, VOID, children, element, elements, find, find_number, find_text, header, number};
use anyhow::{Context, Result, ensure};
use memmap2::Mmap;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const EBML: u32 = 0x1A45DFA3;
pub const SEGMENT: u32 = 0x18538067;
pub const SEEK_HEAD: u32 = 0x114D9B74;
pub const SEEK: u32 = 0x4DBB;
pub const SEEK_ID: u32 = 0x53AB;
pub const SEEK_POSITION: u32 = 0x53AC;
const INFO: u32 = 0x1549A966;
const TIMESTAMP_SCALE: u32 = 0x2AD7B1;
const DURATION: u32 = 0x4489;
pub const TRACKS: u32 = 0x1654AE6B;
pub const TRACK_ENTRY: u32 = 0xAE;
pub const TRACK_NUMBER: u32 = 0xD7;
const TRACK_UID: u32 = 0x73C5;
pub const TRACK_TYPE: u32 = 0x83;
pub const FLAG_DEFAULT: u32 = 0x88;
const FLAG_FORCED: u32 = 0x55AA;
const FLAG_ORIGINAL: u32 = 0x55AE;
const FLAG_COMMENTARY: u32 = 0x55AF;
const NAME: u32 = 0x536E;
const LANGUAGE: u32 = 0x22B59C;
const LANGUAGE_BCP47: u32 = 0x22B59D;
pub const CODEC_ID: u32 = 0x86;
pub const TAGS: u32 = 0x1254C367;
pub const TAG: u32 = 0x7373;
const TARGETS: u32 = 0x63C0;
const TAG_TRACK_UID: u32 = 0x63C5;
const SIMPLE_TAG: u32 = 0x67C8;
const TAG_NAME: u32 = 0x45A3;
const TAG_STRING: u32 = 0x4487;
pub const CLUSTER: u32 = 0x1F43B675;
pub const CUES: u32 = 0x1C53BB6B;

/// The track type "buttons". Players skip it, and it never appears in real files, so it marks a hidden track.
pub const HIDDEN: u8 = 18;
const BIGGEST_HEAD: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Video,
    Audio,
    Subtitles,
    /// A type that players do not show, for example metadata.
    Other,
    /// Hidden by an earlier --lazy. Its data is still in the file.
    Hidden,
}

pub struct Track {
    pub number: u64,
    uid: Option<u64>,
    pub kind: Kind,
    pub codec: String,
    pub language: String,
    pub title: String,
    pub flags: Flags,
    /// Blocks in the track: for subtitles, the number of lines. Not all files have these statistics.
    pub blocks: Option<u64>,
    pub bytes: Option<u64>,
}

pub struct Flags {
    pub is_default: bool,
    pub is_forced: bool,
    pub is_original: bool,
    pub is_commentary: bool,
}

pub struct Movie {
    pub path: PathBuf,
    /// The EBML header. The new file starts with it.
    pub head: Vec<u8>,
    /// The place of the segment data in the file. All positions in the format are relative to its start.
    pub segment: Range<usize>,
    /// A program that still writes the file gives the segment its size only at the end.
    pub has_size: bool,
    pub size: usize,
    changed: Option<SystemTime>,
    pub minutes: f64,
    pub tracks: Vec<Track>,
}

/// The tracks that stay and the tracks that go. It only exists for a choice that makes sense.
pub struct Selection {
    kept: HashSet<u64>,
    removed_uids: HashSet<u64>,
    /// When the default track goes, the first one that stays gets the flag. Players then show it without a click.
    new_defaults: HashSet<u64>,
}

impl Selection {
    /// The given tracks and all video.
    pub fn new(movie: &Movie, mut kept: HashSet<u64>) -> Result<Self> {
        let shown = || movie.tracks.iter().filter(|track| track.kind != Kind::Hidden);
        let of_kind = |kind| shown().filter(move |track| track.kind == kind);
        for number in &kept {
            ensure!(shown().any(|track| track.number == *number), "no track {number}, see --info");
        }
        let is_silent = !of_kind(Kind::Audio).any(|track| kept.contains(&track.number));
        ensure!(!is_silent || of_kind(Kind::Audio).next().is_none(), "no audio track in --keep, the file would be silent");
        kept.extend(of_kind(Kind::Video).map(|track| track.number));

        let new_default = |kind| {
            let (stay, go): (Vec<&Track>, Vec<&Track>) = of_kind(kind).partition(|track| kept.contains(&track.number));
            let is_lost = go.iter().any(|track| track.flags.is_default) && !stay.iter().any(|track| track.flags.is_default);
            stay.first().filter(|_| is_lost).map(|track| track.number)
        };
        let removed = movie.tracks.iter().filter(|track| !kept.contains(&track.number));
        Ok(Self {
            new_defaults: [Kind::Audio, Kind::Subtitles].into_iter().filter_map(new_default).collect(),
            removed_uids: removed.filter_map(|track| track.uid).collect(),
            kept,
        })
    }

    pub fn keeps(&self, track: u64) -> bool {
        self.kept.contains(&track)
    }

    pub fn is_new_default(&self, track: u64) -> bool {
        self.new_defaults.contains(&track)
    }

    /// Is the tag only about tracks that go? A tag without a track is about the complete movie.
    pub fn removes_tag(&self, tag: &[u8]) -> Result<bool> {
        let uids = tag_tracks(tag)?;
        Ok(!uids.is_empty() && uids.iter().all(|uid| self.removed_uids.contains(uid)))
    }
}

pub fn map(path: &Path) -> Result<Mmap> {
    // SAFETY: the program only reads the map. If another program cuts the file at this moment, this one stops.
    Ok(unsafe { Mmap::map(&File::open(path)?)? })
}

/// Reads only the headers, so it is fast for a file of any size.
pub fn read(path: &Path) -> Result<Movie> {
    // Before the first read, so "ensure_unchanged" finds each later change.
    let changed = path.metadata()?.modified().ok();
    let file = map(path)?;
    let (head, segment, has_size) = split(&file)?;
    let headers = Headers::find(&file[segment.clone()])?;
    let mut tracks = read_tracks(headers.tracks.data)?;
    if let Some(tags) = headers.tags {
        read_statistics(tags.data, &mut tracks)?;
    }
    let minutes = headers.info.map_or(Ok(0.0), |info| read_minutes(info.data))?;
    Ok(Movie { path: path.into(), head: head.to_vec(), segment, has_size, size: file.len(), changed, minutes, tracks })
}

/// The EBML header, the place of the segment data, and if the file says its size.
fn split(file: &[u8]) -> Result<(&[u8], Range<usize>, bool)> {
    let head = element(file, 0).ok().filter(|head| head.id == EBML && head.bytes.len() <= BIGGEST_HEAD);
    let head = head.context("not an MKV file")?.bytes;
    let (id, size, len) = header(&file[head.len()..])?;
    ensure!(id == SEGMENT, "not an MKV file");
    let start = head.len() + len;
    let left = file.len() - start;
    // A live recording can have no segment size. Then the segment is the rest of the file.
    let (has_size, size) = (size.is_some(), size.map_or(left, |size| usize::try_from(size).unwrap_or(usize::MAX)));
    ensure!(size <= left, "the file is shorter than its header says, the download is not complete");
    Ok((head, start..start + size, has_size))
}

impl Movie {
    /// A file can have more than one segment. A copy of only the first one would lose the others.
    pub fn check_end(&self) -> Result<()> {
        let is_empty = map(&self.path)?[self.segment.end..].iter().all(|byte| *byte == 0);
        ensure!(is_empty, "there is more data after the movie, for example a second one, and this program would lose it");
        Ok(())
    }

    /// An error if another program wrote to the file, or replaced it, after "read".
    pub fn ensure_unchanged(&self) -> Result<()> {
        let now = self.path.metadata()?;
        ensure!(now.len() == self.size as u64 && now.modified().ok() == self.changed, "the source changed during the copy");
        Ok(())
    }
}

/// The parts of the segment that describe the movie.
pub struct Headers<'a> {
    info: Option<Element<'a>>,
    pub tracks: Element<'a>,
    pub tags: Option<Element<'a>>,
}

impl<'a> Headers<'a> {
    pub fn find(segment: &'a [u8]) -> Result<Self> {
        let mut last = HashMap::new();
        // No list of all elements: a damaged file can have millions of them.
        for element in elements(segment) {
            let element = element?;
            if element.id == CLUSTER {
                break;
            }
            if [INFO, TRACKS, TAGS, SEEK_HEAD].contains(&element.id) {
                last.insert(element.id, element);
            }
        }
        let tags = match (last.remove(&TAGS), last.remove(&SEEK_HEAD)) {
            // mkvmerge writes the tags after the video.
            (None, Some(seek_head)) => tags_from_seek_head(segment, seek_head.data)?,
            (tags, _) => tags,
        };
        Ok(Self { info: last.remove(&INFO), tracks: last.remove(&TRACKS).context("no tracks before the first cluster")?, tags })
    }
}

/// The tags are optional, so a wrong position is not an error.
fn tags_from_seek_head<'a>(segment: &'a [u8], seek_head: &[u8]) -> Result<Option<Element<'a>>> {
    for seek in children(seek_head, SEEK) {
        let seek = seek?.data;
        if find_number(seek, SEEK_ID)? == Some(TAGS.into()) {
            let position = find_number(seek, SEEK_POSITION)?.and_then(|position| usize::try_from(position).ok());
            return Ok(position.and_then(|position| element(segment, position).ok()).filter(|tags| tags.id == TAGS));
        }
    }
    Ok(None)
}

fn read_minutes(info: &[u8]) -> Result<f64> {
    let scale = find_number(info, TIMESTAMP_SCALE)?.unwrap_or(1_000_000) as f64;
    let duration = match find(info, DURATION)? {
        Some(data) if data.len() == 4 => f64::from(f32::from_bits(number(data) as u32)),
        Some(data) => f64::from_bits(number(data)),
        None => 0.0,
    };
    Ok(duration * scale / 60e9)
}

fn read_tracks(tracks: &[u8]) -> Result<Vec<Track>> {
    let tracks = children(tracks, TRACK_ENTRY).map(|entry| read_track(entry?.data)).collect::<Result<Vec<_>>>()?;
    let mut numbers = HashSet::new();
    ensure!(tracks.iter().all(|track| numbers.insert(track.number)), "two tracks have the same number, the file is damaged");
    Ok(tracks)
}

pub fn read_track(entry: &[u8]) -> Result<Track> {
    let string = |id| find_text(entry, id).map(Option::unwrap_or_default);
    Ok(Track {
        number: find_number(entry, TRACK_NUMBER)?.context("a track without a number")?,
        uid: find_number(entry, TRACK_UID)?,
        kind: read_kind(find_number(entry, TRACK_TYPE)?),
        codec: string(CODEC_ID)?,
        language: read_language(entry)?,
        title: string(NAME)?,
        flags: read_flags(entry)?,
        blocks: None,
        bytes: None,
    })
}

fn read_flags(entry: &[u8]) -> Result<Flags> {
    let flag = |id, default| find_number(entry, id).map(|flag| flag.map_or(default, |flag| flag == 1));
    Ok(Flags {
        is_default: flag(FLAG_DEFAULT, true)?,
        is_forced: flag(FLAG_FORCED, false)?,
        is_original: flag(FLAG_ORIGINAL, false)?,
        is_commentary: flag(FLAG_COMMENTARY, false)?,
    })
}

fn read_kind(track_type: Option<u64>) -> Kind {
    const HIDDEN_TYPE: u64 = HIDDEN as u64;
    match track_type {
        Some(1) => Kind::Video,
        Some(2) => Kind::Audio,
        Some(17) => Kind::Subtitles,
        Some(HIDDEN_TYPE) => Kind::Hidden,
        _ => Kind::Other,
    }
}

/// The Matroska default is English, and mkvmerge writes no language for it, only a new-style code as "en-US".
fn read_language(entry: &[u8]) -> Result<String> {
    if let Some(language) = find_text(entry, LANGUAGE)? {
        return Ok(language);
    }
    let new_style = find_text(entry, LANGUAGE_BCP47)?.filter(|code| !code.is_empty() && !code.starts_with("en"));
    Ok(new_style.unwrap_or_else(|| "eng".into()))
}

fn read_statistics(tags: &[u8], tracks: &mut [Track]) -> Result<()> {
    let mut by_uid: HashMap<u64, &mut Track> = tracks.iter_mut().filter_map(|track| Some((track.uid?, track))).collect();
    for tag in children(tags, TAG) {
        let tag = tag?.data;
        // Once per tag, not per track: a damaged tag can name the same track thousands of times.
        let (blocks, bytes) = (read_statistic(tag, "NUMBER_OF_FRAMES")?, read_statistic(tag, "NUMBER_OF_BYTES")?);
        for uid in tag_tracks(tag)? {
            if let Some(track) = by_uid.get_mut(&uid) {
                (track.blocks, track.bytes) = (blocks.or(track.blocks), bytes.or(track.bytes));
            }
        }
    }
    Ok(())
}

fn read_statistic(tag: &[u8], name: &str) -> Result<Option<u64>> {
    for simple in children(tag, SIMPLE_TAG) {
        let simple = simple?.data;
        if find(simple, TAG_NAME)? == Some(name.as_bytes()) {
            return Ok(find_text(simple, TAG_STRING)?.and_then(|value| value.parse().ok()));
        }
    }
    Ok(None)
}

/// The UIDs of the tracks that a tag describes.
fn tag_tracks(tag: &[u8]) -> Result<Vec<u64>> {
    let targets = find(tag, TARGETS)?.unwrap_or_default();
    children(targets, TAG_TRACK_UID).map(|uid| Ok(number(uid?.data))).collect()
}

/// Empty space and checksums between the big parts of the segment.
pub fn is_filler(id: u32) -> bool {
    matches!(id, VOID | CRC32)
}

/// Only a damaged or unusual file has the start of another movie inside the segment.
pub fn ensure_same_movie(id: u32) -> Result<()> {
    ensure!(id != EBML && id != SEGMENT, DAMAGED);
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::ebml::{write, write_number};

    /// Its UID is the number plus 100.
    pub fn entry(number: u64, track_type: u64, is_default: bool) -> Vec<u8> {
        let mut entry = Vec::new();
        for (id, value) in [(TRACK_NUMBER, number), (TRACK_UID, number + 100), (TRACK_TYPE, track_type), (FLAG_DEFAULT, is_default.into())]
        {
            write_number(&mut entry, id, value);
        }
        entry
    }

    /// A file with only a track list, next to the test program.
    pub fn file(name: &str, entries: &[Vec<u8>]) -> PathBuf {
        let (mut tracks, mut segment, mut file) = (Vec::new(), Vec::new(), Vec::new());
        entries.iter().for_each(|entry| write(&mut tracks, TRACK_ENTRY, entry));
        write(&mut segment, TRACKS, &tracks);
        write(&mut file, EBML, &[]);
        write(&mut file, SEGMENT, &segment);
        let path = std::env::current_exe().unwrap().with_file_name(name);
        std::fs::write(&path, file).unwrap();
        path
    }

    pub fn tag(uids: &[u64]) -> Vec<u8> {
        let (mut targets, mut tag) = (Vec::new(), Vec::new());
        uids.iter().for_each(|uid| write_number(&mut targets, TAG_TRACK_UID, *uid));
        write(&mut tag, TARGETS, &targets);
        tag
    }

    pub fn select(entries: &[Vec<u8>], keep: &[u64]) -> Result<Selection> {
        let tracks = entries.iter().map(|entry| read_track(entry)).collect::<Result<_>>()?;
        let movie =
            Movie { path: PathBuf::new(), head: Vec::new(), segment: 0..0, has_size: true, size: 0, changed: None, minutes: 0.0, tracks };
        Selection::new(&movie, keep.iter().copied().collect())
    }

    #[test]
    fn a_track_without_a_language_is_english_unless_it_has_another_new_style_code() {
        let language = |bcp47: &str| {
            let mut entry = entry(1, 2, true);
            write(&mut entry, LANGUAGE_BCP47, bcp47.as_bytes());
            read_track(&entry).unwrap().language
        };
        assert_eq!([language(""), language("en-US"), language("ja")], ["eng", "eng", "ja"]);
    }

    #[test]
    fn a_new_default_only_replaces_a_removed_default() {
        let new_default = |defaults: [bool; 3]| {
            let entries: Vec<_> = (1..).zip(defaults).map(|(number, is_default)| entry(number, 2, is_default)).collect();
            let selection = select(&entries, &[2, 3]).unwrap();
            [2, 3].map(|track| selection.is_new_default(track))
        };
        assert_eq!(new_default([true, false, false]), [true, false]);
        assert_eq!(new_default([true, false, true]), [false, false], "another default stays");
        assert_eq!(new_default([false, false, false]), [false, false], "there was no default before");
    }

    #[test]
    fn a_tag_goes_only_when_all_its_tracks_go() {
        let selection = select(&[entry(1, 2, true), entry(2, 2, false), entry(3, 2, false)], &[1]).unwrap();
        let goes = |uids: &[u64]| selection.removes_tag(&tag(uids)).unwrap();
        assert_eq!([goes(&[102]), goes(&[102, 103]), goes(&[101, 102]), goes(&[])], [true, true, false, false]);
    }

    #[test]
    fn the_file_starts_with_a_small_ebml_header() {
        let file = |id, len| {
            let mut out = Vec::new();
            write(&mut out, id, &vec![0; len]);
            assert_eq!(out.len(), len + 6);
            write(&mut out, SEGMENT, &[1, 2, 3]);
            out
        };
        assert_eq!(split(&file(EBML, BIGGEST_HEAD - 6)).unwrap().1, BIGGEST_HEAD + 5..BIGGEST_HEAD + 8);
        assert!(split(&file(EBML, BIGGEST_HEAD - 5)).is_err(), "too big");
        let short = file(EBML, 200);
        assert!(split(&short[..short.len() - 1]).is_err(), "the last byte is missing");
        assert!(split(&file(SEGMENT, BIGGEST_HEAD - 6)).is_err(), "another element");
    }

    #[test]
    fn mkvmerge_writes_the_tags_after_the_video_and_the_seek_head_shows_them() {
        let segment = |shift: u8| {
            let (mut seek, mut seek_head, mut out) = (Vec::new(), Vec::new(), Vec::new());
            write(&mut seek, SEEK_ID, &TAGS.to_be_bytes());
            write(&mut seek, SEEK_POSITION, &[38 + shift]);
            write(&mut seek_head, SEEK, &seek);
            write(&mut out, SEEK_HEAD, &seek_head);
            write(&mut out, TRACKS, &[]);
            write(&mut out, CLUSTER, &[1; 9]);
            assert_eq!(out.len(), 38);
            write(&mut out, TAGS, &[7, 7]);
            out
        };
        assert_eq!(Headers::find(&segment(0)).unwrap().tags.unwrap().data, [7, 7]);
        assert!(Headers::find(&segment(1)).unwrap().tags.is_none(), "a wrong position is not an error");
    }
}
