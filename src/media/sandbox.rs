//! Runs FFmpeg for untrusted files with as few rights as possible.
//!
//! For jobs that only read a file and answer through a pipe: playing, previews, thumbnails.
//! A program that a hostile video took over can keep one processor busy, and that is about it.
//!
//! How much is taken away depends on how the program gets its file:
//! - From us, already open (`add_input`): it cannot open any other file of the user, cannot
//!   reach the network and cannot touch other programs.
//! - By name, as when subtitles or fonts are read as well: it can read files, but not change any.
//!
//! Either way it cannot start programs, takes only so much memory and never outlives Ars.
#[cfg(target_os = "linux")]
#[path = "sandbox/linux.rs"]
mod system;
#[cfg(windows)]
#[path = "sandbox/windows.rs"]
mod system;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// FFmpeg's name for a file that is already open: its standard input, which it can seek in.
const OPEN_FILE: &str = "fd:";
/// Long enough for a disk that has to spin up first.
const OPEN_LIMIT: Duration = Duration::from_secs(15);
const TRY_LIMIT: Duration = Duration::from_secs(10);
/// How long to wait for a child that was told to stop.
const STOP_LIMIT: Duration = Duration::from_millis(100);
const MAX_STDERR: usize = 64 * 1024;

/// From the fewest rights to the most.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Level {
    /// Sees the system and what it is handed, nothing of the user.
    Sealed,
    /// Reads what the user can read.
    ReadOnly,
    /// Only ends with Ars, and only takes so much memory.
    Plain,
}

/// A running child that dies with this value, or with Ars, whichever comes first.
pub struct Guarded {
    pub child: Child,
    #[cfg(windows)]
    job: system::Job,
}

impl Guarded {
    /// Stops it now. Does not wait.
    pub fn kill(&mut self) {
        #[cfg(windows)]
        self.job.terminate();
        let _ = self.child.kill();
    }
}

impl Drop for Guarded {
    fn drop(&mut self) {
        self.kill();
        system::finish(&mut self.child, STOP_LIMIT);
    }
}

/// Adds `-i` with this file to a command for FFmpeg or ffprobe, opened by us whenever possible.
///
/// Options for the input go before this call, except `-protocol_whitelist`, which it sets
/// itself. Leave the standard input of the command alone, and make a new command for every
/// start: two children must not share one position in the file.
///
/// Can take seconds when the disk is slow, but not forever.
pub fn add_input(command: &mut Command, file: &Path) -> io::Result<()> {
    if works(Path::new(command.get_program()), Level::Sealed) {
        command
            .args(["-protocol_whitelist", "fd,pipe", "-i", OPEN_FILE])
            .stdin(open(file)?);
    } else {
        command
            .args(["-protocol_whitelist", "file,pipe", "-i"])
            .arg(super::ffmpeg::ffmpeg_file_arg(file))
            .stdin(Stdio::null());
    }
    Ok(())
}

