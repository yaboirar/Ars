use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// The error of a program that was stopped because it took too long.
pub const TIMED_OUT: &str = "Operation timed out.";

const MAX_STDERR_BYTES: usize = 256 * 1024;
const MAX_STDOUT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug)]
pub struct ProcessOutput {
    pub success: bool,
    #[allow(dead_code)]
    pub exit_code: Option<i32>,
    pub stdout_lines: Vec<String>,
    pub stderr: String,
}

#[derive(Debug)]
pub enum ProcessError {
    Canceled,
    Io(String),
}

#[cfg(windows)]
pub(super) struct JobGuard(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl JobGuard {
    pub(super) fn create() -> Option<Self> {
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return None;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(handle) };
            return None;
        }
        Some(Self(handle))
    }

    pub(super) fn assign(&self, child: &std::process::Child) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        unsafe {
            let _ = AssignProcessToJobObject(self.0, child.as_raw_handle());
        }
    }

    pub(super) fn terminate(&self) {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        unsafe {
            let _ = TerminateJobObject(self.0, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for JobGuard {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// A program that comes with Windows, by its full path. Asked for by name only, Windows would
/// first look beside Ars, which can be a downloads folder holding a planted file.
#[cfg(windows)]
pub fn windows_program(name: &str) -> std::path::PathBuf {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::{
        GetSystemDirectoryW, GetSystemWindowsDirectoryW,
    };
    let folder = |get: unsafe extern "system" fn(*mut u16, u32) -> u32| {
        let mut text = [0u16; 512];
        let len = unsafe { get(text.as_mut_ptr(), text.len() as u32) } as usize;
        let text = text.get(..len).filter(|t| !t.is_empty())?;
        Some(std::path::PathBuf::from(OsString::from_wide(text)))
    };
    [GetSystemDirectoryW, GetSystemWindowsDirectoryW]
        .into_iter()
        .filter_map(folder)
        .map(|dir| dir.join(name))
        .find(|file| file.is_file())
        .unwrap_or_else(|| name.into())
}

fn append_tail(buf: &mut Vec<u8>, chunk: &[u8]) {
    if chunk.len() >= MAX_STDERR_BYTES {
        buf.clear();
        buf.extend_from_slice(&chunk[chunk.len() - MAX_STDERR_BYTES..]);
        return;
    }
    let overflow = (buf.len() + chunk.len()).saturating_sub(MAX_STDERR_BYTES);
    if overflow > 0 {
        buf.drain(..overflow);
    }
    buf.extend_from_slice(chunk);
}

/// Runs a subprocess with zero pipe deadlocks (separate stdout/stderr reader threads),
/// bounded stderr memory, Job Object / PDEATHSIG cleanup on app crash, and 50ms cancel polling.
pub fn run_command_cancelable(
    program: &Path,
    args: &[OsString],
    cancel: &AtomicBool,
    on_stdout_line: Option<&mut dyn FnMut(&str)>,
) -> Result<ProcessOutput, ProcessError> {
    run_command_cancelable_ex(program, args, cancel, None, on_stdout_line, None)
}

/// Extended runner supporting an optional wall-clock timeout and streaming stderr lines
/// while still retaining the 256 KB stderr tail in `ProcessOutput.stderr`.
pub fn run_command_cancelable_ex(
    program: &Path,
    args: &[OsString],
    cancel: &AtomicBool,
    timeout: Option<Duration>,
    mut on_stdout_line: Option<&mut dyn FnMut(&str)>,
    mut on_stderr_line: Option<&mut dyn FnMut(&str)>,
) -> Result<ProcessOutput, ProcessError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(ProcessError::Canceled);
    }

    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| ProcessError::Io(format!("Could not start {}: {e}", program.display())))?;

    #[cfg(windows)]
    let job = JobGuard::create();
    #[cfg(windows)]
    if let Some(j) = &job {
        j.assign(&child);
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ProcessError::Io("Missing stdout pipe.".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| ProcessError::Io("Missing stderr pipe.".into()))?;

    let (line_tx, line_rx) = std::sync::mpsc::channel::<String>();
    let out_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut raw = Vec::new();
        loop {
            raw.clear();
            match reader.read_until(b'\n', &mut raw) {
                Ok(0) => break,
                Ok(_) => {
                    while raw.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
                        raw.pop();
                    }
                    let line = String::from_utf8_lossy(&raw).into_owned();
                    let _ = line_tx.send(line);
                }
                Err(_) => break,
            }
        }
    });

    let stream_err = on_stderr_line.is_some();
    let (err_tx, err_rx) = std::sync::mpsc::channel::<String>();
    let err_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut tail = Vec::new();
        if stream_err {
            let mut raw = Vec::new();
            loop {
                raw.clear();
                match reader.read_until(b'\n', &mut raw) {
                    Ok(0) => break,
                    Ok(_) => {
                        append_tail(&mut tail, &raw);
                        while raw.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
                            raw.pop();
                        }
                        let line = String::from_utf8_lossy(&raw).into_owned();
                        let _ = err_tx.send(line);
                    }
                    Err(_) => break,
                }
            }
        } else {
            let mut chunk = [0u8; 8192];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => append_tail(&mut tail, &chunk[..n]),
                    Err(_) => break,
                }
            }
        }
        String::from_utf8_lossy(&tail).into_owned()
    });

    let deadline = timeout.map(|d| Instant::now() + d);
    let mut stdout_lines = Vec::new();
    let mut stdout_bytes = 0usize;
    let mut stdout_overflow = false;
    let mut canceled = false;
    let mut timed_out = false;
    let mut poll_step = 0u8;
    let status = loop {
        while let Ok(line) = line_rx.try_recv() {
            if let Some(cb) = on_stdout_line.as_deref_mut() {
                cb(&line);
            } else if !stdout_overflow {
                stdout_bytes = stdout_bytes.saturating_add(line.len());
                if stdout_bytes <= MAX_STDOUT_BYTES {
                    stdout_lines.push(line);
                } else {
                    stdout_overflow = true;
                }
            }
        }
        if let Some(cb) = on_stderr_line.as_deref_mut() {
            while let Ok(line) = err_rx.try_recv() {
                cb(&line);
            }
        }
        if stdout_overflow {
            #[cfg(windows)]
            if let Some(j) = &job {
                j.terminate();
            }
            let _ = child.kill();
            break child.wait();
        }
        if cancel.load(Ordering::Relaxed) {
            canceled = true;
            #[cfg(windows)]
            if let Some(j) = &job {
                j.terminate();
            }
            let _ = child.kill();
            break child.wait();
        }
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            timed_out = true;
            #[cfg(windows)]
            if let Some(j) = &job {
                j.terminate();
            }
            let _ = child.kill();
            break child.wait();
        }
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => {
                let ms = match poll_step {
                    0 => 2,
                    1 => 5,
                    2 => 15,
                    _ => 50,
                };
                poll_step = poll_step.saturating_add(1);
                thread::sleep(Duration::from_millis(ms));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_thread.join();
                let _ = err_thread.join();
                return Err(ProcessError::Io(e.to_string()));
            }
        }
    };

    let _ = out_thread.join();
    while let Ok(line) = line_rx.try_recv() {
        if let Some(cb) = on_stdout_line.as_deref_mut() {
            cb(&line);
        } else if !stdout_overflow {
            stdout_bytes = stdout_bytes.saturating_add(line.len());
            if stdout_bytes <= MAX_STDOUT_BYTES {
                stdout_lines.push(line);
            } else {
                stdout_overflow = true;
            }
        }
    }
    let stderr_str = err_thread.join().unwrap_or_default();
    if let Some(cb) = on_stderr_line {
        while let Ok(line) = err_rx.try_recv() {
            cb(&line);
        }
    }

    if stdout_overflow {
        return Err(ProcessError::Io("Subprocess output exceeded limit.".into()));
    }
    if canceled {
        return Err(ProcessError::Canceled);
    }
    if timed_out {
        return Err(ProcessError::Io(TIMED_OUT.into()));
    }
    let st = status.map_err(|e| ProcessError::Io(e.to_string()))?;
    Ok(ProcessOutput {
        success: st.success(),
        exit_code: st.code(),
        stdout_lines,
        stderr: stderr_str,
    })
}

#[cfg(all(test, windows))]
mod tests {
    use super::windows_program;

    #[test]
    fn windows_programs_are_never_looked_up_by_name_only() {
        for name in ["curl.exe", "tar.exe", "explorer.exe"] {
            let path = windows_program(name);
            assert!(path.is_absolute() && path.is_file(), "{}", path.display());
        }
    }
}
