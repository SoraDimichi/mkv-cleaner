//! The rules: how each part of a movie looks without the removed tracks. Only bytes in and bytes out, no files.
use crate::ebml::{
    CRC32, DAMAGED, Element, VOID, children, elements, find, find_element, find_number, number, renew_checksum, void_header, write,
    write_number,
};
use crate::mkv::{CODEC_ID, FLAG_DEFAULT, HIDDEN, Selection, TAG, TRACK_ENTRY, TRACK_NUMBER, TRACK_TYPE};
use anyhow::{Context, Result, bail};
use std::collections::HashMap;

const TIMESTAMP: u32 = 0xE7;
const SILENT_TRACKS: u32 = 0x5854;
const POSITION: u32 = 0xA7;
const PREV_SIZE: u32 = 0xAB;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
pub const CUE_POINT: u32 = 0xBB;
const CUE_TIME: u32 = 0xB3;
pub const CUE_TRACK_POSITIONS: u32 = 0xB7;
const CUE_TRACK: u32 = 0xF7;
pub const CUE_CLUSTER_POSITION: u32 = 0xF1;
const CUE_DURATION: u32 = 0xB2;

/// The same track list with the same length, but players do not see the removed tracks.
pub fn hide_tracks(tracks: &[u8], selection: &Selection) -> Result<Vec<u8>> {
    let mut out = tracks.to_vec();
    for entry in children(tracks, TRACK_ENTRY) {
        let entry = entry?;
        edit_entry(&mut out[entry.data_range()], entry.data, selection)?;
    }
    renew_checksum(&mut out)?;
    Ok(out)
}

fn edit_entry(out: &mut [u8], entry: &[u8], selection: &Selection) -> Result<()> {
    let place = |id| find_element(entry, id).map(|field| field.map_or(0..0, |field| field.data_range()));
    let track = find_number(entry, TRACK_NUMBER)?.context(DAMAGED)?;
    if !selection.keeps(track) {
        let kind = &mut out[place(TRACK_TYPE)?];
        kind.fill(0);
        *kind.last_mut().context("a track without a type")? = HIDDEN;
        // Some players look only at the codec. They do not know "a_AC3", and the old name is still clear.
        out[place(CODEC_ID)?].iter_mut().take(1).for_each(|letter| letter.make_ascii_lowercase());
    }
    if selection.is_new_default(track) {
        out[place(FLAG_DEFAULT)?].iter_mut().next_back().into_iter().for_each(|flag| *flag = 1);
    }
    renew_checksum(out)
}

/// The track list with only the tracks that stay.
pub fn remove_tracks(tracks: &[u8], selection: &Selection) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for entry in children(&hide_tracks(tracks, selection)?, TRACK_ENTRY) {
        let entry = entry?;
        if find_number(entry.data, TRACK_NUMBER)?.is_some_and(|track| selection.keeps(track)) {
            out.extend(entry.bytes);
        }
    }
    Ok(out)
}

/// The same tags with the same length, but the tags of removed tracks are empty space.
pub fn hide_tags(tags: &[u8], selection: &Selection) -> Result<Vec<u8>> {
    let mut out = tags.to_vec();
    for tag in children(tags, TAG) {
        let tag = tag?;
        if selection.removes_tag(tag.data)? {
            out[tag.position..][..9].copy_from_slice(&void_header(tag.bytes.len()));
        }
    }
    renew_checksum(&mut out)?;
    Ok(out)
}

/// The parts of a cluster that stay. Neighbours are one part, so a cluster has few of them.
pub fn clean_cluster<'a>(cluster: &'a [u8], selection: &Selection) -> Result<Vec<&'a [u8]>> {
    let mut kept: Vec<std::ops::Range<usize>> = Vec::new();
    for element in elements(cluster) {
        let element = element?;
        if !stays_in_cluster(&element, selection)? {
            continue;
        }
        let end = element.position + element.bytes.len();
        match kept.last_mut().filter(|last| last.end == element.position) {
            Some(last) => last.end = end,
            None => kept.push(element.position..end),
        }
    }
    Ok(kept.into_iter().map(|part| &cluster[part]).collect())
}

fn stays_in_cluster(element: &Element, selection: &Selection) -> Result<bool> {
    let block = match element.id {
        TIMESTAMP => return Ok(true),
        // They are optional, and they are wrong in the new file.
        SILENT_TRACKS | POSITION | PREV_SIZE | VOID | CRC32 => return Ok(false),
        SIMPLE_BLOCK => element.data,
        BLOCK_GROUP => find(element.data, BLOCK)?.context(DAMAGED)?,
        id => bail!("an unknown element {id:X} in a cluster, the file is damaged"),
    };
    Ok(selection.keeps(crate::ebml::block_track(block)?))
}

