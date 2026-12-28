//! Fast reading and writing of big files. This module knows nothing about video.
use crate::system;
use anyhow::{Context, Result, ensure};
use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

/// The program reads this much, then writes it. A hard disk loses most time when it moves between two files.
/// It is small in debug builds, so the tests cross many turns.
pub const TURN: usize = if cfg!(debug_assertions) { 64 << 10 } else { 64 << 20 };
pub const THREADS: usize = 4;
/// Direct disk access needs memory, positions and sizes in multiples of this.
const SECTOR: usize = 4096;
/// A disk that reads one turn in this time reads more than 1 GB/s, so it is not a hard disk.
const FAST: Duration = Duration::from_millis(64);

/// Memory for direct disk access: it starts at a multiple of SECTOR.
struct Buffer {
    memory: Vec<u8>,
    start: usize,
}

impl Buffer {
    fn new(size: usize) -> Self {
        let memory = vec![0; size + SECTOR];
        Self { start: memory.as_ptr().align_offset(SECTOR), memory }
    }

    fn range(&self) -> Range<usize> {
        self.start..self.start + self.memory.len() - SECTOR
    }

    fn data(&self) -> &[u8] {
        &self.memory[self.range()]
    }

    fn data_mut(&mut self) -> &mut [u8] {
        let range = self.range();
        &mut self.memory[range]
    }

    /// Makes the buffer bigger if necessary. The first "used" bytes stay.
    fn reserve(&mut self, size: usize, used: usize) {
        if size > self.data().len() {
            let mut bigger = Self::new(size + TURN);
            bigger.data_mut()[..used].copy_from_slice(&self.data()[..used]);
            *self = bigger;
        }
    }
}

/// A file with direct disk access: no copy through the cache of the system, and the blocks can be big.
/// Some file systems, for example tmpfs, do not have it. Then the file changes to normal access.
struct DirectFile {
    path: PathBuf,
    file: File,
    options: OpenOptions,
    is_direct: bool,
}

impl DirectFile {
    fn open(path: &Path, options: OpenOptions) -> io::Result<Self> {
        let mut direct = options.clone();
        system::ask_direct_access(&mut direct);
        let (file, is_direct) = match direct.open(path) {
            Ok(file) => (file, true),
            Err(_) => (options.open(path)?, false),
        };
        Ok(Self { path: path.into(), file, options, is_direct })
    }

    /// Runs one operation at a place in the file. If the disk refuses direct access, it runs again with normal access.
    fn at<T>(&mut self, place: u64, mut work: impl FnMut(&mut File) -> io::Result<T>) -> io::Result<T> {
        let mut run = |file: &mut File| {
            file.seek(SeekFrom::Start(place))?;
            work(file)
        };
        match run(&mut self.file) {
            Err(error) if self.is_direct && error.kind() == ErrorKind::InvalidInput => {
                (self.file, self.is_direct) = (self.options.open(&self.path)?, false);
                run(&mut self.file)
            }
            result => result,
        }
    }

    /// Fills "room" from the file. Only the end of the file, which is at "len", gives less.
    fn read(&mut self, place: u64, room: &mut [u8], len: u64) -> io::Result<usize> {
        let wanted = room.len().min(usize::try_from(len.saturating_sub(place)).unwrap_or(usize::MAX));
        let mut filled = 0;
        while filled < wanted {
            match self.at(place + filled as u64, |file| file.read(&mut room[filled..]))? {
                0 => return Err(ErrorKind::UnexpectedEof.into()),
                read => filled += read,
            }
        }
        Ok(filled)
    }
}

/// Reads a file from the start to the end in big turns.
pub struct Reader {
    files: [DirectFile; 2],
    buffer: Buffer,
    /// The bytes in the buffer that nobody used yet.
    unused: Range<usize>,
    /// The place in the file after the last turn.
    place: u64,
    len: u64,
    is_fast: bool,
}

