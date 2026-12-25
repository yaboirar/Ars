//! Has FFmpeg turn subtitles into ASS and reads what it sends back.
//!
//! All of a file comes back as Matroska, because an ASS file from FFmpeg stops counting at 10
//! hours and does not tell the original order. But FFmpeg holds back the last line of Matroska
//! until it finds another one, so a short run for the place shown now does come back as ASS.
use super::ass::{Event, OPEN};
use super::charset::{Charset, SAMPLE};
use crate::engine;
use crate::media::ffmpeg::FFMPEG_INPUT_FORMAT_WHITELIST;
use crate::media::sandbox::{self, Guarded, spawn_reader};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::thread::{self, JoinHandle};
use std::time::Duration;

const SUBTITLE_FORMATS: &str = "microdvd,sami,subviewer,subviewer1,mpl2,jacosub,pjs,realtext,stl,vplayer,lrc,aqtitle,mpsub,scc,tedcaptions";
/// Keeps times above zero on the way through FFmpeg, for what starts before the asked place.
/// In seconds.
const SHIFT: i64 = 10_000;
const NEAR_SHIFT: i64 = 100;
/// Nine hours and a bit: how FFmpeg writes "until the next one" in ASS.
const LAST_TIME: i64 = 35_999_990;
pub const MAX_TEXT: usize = 96 * 1024 * 1024;
pub const MAX_EVENTS: usize = 500_000;
const MAX_LINE: u64 = 1024 * 1024;
const MAX_HEADER: u64 = 32 * 1024 * 1024;
const MAX_FONTS: usize = 200;
const MAX_FONT: u64 = 64 * 1024 * 1024;
const MAX_ALL_FONTS: u64 = 256 * 1024 * 1024;

pub enum News {
    /// The first thing that comes, unless there are no subtitles at all.
    Header(String),
    Event(Event),
    /// FFmpeg has read this far, in milliseconds.
    Reached(i64),
    /// There is more than Ars is willing to hold.
    TooMuch,
    /// Nothing else comes after this.
    End,
}

pub enum Msg {
    Stop,
    /// Another part of the video is shown now.
    Jumped,
    News(u32, News),
}

#[derive(Clone)]
pub struct Input {
    pub path: PathBuf,
    /// `None` for a separate subtitle file.
    pub stream: Option<u32>,
    /// Pictures per second, for the files that count in pictures.
    pub fps: Option<f64>,
    /// Whether to ask how far FFmpeg is.
    pub tells_place: bool,
}

/// One run of FFmpeg. It is stopped when this is dropped.
pub struct Pass {
    pub id: u32,
    pub process: Guarded,
    threads: Vec<JoinHandle<()>>,
}

impl Pass {
    /// Whether FFmpeg had no complaints, once it has nothing more to say.
    pub fn ended_well(&mut self) -> bool {
        for _ in 0..200 {
            match self.process.child.try_wait() {
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Ok(Some(status)) => return status.success(),
                Err(_) => return false,
            }
        }
        false
    }