/// The seek index with the new positions of the clusters.
pub fn clean_cues(cues: &[u8], selection: &Selection, new_positions: &HashMap<u64, u64>) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for point in children(cues, CUE_POINT) {
        let point = point?.data;
        let mut kept = Vec::new();
        for cue in children(point, CUE_TRACK_POSITIONS) {
            if let Some(cue) = clean_cue(cue?.data, selection, new_positions)? {
                write(&mut kept, CUE_TRACK_POSITIONS, &cue);
            }
        }
        if !kept.is_empty() {
            // The time goes first: ExoPlayer (Android) ignores the positions before it, and then it cannot seek.
            let mut clean = Vec::new();
            write_number(&mut clean, CUE_TIME, find(point, CUE_TIME)?.map_or(0, number));
            clean.extend(kept);
            write(&mut out, CUE_POINT, &clean);
        }
    }
    Ok(out)
}

fn clean_cue(cue: &[u8], selection: &Selection, new_positions: &HashMap<u64, u64>) -> Result<Option<Vec<u8>>> {
    let track = find_number(cue, CUE_TRACK)?.filter(|track| selection.keeps(*track));
    let position = find_number(cue, CUE_CLUSTER_POSITION)?.and_then(|position| new_positions.get(&position));
    let (Some(track), Some(position)) = (track, position) else { return Ok(None) };
    let mut out = Vec::new();
    write_number(&mut out, CUE_TRACK, track);
    write_number(&mut out, CUE_CLUSTER_POSITION, *position);
    // The other fields say where the block is inside the cluster. They are optional, and they are wrong in the new file.
    if let Some(duration) = find(cue, CUE_DURATION)? {
        write(&mut out, CUE_DURATION, duration);
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mkv::tests::{entry, select};

    fn block(track: u8) -> Vec<u8> {
        let mut out = Vec::new();
        write(&mut out, SIMPLE_BLOCK, &[0x80 | track, 0, 0, 0, 7, 7]);
        out
    }

    #[test]
    fn a_hidden_track_changes_only_its_type_and_the_first_letter_of_its_codec() {
        let selection = select(&[entry(1, 1, true), entry(2, 2, true), entry(3, 2, false)], &[3]).unwrap();
        let tracks = |changed: &[(u64, u64, bool, &str)]| {
            let mut out = Vec::new();
            for (number, kind, is_default, codec) in changed {
                let mut entry = entry(*number, *kind, *is_default);
                write(&mut entry, CODEC_ID, codec.as_bytes());
                write(&mut out, TRACK_ENTRY, &entry);
            }
            out
        };
        let hidden = hide_tracks(&tracks(&[(1, 1, true, "V_AV1"), (2, 2, true, "A_AC3"), (3, 2, false, "A_AAC")]), &selection).unwrap();
        assert_eq!(hidden, tracks(&[(1, 1, true, "V_AV1"), (2, HIDDEN.into(), true, "a_AC3"), (3, 2, true, "A_AAC")]));
    }

    #[test]
    fn a_cluster_loses_the_fields_that_are_wrong_in_the_new_file() {
        let selection = select(&[entry(1, 1, true)], &[]).unwrap();
        let mut cluster = Vec::new();
        [SILENT_TRACKS, POSITION, PREV_SIZE].into_iter().for_each(|id| write_number(&mut cluster, id, 5));
        assert_eq!(clean_cluster(&[cluster, block(1)].concat(), &selection).unwrap(), [block(1)]);
    }

    #[test]
    fn neighbours_in_a_cluster_become_one_part() {
        let selection = select(&[entry(1, 1, true), entry(2, 2, true), entry(3, 2, false)], &[2]).unwrap();
        let mut time = Vec::new();
        write_number(&mut time, TIMESTAMP, 5);
        let cluster = [time.clone(), block(1), block(2), block(3), block(3), block(1)].concat();
        assert_eq!(clean_cluster(&cluster, &selection).unwrap(), [[time, block(1), block(2)].concat(), block(1)]);
        assert!(clean_cluster(&[0x42, 0x80, 0x80], &selection).is_err(), "an unknown element is damage");
    }

    #[test]
    fn cues_get_the_new_positions_and_lose_removed_tracks() {
        let selection = select(&[entry(1, 1, true), entry(2, 2, true), entry(3, 2, false)], &[2]).unwrap();
        let cues = |track, position| {
            let (mut cue, mut point, mut out) = (Vec::new(), Vec::new(), Vec::new());
            write_number(&mut cue, CUE_TRACK, track);
            write_number(&mut cue, CUE_CLUSTER_POSITION, position);
            write_number(&mut point, CUE_TIME, 9);
            write(&mut point, CUE_TRACK_POSITIONS, &cue);
            write(&mut out, CUE_POINT, &point);
            out
        };
        let clean = |old: &[u8]| clean_cues(old, &selection, &HashMap::from([(1000, 700)])).unwrap();
        assert_eq!(clean(&[cues(1, 1000), cues(3, 1000), cues(1, 5)].concat()), cues(1, 700));
        assert_eq!(clean(&cues(3, 1000)), [], "nothing is left");
    }
}
