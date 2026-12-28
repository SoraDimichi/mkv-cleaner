//! EBML, the format below Matroska: a file is a tree of elements, each with an ID, a size and data.
//! Elements stay as bytes, so data that the program does not know does not change.
use anyhow::{Context, Result, ensure};
use std::ops::Range;

pub const DAMAGED: &str = "the data is damaged";
pub const VOID: u32 = 0xEC;
pub const CRC32: u32 = 0xBF;

#[derive(Clone, Copy)]
pub struct Element<'a> {
    pub id: u32,
    pub data: &'a [u8],
    /// The complete element with its header.
    pub bytes: &'a [u8],
    /// The place of the element in its parent.
    pub position: usize,
}

impl Element<'_> {
    /// The place of the data in the parent.
    pub fn data_range(&self) -> Range<usize> {
        let end = self.position + self.bytes.len();
        end - self.data.len()..end
    }
}

/// The number at the start with its length mark, and its length. The zero bits at the start give the length.
fn marked(bytes: &[u8], max: usize) -> Result<(u64, usize)> {
    let len = bytes.first().map_or(9, |byte| byte.leading_zeros() as usize + 1);
    ensure!(len <= max && len <= bytes.len(), DAMAGED);
    Ok((number(&bytes[..len]), len))
}

/// The number without its length mark. All bits set means "unknown".
fn vint(bytes: &[u8]) -> Result<(Option<u64>, usize)> {
    let (marked, len) = marked(bytes, 8)?;
    let mask = (1 << (7 * len)) - 1;
    Ok(((marked & mask != mask).then_some(marked & mask), len))
}

/// The ID, the data size and the length of the header. A live recording can have no size.
pub fn header(bytes: &[u8]) -> Result<(u32, Option<u64>, usize)> {
    let (id, id_len) = marked(bytes, 4)?;
    let (size, size_len) = vint(&bytes[id_len..])?;
    Ok((id as u32, size, id_len + size_len))
}

pub fn element(parent: &[u8], position: usize) -> Result<Element<'_>> {
    let bytes = parent.get(position..).context(DAMAGED)?;
    let (id, size, len) = header(bytes)?;
    // shortcut: no live recordings without sizes, add them when somebody has such a file.
    let size = size.context("an element without a size, live recordings are not supported")?;
    ensure!(size <= (bytes.len() - len) as u64, DAMAGED);
    let bytes = &bytes[..len + size as usize];
    Ok(Element { id, data: &bytes[len..], bytes, position })
}

pub fn elements(parent: &[u8]) -> impl Iterator<Item = Result<Element<'_>>> {
    let mut position = 0;
    std::iter::from_fn(move || {
        if position == parent.len() {
            return None;
        }
        let element = element(parent, position);
        position = element.as_ref().map_or(parent.len(), |element| position + element.bytes.len());
        Some(element)
    })
}

/// The elements with the given ID. An error stays in the list, so damaged data is not skipped.
pub fn children(parent: &[u8], id: u32) -> impl Iterator<Item = Result<Element<'_>>> {
    elements(parent).filter(move |element| !matches!(element, Ok(element) if element.id != id))
}

pub fn find_element(parent: &[u8], id: u32) -> Result<Option<Element<'_>>> {
    children(parent, id).next().transpose()
}

pub fn find(parent: &[u8], id: u32) -> Result<Option<&[u8]>> {
    Ok(find_element(parent, id)?.map(|element| element.data))
}

pub fn find_number(parent: &[u8], id: u32) -> Result<Option<u64>> {
    Ok(find(parent, id)?.map(number))
}

pub fn find_text(parent: &[u8], id: u32) -> Result<Option<String>> {
    Ok(find(parent, id)?.map(text))
}

/// The first element, or "None" if its end is not in memory yet. "left" is the size of the rest of the parent.
pub fn first_if_complete(data: &[u8], left: usize) -> Result<Option<Element<'_>>> {
    if left == 0 || data.len() < left.min(12) {
        return Ok(None);
    }
    let (_, size, len) = header(data)?;
    let size = size.unwrap_or(0).saturating_add(len as u64);
    ensure!(size <= left as u64, DAMAGED);
    if size > data.len() as u64 { Ok(None) } else { element(data, 0).map(Some) }
}

/// The track number at the start of a block.
pub fn block_track(block: &[u8]) -> Result<u64> {
    vint(block)?.0.context(DAMAGED)
}

pub fn number(data: &[u8]) -> u64 {
    data.iter().fold(0, |number, byte| number << 8 | u64::from(*byte))
}

pub fn text(data: &[u8]) -> String {
    String::from_utf8_lossy(data).trim_end_matches('\0').to_owned()
}