    /// Waits for the threads, which end together with FFmpeg.
    pub fn finish(mut self) {
        self.process.kill();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn command(ffmpeg: &Path, log: &str) -> Command {
    let mut command = Command::new(ffmpeg);
    command
        .args(["-hide_banner", "-nostdin", "-v", log])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn add_input(command: &mut Command, path: &Path) -> io::Result<()> {
    let formats = format!("{FFMPEG_INPUT_FORMAT_WHITELIST},{SUBTITLE_FORMATS}");
    command.args(["-format_whitelist", &formats]);
    sandbox::add_input(command, path)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Part {
    /// From this second on, and each line as soon as possible.
    Near(i64),
    /// `is_quiet` lets everything else go first.
    All { is_quiet: bool },
}

pub fn start(
    ffmpeg: &Path,
    input: &Input,
    part: Part,
    id: u32,
    tell: &Sender<Msg>,
) -> io::Result<Pass> {
    let is_quiet = part == Part::All { is_quiet: true };
    let (from, shift) = match part {
        Part::Near(from) => (from, NEAR_SHIFT),
        Part::All { .. } => (0, SHIFT),
    };
    let mut command = command(ffmpeg, "error");
    if input.tells_place {
        command.args(["-stats_period", "0.1", "-progress", "pipe:2"]);
    }
    match input.stream {
        Some(_) if from > 0 => {
            command.args(["-ss", &from.to_string()]);
        }
        Some(_) => {}
        // The times in a subtitle file count from the start of the video.
        None => {
            command.arg("-copyts");
        }
    }
    if let Some(fps) = input.fps {
        command.args(["-f", "microdvd", "-subfps", &fps.to_string()]);
    }
    // Broken letters are repaired here. FFmpeg would drop the whole line.
    command.args(["-sub_charenc_mode", "ignore"]);
    add_input(&mut command, &input.path)?;
    let stream = input
        .stream
        .map_or("0:s:0".to_owned(), |index| format!("0:{index}"));
    command
        .args(["-map", &stream, "-vn", "-an", "-dn", "-c:s", "ass"])
        .args(["-output_ts_offset", &shift.to_string()])
        .args(["-avoid_negative_ts", "disabled", "-flush_packets", "1"]);
    match part {
        Part::Near(_) => command.args(["-ignore_readorder", "1", "-f", "ass", "pipe:1"]),
        Part::All { .. } => command.args(["-cluster_time_limit", "0", "-f", "matroska", "pipe:1"]),
    };
    if input.tells_place {
        // Subtitles can be far apart. The pictures tell how far FFmpeg really is.
        command.args(["-map", "0:V:0?", "-c", "copy", "-f", "null", "-"]);
    }
    if is_quiet {
        go_last_before_start(&mut command);
    }
    let mut process = spawn_reader(&mut command)?;
    if is_quiet {
        go_last(&process);
    }
    let (Some(out), Some(err)) = (process.child.stdout.take(), process.child.stderr.take()) else {
        return Err(io::ErrorKind::BrokenPipe.into());
    };
    let mut threads = Vec::new();
    let news = tell.clone();
    threads.push(
        thread::Builder::new()
            .name("subtitle place".into())
            .spawn(move || read_place(err, from * 1000, |at| send(&news, id, News::Reached(at))))?,
    );
    let news = tell.clone();
    threads.push(
        thread::Builder::new()
            .name("subtitle text".into())
            .spawn(move || {
                let add = (from - shift) * 1000;
                match part {
                    Part::Near(_) => read_lines(out, add, |item| send(&news, id, item)),
                    Part::All { .. } => read_events(out, add, |item| send(&news, id, item)),
                }
                send(&news, id, News::End);
            })?,
    );
    Ok(Pass {
        id,
        process,
        threads,
    })
}

fn send(to: &Sender<Msg>, id: u32, news: News) -> bool {
    to.send(Msg::News(id, news)).is_ok()
}

/// Lets playback have the disk and the processor whenever it wants them.
#[cfg(windows)]
fn go_last(process: &Guarded) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::{IDLE_PRIORITY_CLASS, SetPriorityClass};
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtSetInformationProcess(
            process: *mut std::ffi::c_void,
            class: i32,
            value: *const u32,
            size: u32,
        ) -> i32;
    }
    const PROCESS_IO_PRIORITY: i32 = 33;
    const VERY_LOW: u32 = 0;
    let handle = process.child.as_raw_handle();
    unsafe {
        SetPriorityClass(handle.cast(), IDLE_PRIORITY_CLASS);
        NtSetInformationProcess(handle.cast(), PROCESS_IO_PRIORITY, &VERY_LOW, 4);
    }
}

#[cfg(windows)]
fn go_last_before_start(_command: &mut Command) {}

#[cfg(target_os = "linux")]
fn go_last(_process: &Guarded) {}

#[cfg(target_os = "linux")]
fn go_last_before_start(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    const THIS_PROCESS: libc::c_int = 1;
    const WHEN_IDLE: libc::c_int = 3 << 13;
    unsafe {
        command.pre_exec(|| {
            libc::nice(15);
            libc::syscall(libc::SYS_ioprio_set, THIS_PROCESS, 0, WHEN_IDLE);
            Ok(())
        });
    }
}

/// Passes on how far FFmpeg is, and keeps its other messages from filling up the pipe.
fn read_place(err: impl Read, from: i64, mut tell: impl FnMut(i64) -> bool) {
    let mut lines = BufReader::new(err);
    let mut line = Vec::new();
    let mut last = 0;
    loop {
        line.clear();
        match lines.by_ref().take(4096).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let place = std::str::from_utf8(&line)
            .ok()
            .and_then(|l| l.trim().strip_prefix("out_time_us="))
            .and_then(|us| us.parse::<i64>().ok());
        if let Some(us) = place.filter(|us| *us > last) {
            last = us;
            if !tell(from.saturating_add(us / 1000)) {
                return;
            }
        }
    }
}

mod id {
    pub const SEGMENT: u32 = 0x1853_8067;
    pub const INFO: u32 = 0x1549_A966;
    pub const TIME_SCALE: u32 = 0x2A_D7B1;
    pub const TRACKS: u32 = 0x1654_AE6B;
    pub const TRACK: u32 = 0xAE;
    pub const CODEC_PRIVATE: u32 = 0x63A2;
    pub const CLUSTER: u32 = 0x1F43_B675;
    pub const CLUSTER_TIME: u32 = 0xE7;
    pub const GROUP: u32 = 0xA0;
    pub const BLOCK: u32 = 0xA1;
    pub const DURATION: u32 = 0x9B;
    pub const SIMPLE_BLOCK: u32 = 0xA3;
    pub const ATTACHMENTS: u32 = 0x1941_A469;
    pub const ATTACHED_FILE: u32 = 0x61A7;
    pub const FILE_DATA: u32 = 0x465C;
}

/// The little of Matroska that is needed. Groups are not entered or left, their contents just
/// follow, so a damaged size can end the reading early but never confuse it.
struct Ebml<R> {
    input: BufReader<R>,
    /// Bytes read so far.
    place: u64,
}

impl<R: Read> Ebml<R> {
    fn new(input: R) -> Self {
        Self {
            input: BufReader::with_capacity(64 * 1024, input),
            place: 0,
        }
    }

    fn byte(&mut self) -> Option<u8> {
        let mut byte = [0];
        self.input.read_exact(&mut byte).ok()?;
        self.place += 1;
        Some(byte[0])
    }

    /// The next element and its size. The size of a group can be unknown.
    fn next(&mut self) -> Option<(u32, Option<u64>)> {
        let first = self.byte()?;
        let mut id = u32::from(first);
        if first < 0x10 {
            return None;
        }
        for _ in 0..first.leading_zeros() {
            id = id << 8 | u32::from(self.byte()?);
        }
        let first = self.byte()?;
        let more = first.leading_zeros();
        if more > 7 {
            return None;
        }
        let mut size = u64::from(first) & (0x7f >> more);
        for _ in 0..more {
            size = size << 8 | u64::from(self.byte()?);
        }
        let unknown = (1_u64 << (7 * (more + 1))) - 1;
        Some((id, (size != unknown).then_some(size)))
    }

    /// `None` when the end comes first.
    fn read(&mut self, size: u64) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        self.copy(size, &mut out)?;
        Some(out)
    }

    fn number(&mut self, size: u64) -> Option<u64> {
        if size > 8 {
            return None;
        }
        let bytes = self.read(size)?;
        Some(bytes.iter().fold(0, |sum, b| sum << 8 | u64::from(*b)))
    }

    fn skip(&mut self, size: u64) -> Option<()> {
        self.copy(size, &mut io::sink())
    }

    fn copy(&mut self, size: u64, to: &mut impl Write) -> Option<()> {
        let count = io::copy(&mut (&mut self.input).take(size), to).ok()?;
        self.place += count;
        (count == size).then_some(())
    }
}

/// `add` is what to add to all times, in milliseconds.
fn read_events(input: impl Read, add: i64, mut tell: impl FnMut(News) -> bool) {
    let mut ebml = Ebml::new(input);
    let mut repair = Repair::default();
    let mut scale = 1_000_000_u64;
    let mut cluster = 0_i64;
    let mut waiting: Option<(i64, Vec<u8>)> = None;
    let (mut size_so_far, mut count) = (0_usize, 0_usize);
    let in_ms = |time: i64, scale: u64| {
        i64::try_from(i128::from(time) * i128::from(scale) / 1_000_000).unwrap_or(0)
    };
    loop {
        let element = ebml.next();
        // A block is complete once its duration is there, or something else follows.
        if element.is_none_or(|(id, _)| id != id::DURATION)
            && let Some((start, text)) = waiting.take()
            && !tell_event(&mut repair, start, OPEN, &text, &mut tell)
        {
            return;
        }
        let Some((id, size)) = element else {
            return;
        };
        let is_group = matches!(
            id,
            id::SEGMENT | id::INFO | id::TRACKS | id::TRACK | id::CLUSTER | id::GROUP
        );
        if is_group {
            continue;
        }
        let Some(size) = size else {
            return;
        };
        let done = match id {
            id::TIME_SCALE => ebml.number(size).map(|value| scale = value),
            id::CLUSTER_TIME => ebml
                .number(size)
                .map(|value| cluster = i64::try_from(value).unwrap_or(0)),
            id::CODEC_PRIVATE if size <= MAX_HEADER => ebml.read(size).map(|bytes| {
                tell(News::Header(repair.text(&bytes)));
            }),
            id::BLOCK | id::SIMPLE_BLOCK if size <= MAX_LINE => ebml.read(size).map(|bytes| {
                // Track number, time from the start of the cluster, flags.
                if let [0x81..=0xff, high, low, _, text @ ..] = bytes.as_slice() {
                    let time = i64::from(i16::from_be_bytes([*high, *low]));
                    let time = in_ms(cluster.saturating_add(time), scale).saturating_add(add);
                    size_so_far += text.len();
                    count += 1;
                    waiting = Some((time, text.to_vec()));
                }
            }),
            id::DURATION => ebml.number(size).map(|value| {
                let value = in_ms(i64::try_from(value).unwrap_or(0), scale);
                if let Some((start, text)) = waiting.take() {
                    // FFmpeg writes 49 days for "until the next one".
                    let has_end = (1..1_000_000_000).contains(&value);
                    let end = if has_end {
                        start.saturating_add(value)
                    } else {
                        OPEN
                    };
                    tell_event(&mut repair, start, end, &text, &mut tell);
                }
            }),
            _ => ebml.skip(size),
        };
        if done.is_none() {
            return;
        }
        if size_so_far > MAX_TEXT || count > MAX_EVENTS {
            tell(News::TooMuch);
            return;
        }
    }
}

fn tell_event(
    repair: &mut Repair,
    start: i64,
    end: i64,
    text: &[u8],
    tell: &mut impl FnMut(News) -> bool,
) -> bool {
    Event::parse(start, end, &repair.text(text)).is_none_or(|event| tell(News::Event(event)))
}

/// The same from an ASS file that is still being written.
fn read_lines(input: impl Read, add: i64, mut tell: impl FnMut(News) -> bool) {
    let mut input = BufReader::with_capacity(64 * 1024, input);
    let mut repair = Repair::default();
    let mut header = Some(String::new());
    let mut line = Vec::new();
    let (mut size, mut count) = (0_u64, 0_i64);
    loop {
        line.clear();
        match input.by_ref().take(MAX_LINE).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(read) => size += read as u64,
        }
        let text = repair.text(&line);
        let Some(event) = text.strip_prefix("Dialogue:") else {
            if let Some(header) = &mut header {
                header.push_str(&text);
            }
            if size > MAX_HEADER {
                break;
            }
            continue;
        };
        if let Some(header) = header.take()
            && !tell(News::Header(header))
        {
            return;
        }
        count += 1;
        if let Some(event) = parse_line(event, count, add)
            && !tell(News::Event(event))
        {
            return;
        }
        if size > MAX_TEXT as u64 || count > MAX_EVENTS as i64 {
            tell(News::TooMuch);
            return;
        }
    }
}

