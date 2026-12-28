# mkv-cleaner

Removes audio and subtitle tracks from an MKV file. Fast, without encoding, and without ffmpeg.

```sh
mkv-cleaner movie.mkv --info                 # show the tracks and their numbers
mkv-cleaner movie.mkv --keep 5,7             # write movie.clean.mkv with only the video and these tracks
mkv-cleaner movie.mkv --keep 5,7 --delete    # the same, then check the new file and delete movie.mkv
mkv-cleaner movie.mkv --keep 5,7 --lazy      # only hide the other tracks in movie.mkv, the size stays the same
```

## Installation

Download the program for Linux, macOS or Windows from [Releases](https://github.com/SoraDimichi/mkv-cleaner/releases).

Or build it from source with [Rust](https://rustup.rs):

```sh
cargo install --git https://github.com/SoraDimichi/mkv-cleaner
```

## How it works

```mermaid
flowchart LR
    source[(movie.mkv)] --> read[read 64 MB] --> filter[drop the blocks<br/>of removed tracks] --> write[write] --> result[(movie.clean.mkv)]
    write -- next 64 MB --> read
```

It is fast because it reads and writes big parts directly on the disk, not through the system cache (except on macOS).

## Limits

- `--lazy` changes the file itself and cannot be undone. Not all players are tested.
- Unfinished live recordings and encrypted tracks can give an error.
- A copy of a file with more than one segment gives an error.

## Benchmarks

2.3 GB file, 3 of 5 tracks stay, Windows, NVMe disk, median of 10 runs. Measured with a version before 0.1.0.

| | From the disk | From memory |
|---|---|---|
| **mkv-cleaner** | **0.95 s** | **1.38 s** |
| ffmpeg 8.1.3 `-c copy` | 4.44 s | 2.05 s |
| mkv-strip 0.2.14 | 5.18 s | 3.91 s |

## License

[MIT](LICENSE)