pub fn write_header(out: &mut Vec<u8>, id: u32, size: usize) {
    out.extend(&id.to_be_bytes()[id.leading_zeros() as usize / 8..]);
    let size = size as u64;
    let len = (1..8).find(|len| size < (1 << (7 * len)) - 1).unwrap_or(8);
    out.extend(&(size | 1 << (7 * len)).to_be_bytes()[8 - len..]);
}

pub fn write(out: &mut Vec<u8>, id: u32, data: &[u8]) {
    write_header(out, id, data.len());
    out.extend(data);
}

pub fn write_number(out: &mut Vec<u8>, id: u32, number: u64) {
    write(out, id, &number.to_be_bytes()[(number.leading_zeros() as usize / 8).min(7)..]);
}

/// The header of an empty space with the given length, 9 bytes or more: its ID and an 8-byte size.
pub fn void_header(len: usize) -> [u8; 9] {
    let mut header = [VOID as u8; 9];
    header[1..].copy_from_slice(&fixed_size(len - 9));
    header
}

/// A size that always needs 8 bytes, so it can change later.
pub fn fixed_size(size: usize) -> [u8; 8] {
    (size as u64 | 1 << 56).to_be_bytes()
}

/// Some programs write a checksum as the first element. It covers all elements after it.
pub fn renew_checksum(data: &mut [u8]) -> Result<()> {
    let first = elements(data).next().transpose()?.filter(|first| first.id == CRC32 && first.data.len() == 4);
    if let Some(place) = first.map(|first| first.data_range()) {
        let sum = crc32fast::hash(&data[place.end..]);
        data[place].copy_from_slice(&sum.to_le_bytes());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_numbers_survive_at_each_length_limit() {
        for size in [0, 126, 127, 128, 16_382, 16_383, 2_097_151] {
            let mut bytes = Vec::new();
            write(&mut bytes, 0x1F43B675, &vec![7; size]);
            let element = element(&bytes, 0).unwrap();
            assert_eq!((element.id, element.data.len(), element.bytes.len()), (0x1F43B675, size, bytes.len()));
        }
        for value in [0, 1, 255, 256, u64::MAX] {
            let mut bytes = Vec::new();
            write_number(&mut bytes, 0xD7, value);
            assert_eq!(number(find(&bytes, 0xD7).unwrap().unwrap()), value);
        }
    }

    #[test]
    fn an_element_longer_than_its_parent_is_an_error() {
        assert!(elements(&[0xA3, 0x85, 1, 2]).next().unwrap().is_err());
        assert!(elements(&[0, 0, 0, 0, 0]).next().unwrap().is_err());
        assert!(elements(&[0x1F, 0x43]).next().unwrap().is_err());
    }

    #[test]
    fn a_renewed_checksum_is_the_same_as_the_one_from_ffmpeg() {
        // The info element of a file that ffmpeg made: a checksum element of 6 bytes, then the other elements.
        let from_ffmpeg = [
            0xbf, 0x84, 0x23, 0x7c, 0x2e, 0xde, 0x2a, 0xd7, 0xb1, 0x83, 0x0f, 0x42, 0x40, 0x4d, 0x80, 0x8c, 0x4c, 0x61, 0x76, 0x66, 0x36,
            0x31, 0x2e, 0x37, 0x2e, 0x31, 0x30, 0x33, 0x57, 0x41, 0x8c, 0x4c, 0x61, 0x76, 0x66, 0x36, 0x31, 0x2e, 0x37, 0x2e, 0x31, 0x30,
            0x33, 0x73, 0xa4, 0x90, 0x74, 0x17, 0x92, 0xc7, 0x2c, 0xec, 0x13, 0x13, 0x72, 0x09, 0xbb, 0x4a, 0x66, 0x20, 0xf2, 0xa8, 0x44,
            0x89, 0x88, 0x40, 0xed, 0x4c, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let mut data = from_ffmpeg;
        data[2..6].fill(0);
        renew_checksum(&mut data).unwrap();
        assert_eq!(data, from_ffmpeg);
    }

    #[test]
    fn only_a_checksum_element_gets_a_new_checksum() {
        let without_checksum = [0xD7, 0x84, 1, 2, 3, 4, 0xEC, 0x80];
        let mut data = without_checksum;
        renew_checksum(&mut data).unwrap();
        assert_eq!(data, without_checksum);
    }

    #[test]
    fn an_incomplete_element_waits_and_a_too_long_one_is_an_error() {
        let bytes = [0xA3, 0x85, 1, 2, 3, 4, 5, 0xEC, 0x80];
        assert!(first_if_complete(&bytes[..4], 9).is_ok_and(|element| element.is_none()), "the header is not sure to be complete");
        assert_eq!(first_if_complete(&bytes, 9).unwrap().unwrap().data, [1, 2, 3, 4, 5]);
        assert!(first_if_complete(&bytes, 6).is_err(), "the element ends after its parent");
        assert!(first_if_complete(&[], 0).unwrap().is_none());
    }
}
