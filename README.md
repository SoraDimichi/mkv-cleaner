# mkv-cleaner - Remove tracks from MKV files, fast and without encoding

## About

`mkv-cleaner` removes audio and subtitle tracks from a Matroska file (`.mkv`). A movie often has many dubs and
subtitles that you never use. This program writes a smaller file with only the tracks that you want. The video always
stays, and its quality does not change, because the program copies the data and does not encode it.

It is a small command line tool in the suckless spirit: one file, two commands, no configuration. It needs no other
program, also not ffmpeg. It works on Linux, macOS and Windows, on x86_64 and ARM64.

## Features

- Shows all tracks with their language, title, size and number of subtitle lines, for people and for scripts.
- Keeps chapters, fonts, tags, default flags and the seek index correct.
- Never overwrites a file. The new file gets its name only when it is complete.
- Can compare the new file with the source and then delete the source.
- Can hide tracks in the file itself in milliseconds.
- Uses the full speed of the disk, see [Benchmarks](#benchmarks).

## Usage

```sh
mkv-cleaner movie.mkv --info                   # show the tracks and their numbers
mkv-cleaner movie.mkv --keep 5,7               # write a smaller movie.clean.mkv with only these tracks
mkv-cleaner movie.mkv --keep 5,7 --delete      # the same, then check the new file and delete movie.mkv
mkv-cleaner movie.mkv --keep 5,7 --lazy        # only hide the other tracks in movie.mkv, the size stays the same
```

`--info` prints one line for each track, with tabs between the fields:

```
27.1 minutes
track  type       language  title  codec            size       lines  flags
1      video      eng              V_MPEG4/ISO/AVC  1889.4 MB         default
2      audio      rus       LF     A_AC3            78.1 MB           default
5      audio      eng       Eng    A_EAC3           130.2 MB          original
6      subtitles  rus       Forc   S_TEXT/UTF8      0.0 MB     8      default
7      subtitles  rus       Rus    S_TEXT/UTF8      0.0 MB     341
```

The exit code is 0 for success and 1 for an error. After an error, your file is the same as before. Only
`--lazy` writes to the file itself, so a disk error can leave a part of the change in it.

## Installation

Download the program for your system from [Releases](https://github.com/SoraDimichi/mkv-cleaner/releases) and unpack it.
There is one file for each system: Linux, Windows and macOS, x86_64 and aarch64.

### Build from source

You need [Rust](https://rustup.rs) and a 64-bit system.

```sh
cargo install --git https://github.com/SoraDimichi/mkv-cleaner
```

## How it works

A Matroska file is a list of elements. Small ones describe the movie. Clusters contain the video, audio and subtitles,
mixed in small blocks. So a track is not in one place, and a smaller file always means a copy.

```mermaid
flowchart LR
    source[(movie.mkv)] --> read["<b>read</b><br/>64 MB, directly<br/>from the disk"]
    read --> elements["<b>split</b><br/>into elements"]
    elements --> tracks["track list, tags:<br/>only kept tracks"]
    elements --> clusters["clusters:<br/>only kept blocks"]
    elements --> cues["seek index:<br/>new positions"]
    elements --> other["chapters, fonts:<br/>no change"]
    tracks --> write
    clusters --> write
    other --> write
    cues -- at the end --> write["<b>write</b><br/>while the next<br/>turn is prepared"]
    write --> part[(movie.clean.mkv.part)]
    part -- "--delete: read it again,<br/>compare the checksum" --> check{same?}
    check -- yes --> done[(movie.clean.mkv)]
    check -- no --> stop[error, the source stays]
```

Each module has one job. An arrow means "uses":

```mermaid
flowchart TD
    main["<b>main</b><br/>command line"] --> clean["<b>clean</b><br/>copy, check, hide"]
    main --> disk
    main --> mkv["<b>mkv</b><br/>what is in the file,<br/>and which tracks stay"]
    clean --> edit["<b>edit</b><br/>the rules, only bytes<br/>in and bytes out"]
    clean --> disk["<b>disk</b><br/>fast reading and writing,<br/>knows nothing about video"]
    disk --> system["<b>system</b><br/>everything that is different<br/>on Linux, macOS and Windows"]
    clean --> mkv
    edit --> mkv
    mkv --> ebml["<b>ebml</b><br/>elements and numbers"]
    edit --> ebml
    clean --> ebml
```

Four things make it fast:

- It reads and writes directly, without the cache of the system. The cache would copy all data two more times.
- The threads prepare the next turn while the disk writes the last one.
- A fast disk gets two read requests at the same time. A hard disk gets one, because two make it slower.
- A file that is in memory already comes from there.

`--lazy` is different. It gives the other tracks a type that players skip, and changes only some bytes in the headers.
The same command without `--lazy` removes the data later.

## Limits

- `--lazy` is tested with ffmpeg 7.1 and 8.1. Players in a TV are not tested.
- `--lazy` changes the file itself, so it also changes all hard links to it. The program cannot undo it.
- Live recordings with clusters of unknown size and encrypted blocks give an error.
- A file with more than one segment gives an error for a copy. `--info` and `--lazy` use only the first segment.
- `--delete` refuses a file that does not say its size, because a program can still write it. It also keeps a source that
  changed during the copy.
- Chapters that belong to only one track can still name a removed track.
- On macOS, reading and writing use the cache of the system.

## Benchmarks

A 2.3 GB episode with 5 tracks, 3 stay. Median of 10 runs. Each run ends when all data is on the disk.

| Command | File on the disk | mkv-cleaner is | File in memory | mkv-cleaner is |
|---|---|---|---|---|
| `mkv-cleaner --keep` | **0.95 s** | | **1.38 s** | |
| `ffmpeg -c copy` | 4.44 s | **4.7x faster** | 2.05 s | **1.5x faster** |
| `mkv-strip` | 5.18 s | **5.5x faster** | 3.91 s | **2.8x faster** |
| `mkv-cleaner --keep --delete` | 1.47 s | | 1.96 s | |

- **File on the disk** is the normal case. **File in memory** is the best case for the other tools: the complete file is
  in the cache of Windows.
- Only `--delete` checks the result. `mkv-strip` writes no seek index.
- All are native Windows programs. `mkv-cleaner` and `mkv-strip` 0.2.14 are compiled from source with the same compiler
  (rustc 1.100, MSVC, release). ffmpeg is version 8.1.3 for Windows.
- Measured on an NVMe disk with `hyperfine`. The computer had other work at the same time.
- A hard disk is not measured. There the disk is the limit, so expect about the same time for all tools.

## License

[MIT](LICENSE)