/// `Layer,Start,End,Style,Name,...`
fn parse_line(text: &str, order: i64, add: i64) -> Option<Event> {
    let mut parts = text.splitn(4, ',');
    let layer = parts.next()?.trim();
    let (start, end) = (time(parts.next()?)?, time(parts.next()?)?);
    let text = format!("{order},{layer},{}", parts.next()?);
    let has_end = end > start && end < LAST_TIME;
    let end = if has_end { end + add } else { OPEN };
    Event::parse(start + add, end, &text)
}

/// `1:23:45.67` in milliseconds.
fn time(text: &str) -> Option<i64> {
    let mut parts = text.trim().splitn(3, ':');
    let hours: u16 = parts.next()?.parse().ok()?;
    let minutes: u16 = parts.next()?.parse().ok()?;
    let (seconds, hundredths) = parts.next()?.split_once('.')?;
    let (seconds, hundredths): (u16, u16) = (seconds.parse().ok()?, hundredths.parse().ok()?);
    let minutes = i64::from(hours) * 60 + i64::from(minutes);
    Some((minutes * 60 + i64::from(seconds)) * 1000 + i64::from(hundredths) * 10)
}

/// Reads text that should have been UTF-8 and is not.
#[derive(Default)]
struct Repair {
    sample: Vec<u8>,
    known: Option<&'static Charset>,
    /// How much text there should be before guessing again.
    again: usize,
}

