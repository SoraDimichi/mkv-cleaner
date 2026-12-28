//! The two ways to remove tracks: a smaller copy, or hiding them in the file itself.
use crate::disk::{NewFile, Reader, THREADS, Writer};
use crate::ebml::{Element, children, find_number, first_if_complete, fixed_size, void_header, write, write_header};
use crate::edit::{CUE_CLUSTER_POSITION, CUE_POINT, CUE_TRACK_POSITIONS, clean_cluster, clean_cues, hide_tags, hide_tracks, remove_tracks};
use crate::mkv::{
    self, CLUSTER, CUES, Headers, Movie, SEEK, SEEK_HEAD, SEEK_ID, SEEK_POSITION, SEGMENT, Selection, TAGS, TRACKS, ensure_same_movie,
    is_filler,
};
use anyhow::{Context, Result, ensure};
use crc32fast::Hasher;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::thread;

/// Real elements are much smaller. A damaged file must not take all memory.
const BIGGEST_ELEMENT: usize = 512 << 20;
/// Enough for 22 hours with a cluster for each picture. A damaged file can have many more, and each needs memory.
const MOST_ELEMENTS: usize = 2_000_000;
/// Space for the SeekHead at the start of the new file: 8 entries of 21 bytes, its header and a Void.
const SEEK_HEAD_SPACE: usize = 200;
const SEEK_ENTRY: usize = 21;

type Parts<'a> = Vec<Cow<'a, [u8]>>;

/// Hides the removed tracks in the file itself. It changes only headers, so a file of any size needs the same time.
pub fn hide(movie: &Movie, selection: &Selection) -> Result<()> {
    let changes = hidden_headers(movie, selection)?;
    let mut file = File::options().write(true).open(&movie.path)?;
    for (place, data) in changes {
        file.seek(SeekFrom::Start(place as u64))?;
        file.write_all(&data)?;
    }
    Ok(file.sync_all()?)
}

/// The changed tags and tracks with their places in the file. Both have the same length as before.
fn hidden_headers(movie: &Movie, selection: &Selection) -> Result<Vec<(usize, Vec<u8>)>> {
    let file = mkv::map(&movie.path)?;
    let headers = Headers::find(&file[movie.segment.clone()])?;
    let place = |element: &Element| movie.segment.start + element.data_range().start;
    let tags = headers.tags.map(|tags| Ok((place(&tags), hide_tags(tags.data, selection)?)));
    let tracks = Ok((place(&headers.tracks), hide_tracks(headers.tracks.data, selection)?));
    tags.into_iter().chain([tracks]).collect()
}

/// Writes a new file with only the tracks that stay. With "is_checked", it reads the file again from the disk and compares.
pub fn copy(movie: &Movie, selection: &Selection, path: &Path, is_checked: bool) -> Result<NewFile> {
    movie.check_end()?;
    let (new_file, writer) = Writer::create(path).with_context(|| path.display().to_string())?;
    let mut copy = Copy::start(movie, selection, writer, is_checked)?;
    for_each_turn(movie, |turn| copy.add(turn))?;
    if let Some(expected) = copy.finish()? {
        check(path, expected).context("the check of the new file failed")?;
    }
    Ok(new_file)
}

/// The work between the old and the new file.
struct Copy<'a> {
    selection: &'a Selection,
    writer: Writer,
    layout: Layout,
    /// The checksum of everything in the new file after its start, if somebody wants to check it.
    checksum: Option<Hasher>,
    old_cues: Vec<u8>,
    /// Old and new positions of the clusters.
    positions: HashMap<u64, u64>,
}

impl<'a> Copy<'a> {
    fn start(movie: &Movie, selection: &'a Selection, mut writer: Writer, is_checked: bool) -> Result<Self> {
        let layout = Layout::new(movie);
        writer.write(&[layout.start().into()])?;
        let checksum = is_checked.then(Hasher::new);
        Ok(Self { selection, writer, layout, checksum, old_cues: Vec::new(), positions: HashMap::new() })
    }