impl Reader {
    /// "start" is the first interesting byte. It must be in the first turn.
    pub fn open(path: &Path, start: usize) -> Result<Self> {
        let mut options = File::options();
        options.read(true);
        // A direct read of a file that is in memory is slow, because the system must first remove it from there.
        let is_cached = is_cached(path)?;
        let open = || if is_cached { open_normal(path, &options) } else { DirectFile::open(path, options.clone()) };
        let len = path.metadata()?.len();
        let mut reader = Self { files: [open()?, open()?], buffer: Buffer::new(2 * TURN), unused: 0..0, place: 0, len, is_fast: false };
        let clock = Instant::now();
        reader.next_turn(0)?;
        reader.is_fast = clock.elapsed() < FAST;
        reader.unused.start = start.min(reader.unused.end);
        Ok(reader)
    }

    pub fn data(&self) -> &[u8] {
        &self.buffer.data()[self.unused.clone()]
    }

    /// Reads more. The last "rest" bytes stay in front of it, because the caller did not use them yet.
    pub fn next_turn(&mut self, rest: usize) -> Result<()> {
        ensure!(self.place < self.len, "the file is shorter than its header says");
        // The new data must start at a multiple of SECTOR.
        let next = rest.next_multiple_of(SECTOR);
        self.buffer.data_mut().copy_within(self.unused.end - rest..self.unused.end, 0);
        self.buffer.reserve(next + TURN, rest);
        self.buffer.data_mut().copy_within(..rest, next - rest);
        let read = self.read(next)?;
        self.place += read as u64;
        self.unused = next - rest..next + read;
        Ok(())
    }

    /// An SSD reads two halves at the same time almost twice as fast, but a hard disk gets slower.
    fn read(&mut self, start: usize) -> io::Result<usize> {
        let [first, second] = &mut self.files;
        let room = &mut self.buffer.data_mut()[start..start + TURN];
        let (place, len) = (self.place, self.len);
        if !self.is_fast {
            return first.read(place, room, len);
        }
        let (left, right) = room.split_at_mut(TURN / 2);
        thread::scope(|scope| {
            let right = scope.spawn(|| second.read(place + TURN as u64 / 2, right, len));
            Ok(first.read(place, left, len)? + right.join().expect("a read does not panic")?)
        })
    }
}

fn open_normal(path: &Path, options: &OpenOptions) -> io::Result<DirectFile> {
    Ok(DirectFile { path: path.into(), file: options.open(path)?, options: options.clone(), is_direct: false })
}