impl Repair {
    fn text(&mut self, bytes: &[u8]) -> String {
        if let Ok(text) = std::str::from_utf8(bytes) {
            return text.to_owned();
        }
        if self.sample.len() < SAMPLE {
            self.sample.extend_from_slice(bytes);
            self.sample.push(b'\n');
        }
        let known = match self.known {
            Some(known) if self.sample.len() < self.again => known,
            _ => {
                self.again = if self.sample.len() < SAMPLE {
                    self.sample.len() * 2
                } else {
                    usize::MAX
                };
                Charset::guess(&self.sample, None)
            }
        };
        self.known = Some(known);
        known.decode(bytes)
    }
}

/// Saves the fonts inside a video to `folder`, under names made up here. The message at the end
/// says that they are all there.
pub fn start_fonts(
    ffmpeg: &Path,
    video: &Path,
    folder: PathBuf,
    id: u32,
    tell: &Sender<Msg>,
) -> io::Result<Pass> {
    let mut command = command(ffmpeg, "error");
    add_input(&mut command, video)?;
    command
        .args(["-map", "0:t", "-c", "copy"])
        // Their own names are not used, and FFmpeg gives up on a font without one.
        .args(["-metadata:s:t", "mimetype=font/ttf"])
        .args(["-metadata:s:t", "filename=font", "-f", "matroska", "pipe:1"])
        .stderr(Stdio::null());
    let mut process = spawn_reader(&mut command)?;
    // Read as well, in case it was made a pipe again.
    let err = process.child.stderr.take();
    let Some(out) = process.child.stdout.take() else {
        return Err(io::ErrorKind::BrokenPipe.into());
    };
    let mut threads = Vec::new();
    if let Some(err) = err {
        threads.push(thread::Builder::new().spawn(move || read_place(err, 0, |_| true))?);
    }
    let news = tell.clone();
    threads.push(
        thread::Builder::new()
            .name("subtitle fonts".into())
            .spawn(move || {
                save_fonts(out, &folder);
                send(&news, id, News::End);
            })?,
    );
    Ok(Pass {
        id,
        process,
        threads,
    })
}