    fn add(&mut self, turn: &[Element]) -> Result<()> {
        let mut parts = Parts::new();
        for element in turn {
            match element.id {
                CUES => {
                    ensure!(self.old_cues.len() + element.data.len() <= BIGGEST_ELEMENT, "the seek index is too big, the file is damaged");
                    self.old_cues.extend(element.data);
                }
                CLUSTER => _ = self.positions.insert(element.position as u64, self.layout.position as u64),
                _ => {}
            }
            if let Some(data) = edit(element, self.selection)? {
                self.layout.add(&mut parts, element.id, data);
            }
        }
        self.write(&parts)
    }

    fn write(&mut self, parts: &Parts) -> Result<()> {
        if let Some(sum) = &mut self.checksum {
            sum.combine(&checksum(parts));
        }
        self.writer.write(parts)
    }

    fn finish(mut self) -> Result<Option<u32>> {
        let cues = clean_cues(&self.old_cues, self.selection, &self.positions)?;
        if !cues.is_empty() {
            let mut parts = Parts::new();
            self.layout.add(&mut parts, CUES, vec![cues.into()]);
            self.write(&parts)?;
        }
        self.writer.finish(self.layout.size_place, &self.layout.end())?;
        Ok(self.checksum.map(Hasher::finalize))
    }
}

/// The new data of an element. "None" for the parts that the new file gets at its own places.
fn edit<'a>(element: &Element<'a>, selection: &Selection) -> Result<Option<Parts<'a>>> {
    Ok(Some(match element.id {
        SEEK_HEAD | CUES => return Ok(None),
        TRACKS => vec![remove_tracks(element.data, selection)?.into()],
        TAGS => vec![hide_tags(element.data, selection)?.into()],
        CLUSTER => clean_cluster(element.data, selection)?.into_iter().map(Cow::from).collect(),
        _ => vec![element.data.into()],
    }))
}

/// The places in the new file. The size and the SeekHead at its start are clear only at the end.
struct Layout {
    head: Vec<u8>,
    size_place: u64,
    /// The place of the next element in the segment.
    position: usize,
    seek_head: Vec<u8>,
}

impl Layout {
    fn new(movie: &Movie) -> Self {
        let head = [&movie.head[..], &SEGMENT.to_be_bytes()].concat();
        Self { size_place: head.len() as u64, head, position: SEEK_HEAD_SPACE, seek_head: Vec::new() }
    }

    /// The first bytes of the file, with empty space for "end".
    fn start(&self) -> Vec<u8> {
        [&self.head[..], &[0; 8 + SEEK_HEAD_SPACE]].concat()
    }

    fn add<'a>(&mut self, parts: &mut Parts<'a>, id: u32, data: Parts<'a>) {
        // The last entry is only for the cues, because players need them to seek.
        let entries = self.seek_head.len() / SEEK_ENTRY;
        if id == CUES || id != CLUSTER && entries < 7 {
            let mut seek = Vec::new();
            write(&mut seek, SEEK_ID, &id.to_be_bytes());
            write(&mut seek, SEEK_POSITION, &(self.position as u64).to_be_bytes());
            write(&mut self.seek_head, SEEK, &seek);
        }
        let size = data.iter().map(|part| part.len()).sum();
        let mut header = Vec::new();
        write_header(&mut header, id, size);
        self.position += header.len() + size;
        parts.push(header.into());
        parts.extend(data);
    }

    /// The segment size and the SeekHead.
    fn end(&self) -> Vec<u8> {
        let mut out = fixed_size(self.position).to_vec();
        write(&mut out, SEEK_HEAD, &self.seek_head);
        out.extend(void_header(8 + SEEK_HEAD_SPACE - out.len()));
        out
    }
}

/// Reads the segment of a file. "work" gets many complete elements at once.
fn for_each_turn(movie: &Movie, mut work: impl FnMut(&[Element]) -> Result<()>) -> Result<()> {
    let mut reader = Reader::open(&movie.path, movie.segment.start)?;
    let (mut position, len, mut room) = (0, movie.segment.len(), MOST_ELEMENTS);
    loop {
        let (turn, used) = complete_elements(reader.data(), position, len, room)?;
        room -= turn.len();
        work(&turn)?;
        position += used;
        if position == len {
            return Ok(());
        }
        let rest = reader.data().len() - used;
        ensure!(rest <= BIGGEST_ELEMENT, "an element is bigger than 512 MB, the file is damaged");
        reader.next_turn(rest)?;
    }
}

