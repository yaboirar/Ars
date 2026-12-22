use eframe::egui;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::{
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
#[derive(Default)]
pub struct Integration {
    pub enabled: bool,
    pub message: String,
    pub pending: bool,
    checked: bool,
    receiver: Option<mpsc::Receiver<Result<bool, String>>>,
}
const BROKEN: &str = "Run the Ars setup again to repair the right-click menu.";
const BUSY: &str = "Windows did not answer in time. Try again.";
const REFUSED: &str = "Windows could not change the menu. It stays under Show more options.";

/// The helper explains itself in technical English. People get a plain message instead.
fn explain(stderr: &[u8], otherwise: &str) -> String {
    let busy = String::from_utf8_lossy(stderr).contains("in a moment");
    if busy { BUSY } else { otherwise }.into()
}
fn helper_path(root: &std::path::Path) -> Result<PathBuf, String> {
    if !root.is_absolute() {
        return Err(BROKEN.into());
    }
    let helper = root.join("ars-maintenance.exe");
    if !crate::selection::is_regular_file(&helper) {
        return Err(BROKEN.into());
    }
    Ok(helper)
}
fn command(root: &std::path::Path, action: &str) -> Result<std::process::Output, String> {
    run_command(
        Command::new(helper_path(root)?).arg(action),
        Duration::from_secs(10),
    )
}
fn root_command(root: &std::path::Path, action: &str) -> Result<Output, String> {
    run_command(
        Command::new(helper_path(root)?).arg(action).arg(root),
        Duration::from_secs(60),
    )
}
fn drain_pipe(
    pipe: Option<impl std::io::Read + Send + 'static>,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        if let Some(stream) = pipe {
            let _ = stream.take(256 * 1024).read_to_end(&mut buf);
        }
        buf
    })
}
fn run_command(command: &mut Command, timeout: Duration) -> Result<Output, String> {
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| BROKEN)?;
    let stdout_reader = drain_pipe(child.stdout.take());
    let stderr_reader = drain_pipe(child.stderr.take());
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(BROKEN.into());
            }
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return Err(BUSY.into());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}
impl Integration {
    pub fn start(&mut self, root: PathBuf, enable: Option<bool>) {
        self.start_action(root, enable, false);
    }
    pub fn repair(&mut self, root: PathBuf) {
        self.start_action(root, None, true);
    }
    fn start_action(&mut self, root: PathBuf, enable: Option<bool>, repair: bool) {
        if self.pending {
            return;
        }
        self.pending = true;
        self.checked = true;
        self.message.clear();
        let (send, receive) = mpsc::channel();
        self.receiver = Some(receive);
        std::thread::spawn(move || {
            let result = (|| {
                if repair {
                    let out = root_command(&root, "sync-menu")?;
                    if !out.status.success() {
                        return Err(explain(&out.stderr, BROKEN));
                    }
                }
                match enable {
                    Some(true) => {
                        let register = || root_command(&root, "register-modern");
                        let first = register()?;
                        if !first.status.success() {
                            let text = String::from_utf8_lossy(&first.stderr);
                            if !text.contains("0x800B0109") && !text.contains("0x800b0109") {
                                return Err(explain(&first.stderr, REFUSED));
                            }
                            if !command(&root, "trust-ready")?.status.success() {
                                return Err("Windows does not trust this version for the first menu. It stays under Show more options.".into());
                            }
                            crate::elevation::run(
                                &root.join("ars-maintenance.exe"),
                                "trust-modern",
                            )?;
                            let retry = register()?;
                            if !retry.status.success() {
                                return Err(explain(&retry.stderr, REFUSED));
                            }
                        }
                    }
                    Some(false) => {
                        let out = root_command(&root, "classic-menu")?;
                        if !out.status.success() {
                            return Err(explain(&out.stderr, BROKEN));
                        }
                    }
                    None => {}
                }
                let out = command(&root, "modern-status")?;
                match out.status.code() {
                    Some(0) => Ok(true),
                    Some(10) => Ok(false),
                    _ => Err(explain(&out.stderr, BROKEN)),
                }
            })();
            let _ = send.send(result);
        });
    }
    pub fn poll(&mut self, root: Option<PathBuf>, ctx: &egui::Context) {
        if !self.checked
            && let Some(root) = root
        {
            self.start(root, None);
        }
        if let Some(receive) = &self.receiver {
            match receive.try_recv() {
                Ok(result) => {
                    self.pending = false;
                    self.receiver = None;
                    match result {
                        Ok(enabled) => {
                            self.enabled = enabled;
                            self.message = if enabled {
                                "Available on the first right-click menu."
                            } else {
                                "Available under Show more options."
                            }
                            .into();
                        }
                        Err(error) => self.message = error,
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = false;
                    self.receiver = None;
                    self.message = "Something went wrong. Reopen Ars to try again.".into();
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100))
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn helper_waits_only_in_child() {
        if std::env::var_os("ARS_TIMEOUT_TEST_CHILD").is_some() {
            std::thread::sleep(Duration::from_secs(30));
        }
    }
    #[test]
    fn an_unresponsive_check_returns_an_error_instead_of_waiting_forever() {
        let started = Instant::now();
        let result = run_command(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "integration::tests::helper_waits_only_in_child"])
                .env("ARS_TIMEOUT_TEST_CHILD", "1"),
            Duration::from_millis(80),
        );
        assert!(result.unwrap_err().contains("did not answer"));
        assert!(started.elapsed() < Duration::from_secs(3));
    }
    #[test]
    fn the_helpers_own_words_never_reach_the_screen() {
        let closing = b"The menu host is still closing. Retry in a moment.";
        assert_eq!(explain(closing, REFUSED), BUSY);
        assert_eq!(explain(b"0x80073CF9 Install failed", REFUSED), REFUSED);
        assert_eq!(explain(b"", BROKEN), BROKEN);
    }
    #[test]
    fn failed_checks_leave_the_button_ready_to_retry() {
        let (send, receive) = mpsc::channel();
        send.send(Err("timed out".into())).unwrap();
        let mut integration = Integration {
            pending: true,
            checked: true,
            receiver: Some(receive),
            ..Default::default()
        };
        integration.poll(None, &egui::Context::default());
        assert!(!integration.pending);
        assert_eq!(integration.message, "timed out");
    }
}