fn save_fonts(input: impl Read, folder: &Path) -> Option<()> {
    let mut ebml = Ebml::new(input);
    let (mut left, mut count) = (MAX_ALL_FONTS, 0);
    let mut end = u64::MAX;
    while ebml.place < end && count < MAX_FONTS {
        let (id, size) = ebml.next()?;
        if matches!(id, id::SEGMENT | id::ATTACHED_FILE) {
            continue;
        }
        let size = size?;
        match id {
            id::ATTACHMENTS => end = ebml.place.saturating_add(size),
            // FFmpeg would now go on to read the whole video for nothing.
            id::CLUSTER => return None,
            id::FILE_DATA => {
                let start = ebml.read(size.min(4))?;
                let kind = match start.as_slice() {
                    [0, 1, 0, 0] | b"true" => "ttf",
                    b"OTTO" => "otf",
                    b"ttcf" => "ttc",
                    _ => "",
                };
                let rest = size - start.len() as u64;
                if kind.is_empty() || size > MAX_FONT || size > left {
                    ebml.skip(rest)?;
                    continue;
                }
                left -= size;
                count += 1;
                if count == 1 {
                    std::fs::create_dir(folder).ok()?;
                }
                let path = folder.join(format!("font{count}.{kind}"));
                let mut file = std::fs::File::create_new(path).ok()?;
                file.write_all(&start).ok()?;
                ebml.copy(rest, &mut file)?;
            }
            _ => ebml.skip(size)?,
        }
    }
    Some(())
}