/// All elements that are complete in memory, "most" or fewer, and the size of the data that they use.
fn complete_elements(data: &[u8], position: usize, len: usize, most: usize) -> Result<(Vec<Element<'_>>, usize)> {
    let (mut turn, mut used) = (Vec::new(), 0);
    while let Some(element) = first_if_complete(&data[used..], len - position - used)? {
        ensure_same_movie(element.id)?;
        if !is_filler(element.id) {
            ensure!(turn.len() < most, "too many elements, the file is damaged");
            turn.push(Element { position: position + used, ..element });
        }
        used += element.bytes.len();
    }
    Ok((turn, used))
}

/// Reads the new file from the disk: the same data, and each position in it points to the right element.
fn check(path: &Path, expected: u32) -> Result<()> {
    let mut found = Found::default();
    for_each_turn(&mkv::read(path)?, |turn| {
        found.add(turn);
        Ok(())
    })?;
    ensure!(found.checksum.finalize() == expected, "the data is different from the source");
    check_positions(&found.places, &found.seek_head, &found.cues)
}

/// What is really in the new file.
#[derive(Default)]
struct Found {
    checksum: Hasher,
    seek_head: Vec<u8>,
    cues: Vec<u8>,
    /// The ID of the element at each position.
    places: HashMap<u64, u64>,
}

impl Found {
    fn add(&mut self, turn: &[Element]) {
        self.places.extend(turn.iter().map(|element| (element.position as u64, element.id.into())));
        let data_of = |id| turn.iter().filter(move |element| element.id == id).flat_map(|element| element.data);
        self.seek_head.extend(data_of(SEEK_HEAD));
        self.cues.extend(data_of(CUES));
        // The SeekHead is the only element that comes after the checksum.
        let rest: Vec<_> = turn.iter().filter(|element| element.id != SEEK_HEAD).map(|element| element.bytes).collect();
        self.checksum.combine(&checksum(&rest));
    }
}

fn check_positions(places: &HashMap<u64, u64>, seek_head: &[u8], cues: &[u8]) -> Result<()> {
    for seek in children(seek_head, SEEK) {
        let seek = seek?.data;
        check_position(places, find_number(seek, SEEK_POSITION)?, find_number(seek, SEEK_ID)?)?;
    }
    children(cues, CUE_POINT).try_for_each(|point| check_cues(places, point?.data))
}

fn check_cues(places: &HashMap<u64, u64>, point: &[u8]) -> Result<()> {
    for cue in children(point, CUE_TRACK_POSITIONS) {
        check_position(places, find_number(cue?.data, CUE_CLUSTER_POSITION)?, Some(CLUSTER.into()))?;
    }
    Ok(())
}

fn check_position(places: &HashMap<u64, u64>, position: Option<u64>, id: Option<u64>) -> Result<()> {
    let found = position.and_then(|position| places.get(&position).copied());
    ensure!(found.is_some() && found == id, "a wrong seek position");
    Ok(())
}