/// A page in memory answers in about 1 µs, a page on a disk needs 50 µs or more. After 5 slow pages the test ends.
fn is_cached(path: &Path) -> Result<bool> {
    let mut file = File::open(path)?;
    let step = file.metadata()?.len() / 64;
    let mut slow = 0;
    for part in 0..64 {
        let clock = Instant::now();
        file.seek(SeekFrom::Start(step * part))?;
        file.read_exact(&mut [0])?;
        slow += u32::from(clock.elapsed() > Duration::from_micros(30));
        if slow == 5 {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Writes a new file. Nobody else sees it before "publish", and without "publish" it disappears again.
pub struct Writer {
    path: PathBuf,
    file: DirectFile,
    /// The last turn, and this turn.
    buffers: [Buffer; 2],
    /// Bytes of the last turn that are not on the disk yet, always full sectors.
    ready: usize,
    /// Bytes of this turn.
    filled: usize,
    /// Bytes on the disk.
    written: u64,
}

/// A complete new file, still with its temporary name.
pub struct NewFile(PathBuf);

impl Writer {
    pub fn create(path: &Path) -> Result<(NewFile, Self)> {
        // Never an existing file: it can be the work of another program, or a link to something important.
        File::create_new(path)?;
        let new_file = NewFile(path.into());
        let mut options = File::options();
        options.write(true);
        let file = DirectFile::open(path, options)?;
        let buffers = [Buffer::new(2 * TURN), Buffer::new(2 * TURN)];
        Ok((new_file, Self { path: path.into(), file, buffers, ready: 0, filled: 0, written: 0 }))
    }

    /// Writes the last turn to the disk while the threads copy this one. So the disk never waits for them.
    pub fn write(&mut self, parts: &[Cow<[u8]>]) -> Result<()> {
        let end = self.filled + parts.iter().map(|part| part.len()).sum::<usize>();
        let [last, this] = &mut self.buffers;
        this.reserve(end.next_multiple_of(SECTOR), self.filled);
        let ready = &last.data()[..self.ready];
        thread::scope(|scope| {
            let written = scope.spawn(|| self.file.at(self.written, |file| file.write_all(ready)));
            copy(parts, &mut this.data_mut()[self.filled..end]);
            written.join().expect("a write does not panic")
        })?;
        self.written += self.ready as u64;
        // Direct access writes only full sectors. The rest starts the next turn.
        self.ready = end / SECTOR * SECTOR;
        self.filled = end - self.ready;
        last.data_mut()[..self.filled].copy_from_slice(&this.data()[self.ready..end]);
        self.buffers.swap(0, 1);
        Ok(())
    }

    /// Writes the rest, then "patch" at an earlier place. After that the data is safe on the disk.
    pub fn finish(mut self, place: u64, patch: &[u8]) -> Result<()> {
        self.write(&[])?;
        let last = &self.buffers[1].data()[..self.filled.next_multiple_of(SECTOR)];
        self.file.at(self.written, |file| file.write_all(last))?;
        let len = self.written + self.filled as u64;
        drop(self.file);
        // The last step is not in full sectors, so it needs a normal handle.
        let mut file = File::options().write(true).open(&self.path)?;
        file.seek(SeekFrom::Start(place))?;
        file.write_all(patch)?;
        file.set_len(len)?;
        Ok(file.sync_all()?)
    }
}

impl NewFile {
    /// Gives the file its real name.
    pub fn publish(self, target: &Path) -> Result<()> {
        // "rename" replaces a file without a question, so this takes the name first. It fails if the name exists.
        File::create_new(target).with_context(|| target.display().to_string())?;
        std::fs::rename(&self.0, target).inspect_err(|_| _ = std::fs::remove_file(target))?;
        // The temporary name is free now, so "drop" must not delete it.
        std::mem::forget(self);
        let folder = target.parent().filter(|folder| !folder.as_os_str().is_empty());
        system::save_folder(folder.unwrap_or(Path::new("."))).context("the new file is complete, but its folder is not safe on the disk")
    }
}

impl Drop for NewFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// An error if something has this name already, also a broken link.
pub fn ensure_free(path: &Path) -> Result<()> {
    ensure!(path.symlink_metadata().is_err(), "{} exists already, please move or delete it first", path.display());
    Ok(())
}

/// Copies all parts into "room", one after the other. Threads share the work.
fn copy(parts: &[Cow<[u8]>], mut room: &mut [u8]) {
    thread::scope(|scope| {
        for share in parts.chunks(parts.len().div_ceil(THREADS).max(1)) {
            let (mut place, rest) = std::mem::take(&mut room).split_at_mut(share.iter().map(|part| part.len()).sum());
            room = rest;
            scope.spawn(move || {
                for part in share {
                    let (here, rest) = std::mem::take(&mut place).split_at_mut(part.len());
                    here.copy_from_slice(part);
                    place = rest;
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_that_direct_access_refuses_works_with_normal_access() {
        // Next to the test program, because a folder for temporary files is often in memory.
        let path = std::env::current_exe().unwrap().with_extension("direct-test");
        std::fs::write(&path, [7; 5000]).unwrap();
        let mut options = File::options();
        options.read(true);
        let mut file = DirectFile::open(&path, options).unwrap();
        let byte = file.at(4999, |file| {
            let mut byte = [0];
            file.read_exact(&mut byte).map(|()| byte)
        });
        assert_eq!(byte.unwrap(), [7]);
        std::fs::remove_file(&path).unwrap();
    }
}