/// The first things in a file say how it is read: like a video that lists its parts, where
/// FFmpeg jumps from one subtitle to the next, or all of it from start to end.
pub fn has_index(path: &Path) -> bool {
    let mut start = [0; 8];
    let read = std::fs::File::open(engine::extended_path(path))
        .and_then(|mut file| file.read_exact(&mut start));
    let known: [&[u8; 4]; 6] = [b"ftyp", b"moov", b"mdat", b"wide", b"free", b"skip"];
    read.is_ok() && known.iter().any(|kind| start[4..] == **kind)
}

/// Pictures per second of a video, for the subtitles that count in pictures.
pub fn start_fps(ffmpeg: &Path, video: &Path, tell: Sender<Option<f64>>) -> io::Result<Guarded> {
    let mut command = command(ffmpeg, "info");
    add_input(&mut command, video)?;
    let mut process = spawn_reader(&mut command)?;
    let Some(err) = process.child.stderr.take() else {
        return Err(io::ErrorKind::BrokenPipe.into());
    };
    thread::Builder::new()
        .name("subtitle speed".into())
        .spawn(move || {
            let mut text = Vec::new();
            let _ = err.take(1024 * 1024).read_to_end(&mut text);
            let _ = tell.send(fps_in(&String::from_utf8_lossy(&text)));
        })?;
    Ok(process)
}

