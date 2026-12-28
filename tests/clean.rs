//! Each test makes an MKV with ffmpeg, runs the real program and checks the result with ffmpeg and ffprobe.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const DUB: (&str, &str) = ("rus", "LF");
const ENG: (&str, &str) = ("eng", "Eng");
const FORCED: (&str, &str, usize) = ("rus", "Forc", 2);
const FULL: (&str, &str, usize) = ("rus", "Rus", 20);
const SDH: (&str, &str, usize) = ("eng", "SDH", 30);

fn folder(test: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

fn run(file: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mkv-cleaner")).arg(file).args(args).output().unwrap()
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
}

/// Runs ffmpeg or ffprobe. Any message is a failure, because ffmpeg skips damaged data and still exits with 0.
fn tool(name: &str, args: &[&str]) -> String {
    let output = Command::new(name).args(["-v", "error"]).args(args).output().unwrap();
    assert!(output.status.success() && output.stderr.is_empty(), "{name}: {}", text(&output));
    String::from_utf8(output.stdout).unwrap()
}

/// 60 seconds with video (1), a dub (2), English audio (3), forced (4), full (5) and English subtitles (6),
/// two chapters and one attached font.
fn episode(test: &str) -> (PathBuf, PathBuf) {
    let (folder, input) = (folder(test), self::folder(&format!("{test}-input")));
    let path = |name: &str| input.join(name).to_str().unwrap().to_owned();
    let chapter = |start, end, title| format!("[CHAPTER]\nTIMEBASE=1/1\nSTART={start}\nEND={end}\ntitle={title}\n");
    fs::write(path("chapters.txt"), format!(";FFMETADATA1\n{}{}", chapter(0, 30, "One"), chapter(30, 60, "Two"))).unwrap();
    fs::write(path("font.ttf"), "font").unwrap();
    let mut args = vec!["-f", "lavfi", "-i", "testsrc=size=64x64:rate=5:duration=60", "-f", "lavfi", "-i", "sine=duration=60"]
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();
    args.extend(["-i".into(), path("chapters.txt")]);
    for (_, title, lines) in [FORCED, FULL, SDH] {
        let line = |line| format!("{}\n00:00:{line:02},000 --> 00:00:{line:02},500\nline {line}\n\n", line + 1);
        fs::write(path(title), (0..lines).map(line).collect::<String>()).unwrap();
        args.extend(["-f", "srt", "-i"].map(String::from).into_iter().chain([path(title)]));
    }
    args.extend(
        ["-map", "0:v", "-map", "1:a", "-map", "1:a", "-map", "3", "-map", "4", "-map", "5", "-map_chapters", "2"].map(String::from),
    );
    let mut tag = |track: String, name: &str, value: String| args.extend([format!("-metadata:s:{track}"), format!("{name}={value}")]);
    for (number, (language, title)) in [DUB, ENG].into_iter().enumerate() {
        tag(format!("a:{number}"), "language", language.into());
        tag(format!("a:{number}"), "title", title.into());
    }
    for (number, (language, title, lines)) in [FORCED, FULL, SDH].into_iter().enumerate() {
        tag(format!("s:{number}"), "language", language.into());
        tag(format!("s:{number}"), "title", title.into());
        // mkvmerge writes this statistic, ffmpeg does not.
        tag(format!("s:{number}"), "NUMBER_OF_FRAMES", lines.to_string());
    }
    let file = folder.join("a.mkv");
    args.extend(["-attach".into(), path("font.ttf"), "-metadata:s:t".into(), "mimetype=font/ttf".into()]);
    args.extend(["-c:v", "libx264", "-c:a", "ac3", "-c:s", "srt", file.to_str().unwrap()].map(String::from));
    tool("ffmpeg", &args.iter().map(String::as_str).collect::<Vec<_>>());
    (folder, file)
}

/// One line per track, for example "audio,1,eng,Eng": type, default flag, language, title.
fn tracks(file: &Path) -> Vec<String> {
    let entries = "stream=codec_type:stream_disposition=default:stream_tags=language,title";
    let output = tool("ffprobe", &["-show_entries", entries, "-of", "csv=p=0", file.to_str().unwrap()]);
    output.lines().filter(|line| !line.is_empty()).map(|line| line.trim_end_matches(',').to_owned()).collect()
}

/// The hash, time and size of each packet in the given streams.
fn packets(file: &Path, streams: &[usize]) -> String {
    let maps: Vec<String> = streams.iter().flat_map(|stream| ["-map".to_owned(), format!("0:{stream}")]).collect();
    let mut args = vec!["-copyts", "-i", file.to_str().unwrap()];
    args.extend(maps.iter().map(String::as_str));
    args.extend(["-c", "copy", "-f", "framemd5", "-"]);
    tool("ffmpeg", &args)
}

fn chapters(file: &Path) -> String {
    tool("ffprobe", &["-show_chapters", "-of", "csv", file.to_str().unwrap()])
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

#[test]
fn info_shows_each_track_with_its_number() {
    let (_, file) = episode("info");
    let before = fs::read(&file).unwrap();
    let output = run(&file, &["--info"]);
    assert!(output.status.success(), "{}", text(&output));
    let shown = text(&output);
    let rows: Vec<Vec<&str>> = shown.lines().map(|line| line.split('\t').collect()).collect();
    assert_eq!(rows[0], ["1.0 minutes"]);
    assert_eq!(rows[1], ["track", "type", "language", "title", "codec", "size", "lines", "flags"]);
    assert_eq!(rows[3][..5], ["2", "audio", "rus", "LF", "A_AC3"]);
    assert_eq!(rows[6], ["5", "subtitles", "rus", "Rus", "S_TEXT/UTF8", "?", "20", ""]);
    assert_eq!(rows.len(), 8, "six tracks");
    assert!(fs::read(&file).unwrap() == before);
}

#[test]
fn keep_writes_a_small_file_with_exactly_these_tracks() {
    let (folder, file) = episode("keep");
    let output = run(&file, &["--keep", "3,5"]);
    assert!(output.status.success(), "{}", text(&output));
    let clean = folder.join("a.clean.mkv");
    assert_eq!(tracks(&clean)[1..3], ["audio,1,eng,Eng", "subtitle,1,rus,Rus"], "both are the default track now");
    assert_eq!(tracks(&clean).len(), 4, "video, audio, subtitles, font");
    assert_eq!(packets(&clean, &[0, 1, 2]), packets(&file, &[0, 2, 4]));
    assert_eq!(chapters(&clean), chapters(&file));
    assert_eq!(names(&folder), ["a.clean.mkv", "a.mkv"]);
}

#[test]
fn the_small_file_has_a_seek_index() {
    let (folder, file) = episode("seek");
    assert!(run(&file, &["--keep", "3"]).status.success());
    let clean = folder.join("a.clean.mkv");
    let seek = ["-v", "debug", "-ss", "55", "-i", clean.to_str().unwrap(), "-map", "0:v", "-frames:v", "1", "-f", "null", "-"];
    let log = text(&Command::new("ffmpeg").args(seek).output().unwrap());
    let read = log.split("Statistics: ").skip(1).filter_map(|part| part.split_once(" bytes read")?.0.parse::<u64>().ok()).max().unwrap();
    let size = fs::metadata(&clean).unwrap().len();
    assert!(read < size / 2, "without an index ffmpeg reads the whole file: {read} of {size} bytes");
}

#[test]
fn lazy_hides_the_tracks_in_place_and_everything_else_stays() {
    let (folder, file) = episode("lazy");
    let original = self::folder("lazy-original").join("a.mkv");
    fs::copy(&file, &original).unwrap();
    let output = run(&file, &["--keep", "3,5", "--lazy"]);
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(names(&folder), ["a.mkv"], "no second file");
    assert_eq!(fs::metadata(&file).unwrap().len(), fs::metadata(&original).unwrap().len());
    assert_eq!(tracks(&file)[1..3], ["audio,1,eng,Eng", "subtitle,1,rus,Rus"]);
    assert_eq!(tracks(&file).len(), 4, "video, audio, subtitles, font");
    assert_eq!(packets(&file, &[0, 1, 2]), packets(&original, &[0, 2, 4]));
    assert_eq!(chapters(&file), chapters(&original));
    let log = text(&Command::new("ffprobe").args(["-v", "warning", file.to_str().unwrap()]).output().unwrap());
    assert!(!log.contains("non-existent track"), "{log}");
}

#[test]
fn the_same_command_without_lazy_removes_the_data_too() {
    let (folder, file) = episode("lazy-then-clean");
    assert!(run(&file, &["--keep", "3,5", "--lazy"]).status.success());
    let (tracks_before, packets_before) = (tracks(&file), packets(&file, &[0, 1, 2]));
    let output = run(&file, &["--keep", "3,5"]);
    assert!(output.status.success(), "{}", text(&output));
    let small = folder.join("a.clean.mkv");
    assert_eq!((tracks(&small), packets(&small, &[0, 1, 2])), (tracks_before, packets_before));
    assert!(fs::metadata(&small).unwrap().len() < fs::metadata(&file).unwrap().len() * 8 / 10);
}

#[test]
fn delete_removes_the_source() {
    let (folder, file) = episode("delete");
    let output = run(&file, &["--keep", "3,5", "--delete"]);
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(names(&folder), ["a.clean.mkv"]);
}

#[test]
fn a_wrong_command_changes_nothing() {
    let (folder, file) = episode("wrong");
    let before = fs::read(&file).unwrap();
    let wrong: [(&[&str], &str); 9] = [
        (&["--keep", "2", "--keep", "3", "--delete"], "once"),
        (&["--keep", "3,9"], "no track 9"),
        (&["--keep", "5"], "no audio"),
        (&["--keep", "three"], "three"),
        (&["--keep"], "--keep"),
        (&["--keep", "3", "--lazy", "--delete"], "--lazy"),
        (&["--delete"], "--keep"),
        (&["--shrink"], "--shrink"),
        (&["other.mkv", "--info"], "one file"),
    ];
    for (args, message) in wrong {
        let output = run(&file, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(text(&output).contains(message), "{args:?}: {}", text(&output));
        assert_eq!(names(&folder), ["a.mkv"], "{args:?}");
        assert!(fs::read(&file).unwrap() == before, "{args:?}");
    }
    assert_eq!(run(&folder, &["--info"]).status.code(), Some(1), "a folder is not a file");
}

#[test]
fn a_file_with_nothing_to_remove_stays() {
    let (folder, file) = episode("nothing");
    let before = fs::read(&file).unwrap();
    for more in ["--lazy", "--delete"] {
        let output = run(&file, &["--keep", "2,3,4,5,6", more]);
        assert!(output.status.success(), "{}", text(&output));
        assert_eq!(names(&folder), ["a.mkv"]);
        assert!(fs::read(&file).unwrap() == before);
    }
}

#[test]
fn a_damaged_or_unfinished_download_is_never_deleted() {
    let (folder, file) = episode("damaged");
    let good = fs::read(&file).unwrap();
    let mut hole = good.clone();
    hole[good.len() * 4 / 10..good.len() * 6 / 10].fill(0);
    for (bad, message) in [(hole.as_slice(), "damaged"), (&good[..good.len() / 2], "not complete")] {
        fs::write(&file, bad).unwrap();
        let output = run(&file, &["--keep", "3,5", "--delete"]);
        assert_eq!(output.status.code(), Some(1), "{}", text(&output));
        assert!(text(&output).contains(message), "{}", text(&output));
        assert_eq!(names(&folder), ["a.mkv"]);
    }
}

/// Changes the first place with these bytes. The length stays the same.
fn patch(file: &Path, from: &[u8], to: &[u8]) {
    let mut bytes = fs::read(file).unwrap();
    let at = bytes.windows(from.len()).position(|part| part == from).expect("the bytes are in the file");
    bytes[at..at + to.len()].copy_from_slice(to);
    fs::write(file, bytes).unwrap();
}

#[test]
fn a_recording_that_is_not_finished_is_never_deleted() {
    let (folder, file) = episode("recording");
    // Before the end of a recording, the segment has the size "unknown".
    let bytes = fs::read(&file).unwrap();
    let at = bytes.windows(4).position(|id| id == [0x18, 0x53, 0x80, 0x67]).unwrap() + 4;
    patch(&file, &bytes[at..at + 8], &[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    let output = run(&file, &["--keep", "3", "--delete"]);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    assert_eq!(names(&folder), ["a.mkv"]);
    assert!(run(&file, &["--keep", "3"]).status.success(), "a copy is safe");
}

#[test]
fn an_existing_file_is_never_overwritten() {
    for name in ["a.clean.mkv", "a.clean.mkv.part"] {
        let (folder, file) = episode(&format!("existing-{name}"));
        fs::write(folder.join(name), "other movie").unwrap();
        let output = run(&file, &["--keep", "3,5", "--delete"]);
        assert_eq!(output.status.code(), Some(1), "{}", text(&output));
        assert!(text(&output).contains(name), "{}", text(&output));
        assert_eq!(fs::read(folder.join(name)).unwrap(), b"other movie");
        assert_eq!(
            names(&folder),
            [name, "a.mkv"].map(String::from).into_iter().collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>()
        );
    }
}

#[test]
fn files_with_similar_names_get_different_results() {
    let (folder, file) = episode("names");
    for name in ["a.mka", "Show.S01E01", "Show.S01E02"] {
        fs::copy(&file, folder.join(name)).unwrap();
        assert!(run(&folder.join(name), &["--keep", "3", "--delete"]).status.success());
    }
    assert!(run(&file, &["--keep", "3", "--delete"]).status.success());
    assert_eq!(names(&folder), ["Show.S01E01.clean.mkv", "Show.S01E02.clean.mkv", "a.clean.mkv", "a.mka.clean.mkv"]);
}

#[test]
fn a_second_movie_in_the_same_file_is_never_lost() {
    let (folder, file) = episode("two-segments");
    let one = fs::read(&file).unwrap();
    fs::write(&file, [one.as_slice(), &one].concat()).unwrap();
    let output = run(&file, &["--keep", "3", "--delete"]);
    assert_eq!(output.status.code(), Some(1), "{}", text(&output));
    assert_eq!(names(&folder), ["a.mkv"]);
    fs::write(&file, [one.as_slice(), &[0; 5000]].concat()).unwrap();
    assert!(run(&file, &["--keep", "3", "--delete"]).status.success(), "zero bytes at the end are not data");
}

#[test]
fn a_removed_track_can_have_no_codec() {
    let (_, file) = episode("no-codec");
    // The ID 0xEC makes the codec of the dub an empty space.
    patch(&file, b"\x86\x85A_AC3", b"\xEC");
    let output = run(&file, &["--keep", "3", "--lazy"]);
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(tracks(&file).len(), 3, "video, audio, font");
}

#[test]
fn wrong_bytes_in_the_headers_never_crash_the_program() {
    let (folder, file) = episode("wrong-bytes");
    let good = fs::read(&file).unwrap();
    let headers = good.windows(4).position(|id| id == [0x1F, 0x43, 0xB6, 0x75]).unwrap();
    for (at, wrong) in (0..headers).step_by(31).zip([0xFF, 0x00, 0x80, 0x01].into_iter().cycle()) {
        let mut bytes = good.clone();
        bytes[at] = wrong;
        fs::write(&file, bytes).unwrap();
        let output = run(&file, &["--keep", "3"]);
        assert!(matches!(output.status.code(), Some(0 | 1)), "byte {at} = {wrong}: {}", text(&output));
        let _ = fs::remove_file(folder.join("a.clean.mkv"));
        assert_eq!(names(&folder), ["a.mkv"], "byte {at} = {wrong}");
    }
}