/// The checksum of all parts, one after the other. Threads share the work.
fn checksum(parts: &[impl AsRef<[u8]> + Sync]) -> Hasher {
    fn sum(parts: &[impl AsRef<[u8]>]) -> Hasher {
        let mut sum = Hasher::new();
        parts.iter().for_each(|part| sum.update(part.as_ref()));
        sum
    }
    thread::scope(|scope| {
        let threads: Vec<_> = parts.chunks(parts.len().div_ceil(THREADS).max(1)).map(|share| scope.spawn(|| sum(share))).collect();
        threads.into_iter().fold(Hasher::new(), |mut all, thread| {
            all.combine(&thread.join().expect("a checksum does not panic"));
            all
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ebml::{VOID, elements, write_number};

    #[test]
    fn a_position_must_point_to_the_right_element() {
        let places = HashMap::from([(10, TRACKS.into()), (20, CLUSTER.into())]);
        let seek_head = |position| {
            let (mut seek, mut out) = (Vec::new(), Vec::new());
            write_number(&mut seek, SEEK_ID, TRACKS.into());
            write_number(&mut seek, SEEK_POSITION, position);
            write(&mut out, SEEK, &seek);
            out
        };
        let cues = |position| {
            let (mut cue, mut point, mut out) = (Vec::new(), Vec::new(), Vec::new());
            write_number(&mut cue, CUE_CLUSTER_POSITION, position);
            write(&mut point, CUE_TRACK_POSITIONS, &cue);
            write(&mut out, CUE_POINT, &point);
            out
        };
        assert!(check_positions(&places, &seek_head(10), &cues(20)).is_ok());
        for (seek, cue) in [(20, 20), (11, 20), (10, 10), (10, 21)] {
            assert!(check_positions(&places, &seek_head(seek), &cues(cue)).is_err(), "{seek} {cue}");
        }
    }

    #[test]
    fn too_many_elements_are_an_error_before_they_fill_the_memory() {
        let elements = [0x81, 0x80].repeat(3);
        assert_eq!(complete_elements(&elements, 0, 6, 3).unwrap().0.len(), 3);
        assert!(complete_elements(&elements, 0, 6, 2).is_err());
    }

    #[test]
    fn wrong_data_in_the_new_file_is_found() {
        let file = mkv::tests::file("wrong-data.mkv", &[mkv::tests::entry(1, 1, true)]);
        let movie = mkv::read(&file).unwrap();
        let expected = crc32fast::hash(&mkv::map(&file).unwrap()[movie.segment]);
        assert!(check(&file, expected).is_ok());
        assert!(check(&file, expected ^ 1).is_err());
    }

    #[test]
    fn a_wrong_position_in_the_new_file_is_found() {
        let is_right = |seek_position, cluster_position| {
            let (mut seek, mut seek_head, mut cue, mut point, mut cues) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
            write_number(&mut seek, SEEK_ID, TRACKS.into());
            write_number(&mut seek, SEEK_POSITION, seek_position);
            write(&mut seek_head, SEEK, &seek);
            write_number(&mut cue, CUE_CLUSTER_POSITION, cluster_position);
            write(&mut point, CUE_TRACK_POSITIONS, &cue);
            write(&mut cues, CUE_POINT, &point);
            let mut segment = Vec::new();
            for (id, data) in [(TRACKS, &[][..]), (CLUSTER, &[]), (SEEK_HEAD, &seek_head), (CUES, &cues)] {
                write(&mut segment, id, data);
            }
            let mut found = Found::default();
            found.add(&elements(&segment).collect::<Result<Vec<_>>>().unwrap());
            check_positions(&found.places, &found.seek_head, &found.cues).is_ok()
        };
        assert_eq!([is_right(0, 5), is_right(5, 5), is_right(0, 0)], [true, false, false]);
    }

    #[test]
    fn the_seek_head_has_space_for_many_elements_and_always_for_the_cues() {
        let mut layout = Layout { head: Vec::new(), size_place: 0, position: SEEK_HEAD_SPACE, seek_head: Vec::new() };
        (0..20).for_each(|_| layout.add(&mut Parts::new(), TAGS, Parts::new()));
        layout.add(&mut Parts::new(), CUES, Parts::new());
        // As on the disk: "end" replaces the first bytes of the empty space.
        let mut bytes = layout.start();
        bytes[..layout.end().len()].copy_from_slice(&layout.end());
        let ids: Vec<_> = elements(&bytes[8..]).map(|element| element.unwrap().id).collect();
        assert_eq!(ids, [SEEK_HEAD, VOID], "nothing is between them and the first element");
        let ids: Vec<_> = children(&layout.seek_head, SEEK).map(|seek| find_number(seek.unwrap().data, SEEK_ID).unwrap()).collect();
        assert_eq!((ids.len(), ids[7]), (8, Some(CUES.into())));
    }
}