fn fps_in(text: &str) -> Option<f64> {
    let is_video = |line: &&str| line.contains("Video: ") && !line.contains("(attached pic)");
    let line = text.lines().find(is_video)?;
    let before = &line[..line.find(" fps")?];
    let fps: f64 = before.rsplit([' ', ',']).next()?.parse().ok()?;
    Some(match fps {
        // FFmpeg shows only two digits of these.
        23.97..=23.98 => 24_000.0 / 1001.0,
        29.97 => 30_000.0 / 1001.0,
        59.94 => 60_000.0 / 1001.0,
        _ => fps,
    })
    .filter(|fps| (3.0..500.0).contains(fps))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(bytes: &[u8]) -> (Option<String>, Vec<Event>) {
        let (mut header, mut events) = (None, Vec::new());
        read_events(bytes, 0, |news| {
            match news {
                News::Header(text) => header = Some(text),
                News::Event(event) => events.push(event),
                _ => {}
            }
            true
        });
        (header, events)
    }

    fn element(id: u32, data: &[u8]) -> Vec<u8> {
        let id = id.to_be_bytes();
        let start = id.iter().position(|b| *b != 0).unwrap();
        let mut out = id[start..].to_vec();
        out.push(0x08);
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(data);
        out
    }

    fn sample() -> Vec<u8> {
        let block = |time: i16, text: &str| {
            let mut data = vec![0x81];
            data.extend_from_slice(&time.to_be_bytes());
            data.push(0);
            data.extend_from_slice(text.as_bytes());
            element(id::BLOCK, &data)
        };
        [
            element(0x1A45_DFA3, b"skipped"),
            vec![
                0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            ],
            element(
                id::TRACKS,
                &element(id::TRACK, &element(id::CODEC_PRIVATE, b"[Script Info]\n")),
            ),
            element(id::CLUSTER, &[]),
            element(id::CLUSTER_TIME, &[0x27, 0x10]),
            element(id::GROUP, &[]),
            block(-5, "3,1,Default,,0,0,0,,one, two"),
            element(id::DURATION, &[0x03, 0xe8]),
            element(id::GROUP, &[]),
            block(7, "4,Marked=0,Default,,0,0,0,,open"),
            element(id::GROUP, &[]),
            block(8, "not a subtitle"),
        ]
        .concat()
    }

    #[test]
    fn reads_blocks() {
        let (header, events) = collect(&sample());
        assert_eq!(header.unwrap(), "[Script Info]\n");
        assert_eq!(events.len(), 2);
        assert_eq!((events[0].start, events[0].end), (9995, 10_995));
        assert_eq!((events[0].order, events[0].layer), (3, 1));
        assert_eq!(&*events[0].body, "Default,,0,0,0,,one, two");
        assert_eq!((events[1].start, events[1].end), (10_007, OPEN));
    }

    #[test]
    fn reads_an_unfinished_file() {
        let text = "[Script Info]\r\n[Events]\r\nFormat: x\r\nDialogue: 1,0:01:40.50,0:01:42.00,Default,,0,0,0,,a, b\r\nDialogue: 0,0:01:41.00,9:59:59.99,Default,,0,0,0,,open\r\nDialogue: nonsense\r\nDialogue: 0,0:01:41.00,0:01:4";
        let mut events = Vec::new();
        let mut headers = 0;
        read_lines(text.as_bytes(), 5000, |news| {
            match news {
                News::Header(text) => {
                    assert!(text.ends_with("Format: x\r\n"));
                    headers += 1;
                }
                News::Event(event) => events.push(event),
                _ => {}
            }
            true
        });
        assert_eq!((headers, events.len()), (1, 2));
        assert_eq!((events[0].start, events[0].end), (105_500, 107_000));
        assert_eq!(
            (events[0].layer, &*events[0].body),
            (1, "Default,,0,0,0,,a, b")
        );
        assert_eq!(events[1].end, OPEN);
    }

    #[test]
    fn damaged_answers_never_panic() {
        let good = sample();
        for len in 0..good.len() {
            collect(&good[..len]);
        }
        let mut seed = 99_u64;
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < until {
            let mut bytes = good.clone();
            for _ in 0..4 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let place = seed as usize % bytes.len();
                bytes[place] = (seed >> 40) as u8;
            }
            collect(&bytes);
            read_lines(&bytes[..], 0, |_| true);
            save_fonts(&bytes[..], Path::new("Z:/does/not/exist"));
        }
    }

    #[test]
    fn finds_the_speed_of_a_video() {
        let line = "  Stream #0:0[0x1](und): Video: h264 (High), yuv420p, 1280x720, 1205 kb/s, 23.98 fps, 23.98 tbr, 24k tbn";
        assert!((fps_in(line).unwrap() - 23.976).abs() < 0.001);
        assert_eq!(fps_in(&line.replace("23.98 fps", "25 fps")), Some(25.0));
        assert_eq!(fps_in("Audio: aac, 25 fps"), None);
    }
}