/// Opens a file without getting stuck on a disk or network that does not answer.
fn open(file: &Path) -> io::Result<File> {
    let (tx, rx) = mpsc::channel();
    let path = crate::engine::extended_path(file);
    thread::Builder::new()
        .name("ars-open".into())
        .spawn(move || {
            let _ = tx.send(File::open(path));
        })?;
    rx.recv_timeout(OPEN_LIMIT)
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

/// Starts `command`, which may read files but not change anything on this computer.
///
/// On Linux the child also ends when the thread that started it does.
///
/// `-hwaccel auto` crashes FFmpeg here, because a sealed program has no Direct3D 9. Name one:
/// `d3d11va` and `cuda` work.
pub fn spawn_reader(command: &mut Command) -> io::Result<Guarded> {
    let level = level_for(command);
    spawn(command, level)
}

fn level_for(command: &Command) -> Level {
    let program = Path::new(command.get_program());
    if command.get_args().any(|a| a == OPEN_FILE) {
        Level::Sealed
    } else if !command.get_args().any(names_remote_file) && works(program, Level::ReadOnly) {
        Level::ReadOnly
    } else {
        Level::Plain
    }
}

#[cfg(windows)]
fn spawn(command: &mut Command, level: Level) -> io::Result<Guarded> {
    let (child, job) = system::spawn(command, level)?;
    Ok(Guarded { child, job })
}

#[cfg(target_os = "linux")]
fn spawn(command: &mut Command, level: Level) -> io::Result<Guarded> {
    let child = system::spawn(command, level)?;
    Ok(Guarded { child })
}

/// Ars ends right after this.
pub fn end_starts() {
    #[cfg(windows)]
    system::end_starts();
}

/// Other computers check rights in their own way and may refuse a program with fewer of them.
#[cfg(windows)]
fn names_remote_file(arg: &OsStr) -> bool {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let prefix: Vec<u16> = "file:".encode_utf16().collect();
    let arg: Vec<u16> = arg.encode_wide().collect();
    arg.strip_prefix(&prefix[..])
        .is_some_and(|p| system::is_remote(Path::new(&std::ffi::OsString::from_wide(p))))
}

#[cfg(target_os = "linux")]
fn names_remote_file(_arg: &OsStr) -> bool {
    false
}

/// Finds out ahead of time how much can be taken away from this program, which would otherwise
/// slow down the first file. Takes about as long as starting it twice.
pub fn prepare(program: &Path) {
    works(program, Level::Sealed);
    works(program, Level::ReadOnly);
}

/// Whether this program starts at all with these rights. Some builds of FFmpeg keep parts of
/// themselves in folders that a sealed program cannot read, and old ones cannot use an open file.
fn works(program: &Path, level: Level) -> bool {
    type Tried = HashMap<(PathBuf, Level), Arc<OnceLock<bool>>>;
    static TRIED: OnceLock<Mutex<Tried>> = OnceLock::new();
    let tried = Arc::clone(
        TRIED
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry((program.to_owned(), level))
            .or_default(),
    );
    *tried.get_or_init(|| {
        starts(program, level)
            || (level == Level::Sealed && let_in(program) && starts(program, level))
    })
}

fn starts(program: &Path, level: Level) -> bool {
    let mut command = Command::new(program);
    command
        .args(["-hide_banner", "-protocols"])
        .stdin(Stdio::null());
    let run = run(
        &mut command,
        level,
        1024 * 1024,
        TRY_LIMIT,
        &AtomicBool::new(false),
    );
    match run {
        Ok(out) if level == Level::Sealed => {
            let list = String::from_utf8_lossy(&out.stdout);
            out.success && list.lines().any(|l| l.trim() == "fd")
        }
        Ok(out) => out.success,
        // Slow, but it did start.
        Err(RunError::TimedOut) => level != Level::Sealed,
        Err(_) => false,
    }
}

/// Opens the folder of the FFmpeg that came with Ars to sealed programs, once after each
/// installation. The FFmpeg of somebody else is left as it is.
#[cfg(windows)]
fn let_in(program: &Path) -> bool {
    let ars = std::env::current_exe().ok();
    let Some(ours) = ars.and_then(|ars| Some(ars.parent()?.join("ffmpeg"))) else {
        return false;
    };
    // Only once: a program that starts while the rights of its files change can fail.
    static IS_OPEN: OnceLock<bool> = OnceLock::new();
    program.parent() == Some(&ours) && *IS_OPEN.get_or_init(|| system::let_in(&ours).is_ok())
}

#[cfg(not(windows))]
fn let_in(_program: &Path) -> bool {
    false
}

/// The most memory a child may take: plenty for 8K video, but never all there is.
fn memory_limit(physical: Option<u64>) -> usize {
    const GB: u64 = 1024 * 1024 * 1024;
    let limit = physical.map_or(8 * GB, |all| (all / 4 * 3).clamp(3 * GB, 16 * GB));
    usize::try_from(limit).unwrap_or(usize::MAX)
}

#[derive(Debug)]
pub struct Output {
    pub success: bool,
    pub stdout: Vec<u8>,
    /// The end of it, when there is a lot.
    pub stderr: String,
}

#[derive(Debug)]
pub enum RunError {
    Canceled,
    TimedOut,
    /// It wrote more than `most` bytes.
    TooLong,
    Io(io::Error),
}

/// Runs `command` like `spawn_reader` to its end and collects what it writes: at most `most`
/// bytes, for at most `limit`.
pub fn run_reader(
    command: &mut Command,
    most: usize,
    limit: Duration,
    cancel: &AtomicBool,
) -> Result<Output, RunError> {
    let level = level_for(command);
    run(command, level, most, limit, cancel)
}

fn run(
    command: &mut Command,
    level: Level,
    most: usize,
    limit: Duration,
    cancel: &AtomicBool,
) -> Result<Output, RunError> {
    const LOOK_AGAIN: Duration = Duration::from_millis(20);
    enum Part {
        Out(Vec<u8>),
        Err(String),
        TooLong,
    }
    let deadline = Instant::now() + limit;
    let check = || {
        if cancel.load(Ordering::Relaxed) {
            Err(RunError::Canceled)
        } else if Instant::now() >= deadline {
            Err(RunError::TimedOut)
        } else {
            Ok(())
        }
    };
    check()?;
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    // Every way out of here drops the child. That closes its pipes, which ends both threads.
    let mut guarded = spawn(command, level).map_err(RunError::Io)?;
    let (tx, parts) = mpsc::channel();
    let tx_err = tx.clone();
    if let Some(out) = guarded.child.stdout.take() {
        read_on_thread(move || {
            let mut data = Vec::new();
            let _ = out.take(most as u64 + 1).read_to_end(&mut data);
            let part = if data.len() > most {
                Part::TooLong
            } else {
                Part::Out(data)
            };
            let _ = tx.send(part);
        })?;
    }
    if let Some(err) = guarded.child.stderr.take() {
        read_on_thread(move || {
            let _ = tx_err.send(Part::Err(read_end(err)));
        })?;
    }

    let (mut stdout, mut stderr) = (None, None);
    while stdout.is_none() || stderr.is_none() {
        match parts.recv_timeout(LOOK_AGAIN) {
            Ok(Part::Out(data)) => stdout = Some(data),
            Ok(Part::Err(text)) => stderr = Some(text),
            Ok(Part::TooLong) => return Err(RunError::TooLong),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        check()?;
    }
    let status = loop {
        if let Some(status) = guarded.child.try_wait().map_err(RunError::Io)? {
            break status;
        }
        check()?;
        thread::sleep(Duration::from_millis(1));
    };
    Ok(Output {
        success: status.success(),
        stdout: stdout.unwrap_or_default(),
        stderr: stderr.unwrap_or_default(),
    })
}

fn read_on_thread(read: impl FnOnce() + Send + 'static) -> Result<(), RunError> {
    let thread = thread::Builder::new().name("ars-read".into()).spawn(read);
    thread.map(drop).map_err(RunError::Io)
}

/// Reads everything and keeps the end.
fn read_end(mut from: impl Read) -> String {
    let mut kept = Vec::new();
    let mut chunk = [0_u8; 4096];
    while let Ok(n @ 1..) = from.read(&mut chunk) {
        kept.extend_from_slice(&chunk[..n]);
        if kept.len() > 2 * MAX_STDERR {
            kept.drain(..kept.len() - MAX_STDERR);
        }
    }
    let start = kept.len().saturating_sub(MAX_STDERR);
    String::from_utf8_lossy(&kept[start..]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::install::{FfmpegPaths, discover_ffmpeg};
    use std::net::{TcpListener, TcpStream, UdpSocket};

    const PROBE: &str = "ARS_SANDBOX_PROBE";

    fn ffmpeg() -> Option<FfmpegPaths> {
        discover_ffmpeg(&crate::engine::data_dir())
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ars_sandbox_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Not a test by itself: the test below starts it with fewer rights and reads the answers.
    #[test]
    fn inside() {
        let Ok(probe) = std::env::var(PROBE) else {
            return;
        };
        let mut parts = probe.split('|');
        let mut next = || parts.next().unwrap().to_owned();
        let (secret, folder, tcp, udp) = (next(), next(), next(), next());
        let parent: u32 = next().parse().unwrap();
        let say = |what: &str, ok: bool| println!("\n{what}={ok}");
        let writable = |p: PathBuf| {
            let made = File::options().write(true).create_new(true).open(&p);
            made.map(|_| std::fs::remove_file(&p)).is_ok()
        };
        let mut stdin = Vec::new();
        let _ = io::stdin().read_to_end(&mut stdin);
        say("stdin", stdin == b"handed over");
        say("read", std::fs::read(&secret).is_ok());
        say("append", File::options().append(true).open(&secret).is_ok());
        say("delete", std::fs::remove_file(&secret).is_ok());
        say("create", writable(Path::new(&folder).join("new")));
        say(
            "rename",
            std::fs::rename(&folder, format!("{folder}_")).is_ok(),
        );
        #[cfg(windows)]
        {
            let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
            let low = home.join(r"AppData\LocalLow");
            say(
                "create",
                writable(low.join(format!("ars_probe_{}", std::process::id()))),
            );
        }
        let program = std::env::current_exe().unwrap();
        let started = Command::new(program).arg("--list").output();
        say("start", started.is_ok_and(|o| o.status.success()));
        let wait = Duration::from_millis(500);
        say(
            "tcp",
            TcpStream::connect_timeout(&tcp.parse().unwrap(), wait).is_ok(),
        );
        if let Ok(socket) = UdpSocket::bind("127.0.0.1:0") {
            let _ = socket.send_to(b"out", udp);
        }
        say("touch", system::can_stop(parent));
    }

    fn answers(level: Level) -> (HashMap<String, bool>, bool) {
        let dir = folder(&format!("{level:?}"));
        let secret = dir.join("secret.txt");
        std::fs::write(&secret, "private").unwrap();
        let handed = dir.join("handed.txt");
        std::fs::write(&handed, "handed over").unwrap();
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        udp.set_nonblocking(true).unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "media::sandbox::tests::inside", "--nocapture"])
            .env(
                PROBE,
                format!(
                    "{}|{}|{}|{}|{}",
                    secret.display(),
                    dir.display(),
                    tcp.local_addr().unwrap(),
                    udp.local_addr().unwrap(),
                    std::process::id()
                ),
            )
            .stdin(File::open(&handed).unwrap());
        let limit = Duration::from_secs(30);
        let out = run(&mut command, level, 1 << 20, limit, &AtomicBool::new(false)).unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.success, "{text}\n{}", out.stderr);
        let mut all = HashMap::new();
        for (what, yes) in text.lines().filter_map(|l| l.split_once('=')) {
            *all.entry(what.to_owned()).or_default() |= yes == "true";
        }
        let got_mail = udp.recv(&mut [0; 8]).is_ok();
        for left in [dir.clone(), PathBuf::from(format!("{}_", dir.display()))] {
            let _ = std::fs::remove_dir_all(left);
        }
        (all, got_mail)
    }

    #[test]
    fn a_hostile_program_gets_nowhere() {
        // The probe has to be able to do all of it, or its answers mean nothing.
        let (free, mail) = answers(Level::Plain);
        for what in ["stdin", "read", "append", "delete", "create", "tcp"] {
            assert!(free[what], "{what} should work without a sandbox: {free:?}");
        }
        assert!(mail);

        // Others with the same rights at the same time must not get in the way.
        let _others: Vec<_> = ffmpeg()
            .into_iter()
            .flat_map(|paths| {
                [Level::Sealed, Level::ReadOnly]
                    .map(|level| spawn(&mut endless(&paths.ffmpeg), level).unwrap())
            })
            .collect();
        let (sealed, mail) = answers(Level::Sealed);
        assert!(sealed["stdin"]);
        for (what, yes) in &sealed {
            assert!(!yes || what == "stdin", "sealed can: {what}");
        }
        assert!(!mail);

        let (reader, _) = answers(Level::ReadOnly);
        assert!(reader["stdin"] && reader["read"]);
        for what in ["append", "delete", "create", "rename", "start"] {
            assert!(!reader[what], "a reader can: {what}");
        }
    }

    /// A short clip in `dir`, under a name that is hard to pass on.
    fn clip(ffmpeg: &Path, dir: &Path) -> PathBuf {
        let file = dir.join("葬送の \"it's\" 100% & x = [1].mkv".replace('"', ""));
        let made = Command::new(ffmpeg)
            .args(["-nostdin", "-y", "-v", "error", "-f", "lavfi", "-i"])
            .args(["testsrc2=s=320x180:r=25:d=4", "-c:v", "libx264", "-pix_fmt"])
            .args(["yuv420p", "-g", "25"])
            .arg(&file)
            .status();
        assert!(made.unwrap().success());
        file
    }

    fn frames(ffmpeg: &Path, before: &[&str], file: &Path) -> Result<Output, RunError> {
        let mut command = Command::new(ffmpeg);
        command.args(["-nostdin", "-v", "error"]).args(before);
        add_input(&mut command, file).unwrap();
        command.args(["-frames:v", "10", "-pix_fmt", "gray", "-f", "rawvideo", "-"]);
        let limit = Duration::from_secs(30);
        run_reader(&mut command, 1 << 24, limit, &AtomicBool::new(false))
    }

    #[test]
    fn sealed_ffmpeg_reads_seeks_and_uses_the_graphics_card() {
        let Some(paths) = ffmpeg() else {
            return;
        };
        assert!(works(&paths.ffmpeg, Level::ReadOnly));
        if !works(&paths.ffmpeg, Level::Sealed) {
            let ars = std::env::current_exe().unwrap();
            let is_ours = paths.ffmpeg.parent() == Some(&ars.with_file_name("ffmpeg"));
            assert!(!is_ours, "the FFmpeg that comes with Ars has to be sealed");
            eprintln!("this FFmpeg cannot be sealed");
            return;
        }
        for level in [Level::ReadOnly, Level::Plain] {
            assert!(
                starts(&paths.ffmpeg, level),
                "not {level:?} after it was sealed"
            );
        }
        let dir = folder("ffmpeg");
        let file = clip(&paths.ffmpeg, &dir);
        let mut before = vec![vec!["-ss", "2.5"]];
        for card in ["d3d11va", "cuda", "vaapi"] {
            let mut plain = Command::new(&paths.ffmpeg);
            plain.args(["-nostdin", "-v", "error", "-init_hw_device", card]);
            plain.args([
                "-f",
                "lavfi",
                "-i",
                "color",
                "-frames:v",
                "1",
                "-f",
                "null",
                "-",
            ]);
            if plain.output().unwrap().status.success() {
                before.push(vec!["-hwaccel", card]);
            }
        }
        for before in before {
            let out = frames(&paths.ffmpeg, &before, &file).unwrap();
            assert!(out.success, "{before:?}: {}", out.stderr);
            assert_eq!(out.stdout.len(), 320 * 180 * 10, "{before:?}");
            assert_eq!(out.stderr, "", "{before:?}");
        }

        let mut probe = Command::new(&paths.ffprobe);
        probe.args(["-v", "error", "-show_entries", "format=duration"]);
        add_input(&mut probe, &file).unwrap();
        let limit = Duration::from_secs(30);
        let out = run_reader(&mut probe, 4096, limit, &AtomicBool::new(false)).unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("duration=4.0"));

        let mut gone = Command::new(&paths.ffmpeg);
        assert!(add_input(&mut gone, &dir.join("gone.mkv")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Writes pictures until it is stopped.
    fn endless(ffmpeg: &Path) -> Command {
        let mut command = Command::new(ffmpeg);
        command
            .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
            .args(["color=s=64x64", "-f", "rawvideo", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command
    }

    #[test]
    fn a_run_has_limits() {
        let Some(paths) = ffmpeg() else {
            return;
        };
        let (never, already) = (AtomicBool::new(false), AtomicBool::new(true));
        let long = Duration::from_secs(60);
        let run = |most, limit, cancel| {
            let start = Instant::now();
            let end = run_reader(&mut endless(&paths.ffmpeg), most, limit, cancel);
            assert!(start.elapsed() < Duration::from_secs(20));
            end.unwrap_err()
        };
        assert!(matches!(run(1 << 20, long, &never), RunError::TooLong));
        assert!(matches!(run(1 << 20, long, &already), RunError::Canceled));
        let short = Duration::from_millis(300);
        assert!(matches!(
            run(usize::MAX / 2, short, &never),
            RunError::TimedOut
        ));
    }

    #[test]
    fn stopping_one_child_ends_its_pipe_while_others_run() {
        let Some(paths) = ffmpeg() else {
            return;
        };
        let starts: Vec<_> = (0..6)
            .map(|_| {
                let mut command = endless(&paths.ffmpeg);
                thread::spawn(move || spawn_reader(&mut command).unwrap())
            })
            .collect();
        let children: Vec<_> = starts.into_iter().map(|s| s.join().unwrap()).collect();
        for mut guarded in children {
            let mut out = guarded.child.stdout.take().unwrap();
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || tx.send(io::copy(&mut out, &mut io::sink())));
            let start = Instant::now();
            drop(guarded);
            assert!(start.elapsed() < Duration::from_secs(2));
            assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
        }
    }

    #[test]
    #[ignore = "measures"]
    fn cost_per_start() {
        let paths = ffmpeg().unwrap();
        prepare(&paths.ffmpeg);
        for level in [Level::Plain, Level::ReadOnly, Level::Sealed] {
            let mut times: Vec<_> = (0..30)
                .map(|_| {
                    let mut command = endless(&paths.ffmpeg);
                    let start = Instant::now();
                    let mut guarded = spawn(&mut command, level).unwrap();
                    let started = start.elapsed();
                    let mut out = guarded.child.stdout.take().unwrap();
                    out.read_exact(&mut [0; 1]).unwrap();
                    let first = start.elapsed();
                    let start = Instant::now();
                    drop(guarded);
                    (started, first, start.elapsed())
                })
                .collect();
            times.sort();
            println!("{level:?}: started, first byte, dropped: {:?}", times[15]);
        }
    }
}
