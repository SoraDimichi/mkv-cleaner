mod clean;
mod disk;
mod ebml;
mod edit;
mod mkv;
mod system;

use anyhow::{Context, Result, bail, ensure};
use mkv::{Kind, Movie, Selection, Track};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

const USAGE: &str = "\
Removes tracks and subtitles from one MKV file, without encoding. The video always stays.

mkv-cleaner FILE --info        show the tracks and their numbers
mkv-cleaner FILE --keep 5,7    write a smaller NAME.clean.mkv with only these tracks
    --delete                   then check the new file and delete FILE
    --lazy                     only hide the other tracks in FILE: milliseconds, but the size stays the same";

enum Command {
    Help,
    Info(PathBuf),
    Keep(PathBuf, HashSet<u64>, Mode),
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Copy,
    CopyAndDelete,
    Lazy,
}

fn main() -> ExitCode {
    match read_args(env::args_os().skip(1)).and_then(read_command).and_then(run) {
        Ok(message) => {
            // No panic when the reader closes the pipe early, for example "head".
            let _ = writeln!(io::stdout(), "{message}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("mkv-cleaner: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// The words of the command line, sorted but not yet checked together.
#[derive(Default)]
struct Args {
    files: Vec<PathBuf>,
    options: HashSet<String>,
    numbers: Option<HashSet<u64>>,
}

fn read_args(mut words: impl Iterator<Item = OsString>) -> Result<Args> {
    let mut args = Args::default();
    while let Some(word) = words.next() {
        match word.to_str() {
            Some("--keep") => {
                ensure!(args.numbers.is_none(), "please use --keep only once, with all tracks: --keep 5,7");
                args.numbers = Some(read_numbers(words.next())?);
            }
            Some(option @ ("--help" | "-h" | "--info" | "--delete" | "--lazy")) => _ = args.options.insert(option.to_owned()),
            Some(option) if option.starts_with('-') => bail!("no option {option}\n\n{USAGE}"),
            _ => args.files.push(PathBuf::from(word)),
        }
    }
    Ok(args)
}

fn read_command(mut args: Args) -> Result<Command> {
    let has = |option| args.options.contains(option);
    if has("--help") || has("-h") {
        return Ok(Command::Help);
    }
    ensure!(args.files.len() < 2, "only one file at a time\n\n{USAGE}");
    let file = args.files.pop().context(USAGE)?;
    match (has("--info"), args.numbers) {
        (true, None) => Ok(Command::Info(file)),
        (false, Some(numbers)) => Ok(Command::Keep(file, numbers, read_mode(has("--delete"), has("--lazy"))?)),
        _ => bail!("please use --info or --keep\n\n{USAGE}"),
    }
}

fn read_mode(delete: bool, lazy: bool) -> Result<Mode> {
    match (delete, lazy) {
        (false, false) => Ok(Mode::Copy),
        (true, false) => Ok(Mode::CopyAndDelete),
        (false, true) => Ok(Mode::Lazy),
        (true, true) => bail!("--lazy changes FILE itself, so --delete would delete the result"),
    }
}

fn read_numbers(list: Option<OsString>) -> Result<HashSet<u64>> {
    let list = list.context("--keep needs track numbers from --info, for example --keep 5,7")?;
    let number = |text: &str| text.trim().parse().with_context(|| format!("\"{text}\" is not a track number"));
    list.to_string_lossy().split(',').map(number).collect()
}

fn run(command: Command) -> Result<String> {
    let read = |file: &Path| mkv::read(file).with_context(|| file.display().to_string());
    match command {
        Command::Help => Ok(USAGE.into()),
        Command::Info(file) => Ok(table(&read(&file)?)),
        Command::Keep(file, numbers, mode) => {
            let movie = read(&file)?;
            let selection = Selection::new(&movie, numbers)?;
            keep(&movie, &selection, mode).with_context(|| file.display().to_string())
        }
    }
}

fn keep(movie: &Movie, selection: &Selection, mode: Mode) -> Result<String> {
    // The data of hidden tracks is still in the file, so a copy without them is useful.
    let is_done = |track: &Track| selection.keeps(track.number) || mode == Mode::Lazy && track.kind == Kind::Hidden;
    if movie.tracks.iter().all(is_done) {
        return Ok(format!("{}: nothing to remove", movie.path.display()));
    }
    if mode == Mode::Lazy {
        clean::hide(movie, selection)?;
        return Ok(format!("{}: only the tracks in --keep are visible, the size is the same", movie.path.display()));
    }
    copy(movie, selection, mode == Mode::CopyAndDelete)
}

fn copy(movie: &Movie, selection: &Selection, delete: bool) -> Result<String> {
    ensure!(!delete || movie.has_size, "the file does not say its size, maybe a program still writes it, so --delete is not safe");
    let target = target(&movie.path);
    let part = with_ending(&target, ".part");
    disk::ensure_free(&target)?;
    disk::ensure_free(&part)?;
    clean::copy(movie, selection, &part, delete)?.publish(&target)?;
    let saved = (movie.size as u64).saturating_sub(target.metadata()?.len());
    if delete {
        movie.ensure_unchanged().with_context(|| format!("{} is not complete, and the source stays", target.display()))?;
        fs::remove_file(&movie.path).context("the new file is ready, but the source is locked")?;
    }
    Ok(format!("{}: {} smaller", target.display(), size(saved)))
}

/// "a.mkv" becomes "a.clean.mkv". Other names stay complete, so two files never get the same result.
fn target(file: &Path) -> PathBuf {
    let is_mkv = file.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("mkv"));
    with_ending(&if is_mkv { file.with_extension("") } else { file.into() }, ".clean.mkv")
}

fn with_ending(path: &Path, ending: &str) -> PathBuf {
    let mut path = path.as_os_str().to_owned();
    path.push(ending);
    path.into()
}

/// One line per track with tabs between the fields, so a person and a program can read it.
fn table(movie: &Movie) -> String {
    let head = ["track", "type", "language", "title", "codec", "size", "lines", "flags"].join("\t");
    let tracks = movie.tracks.iter().filter(|track| track.kind != Kind::Hidden).map(row);
    [format!("{:.1} minutes", movie.minutes), head].into_iter().chain(tracks).collect::<Vec<_>>().join("\n")
}

fn row(track: &Track) -> String {
    let unknown = || "?".to_owned();
    let (kind, lines) = match track.kind {
        Kind::Video => ("video", String::new()),
        Kind::Audio => ("audio", String::new()),
        Kind::Subtitles => ("subtitles", track.blocks.map_or_else(unknown, |lines| lines.to_string())),
        Kind::Other | Kind::Hidden => ("other", String::new()),
    };
    let flags = [
        (track.flags.is_default, "default"),
        (track.flags.is_forced, "forced"),
        (track.flags.is_original, "original"),
        (track.flags.is_commentary, "commentary"),
    ];
    let flags: Vec<_> = flags.iter().filter(|(is_set, _)| *is_set).map(|(_, name)| *name).collect();
    // The text comes from the file. It must not control the terminal or break the table.
    let clean = |text: &str| text.replace(char::is_control, " ");
    let size = track.bytes.map_or_else(unknown, size);
    let number = track.number.to_string();
    [&number, kind, &clean(&track.language), &clean(&track.title), &clean(&track.codec), &size, &lines, &flags.join(",")].join("\t")
}

fn size(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_from_a_file_cannot_control_the_terminal() {
        let mut entry = mkv::tests::entry(1, 2, true);
        ebml::write(&mut entry, 0x536E, "a\u{1b}[31m\tb\nc".as_bytes());
        let row = row(&mkv::read_track(&entry).unwrap());
        assert_eq!(row, "1\taudio\teng\ta [31m b c\t\t?\t\tdefault");
    }

    #[test]
    fn a_source_that_changes_during_the_copy_is_not_deleted() {
        let file = mkv::tests::file(
            "changed.mkv",
            &[mkv::tests::entry(1, 1, true), mkv::tests::entry(2, 2, true), mkv::tests::entry(3, 2, false)],
        );
        let _ = fs::remove_file(target(&file));
        let movie = mkv::read(&file).unwrap();
        fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(&[0]).unwrap();
        let error = copy(&movie, &Selection::new(&movie, HashSet::from([2])).unwrap(), true).unwrap_err();
        assert!(format!("{error:#}").contains("changed"), "{error:#}");
        assert!(file.exists());
    }

    #[test]
    fn only_the_mkv_ending_is_replaced() {
        let names = ["a.mkv", "a.MKV", "a.mka", "Show.S01E01", "a.clean.mkv"].map(|name| target(Path::new(name)));
        assert_eq!(
            names,
            ["a.clean.mkv", "a.clean.mkv", "a.mka.clean.mkv", "Show.S01E01.clean.mkv", "a.clean.clean.mkv"].map(PathBuf::from)
        );
    }
}
