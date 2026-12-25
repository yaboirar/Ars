//! One window per Windows user/session, including launches with package identity.
//! A message-only window receives bounded activations without idle polling.
use crate::{Context, StartupSelection};
use std::{
    io,
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM,
        LRESULT, WPARAM,
    },
    System::{
        DataExchange::COPYDATASTRUCT, LibraryLoader::GetModuleHandleW, Threading::CreateMutexW,
    },
    UI::WindowsAndMessaging::*,
};
const MAX_BYTES: usize = 16 * 1024 * 1024;
const PROTOCOL: usize = 0x414e0001;
static INBOX: OnceLock<Arc<Inbox>> = OnceLock::new();
/// What the running Ars answers.
const ACCEPTED: usize = 1;
const CLOSING: usize = 2;
struct Inbox {
    receiver: Mutex<mpsc::Receiver<Option<StartupSelection>>>,
    context: Mutex<Option<Context>>,
    /// This Ars has no window any more and only saves. The next one waits for that.
    is_closing: AtomicBool,
}
struct Listener {
    sender: mpsc::SyncSender<Option<StartupSelection>>,
    inbox: Arc<Inbox>,
}
pub struct Primary {
    mutex: HANDLE,
    window: usize,
    worker: Option<JoinHandle<()>>,
}
impl Drop for Primary {
    fn drop(&mut self) {
        // Our dedicated message thread owns this window; no UI/Explorer thread is stopped.
        unsafe {
            PostMessageW(self.window as HWND, WM_CLOSE, 0, 0);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        unsafe {
            CloseHandle(self.mutex);
        }
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn name(profile: &Path) -> String {
    // Stable across rebuilds; the same user must find the same running endpoint.
    let hash = profile
        .to_string_lossy()
        .to_lowercase()
        .bytes()
        .fold(0xcbf29ce484222325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
    format!("Ars.Activation.{hash:016x}")
}
// Windows copies WM_COPYDATA bytes into this process for the duration of the call.
// User data points to Listener on this thread's stack until DestroyWindow returns.
unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match message {
            WM_NCCREATE => {
                let create = &*(l as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                // DefWindowProc stores the creation title used to find this endpoint.
                DefWindowProcW(hwnd, message, w, l)
            }
            WM_COPYDATA => {
                let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Listener;
                if state.is_null() || l == 0 {
                    return 0;
                }
                let data = &*(l as *const COPYDATASTRUCT);
                if data.dwData != PROTOCOL
                    || data.cbData == 0
                    || data.cbData as usize > MAX_BYTES
                    || data.lpData.is_null()
                {
                    return 0;
                }
                let bytes =
                    std::slice::from_raw_parts(data.lpData.cast::<u8>(), data.cbData as usize);
                let Ok(selection) = serde_json::from_slice::<Option<StartupSelection>>(bytes)
                else {
                    return 0;
                };
                if let Some(sel) = &selection
                    && !sel.is_valid_ipc()
                {
                    return 0;
                }
                let state = &*state;
                if state.inbox.is_closing.load(Ordering::Acquire) {
                    return CLOSING as LRESULT;
                }
                if state.sender.try_send(selection).is_err() {
                    return 0;
                }
                if let Ok(context) = state.inbox.context.lock()
                    && let Some(context) = context.as_ref()
                {
                    context.request_repaint();
                }
                ACCEPTED as LRESULT
            }
            WM_CLOSE => {
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, message, w, l),
        }
    }
}
fn listen(profile: &Path) -> io::Result<Option<(Primary, Arc<Inbox>)>> {
    let title = name(profile);
    let mutex_name = wide(&format!("Local\\{title}"));
    // Default object ACL and Local namespace limit this lock to the user/session.
    let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr()) };
    if mutex.is_null() {
        return Err(io::Error::last_os_error());
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            CloseHandle(mutex);
        }
        return Ok(None);
    }
    let (sender, receiver) = mpsc::sync_channel(8);
    let inbox = Arc::new(Inbox {
        receiver: Mutex::new(receiver),
        context: Mutex::new(None),
        is_closing: AtomicBool::new(false),
    });
    let worker_inbox = inbox.clone();
    let (ready, started) = mpsc::sync_channel(1);
    let worker = match thread::Builder::new()
        .name("ars-activation".into())
        .spawn(move || {
            let mut state = Listener {
                sender,
                inbox: worker_inbox,
            };
            let class = wide("Ars.Activation.Window");
            let title = wide(&title);
            unsafe {
                let module = GetModuleHandleW(std::ptr::null());
                let definition = WNDCLASSW {
                    lpfnWndProc: Some(window_proc),
                    hInstance: module,
                    lpszClassName: class.as_ptr(),
                    ..std::mem::zeroed()
                };
                RegisterClassW(&definition);
                let window = CreateWindowExW(
                    0,
                    class.as_ptr(),
                    title.as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    std::ptr::null_mut(),
                    module,
                    (&mut state as *mut Listener).cast(),
                );
                if window.is_null() {
                    let _ = ready.send(Err(io::Error::last_os_error()));
                    return;
                }
                let _ = ready.send(Ok(window as usize));
                let mut message: MSG = std::mem::zeroed();
                while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }) {
        Ok(worker) => worker,
        Err(e) => {
            unsafe {
                CloseHandle(mutex);
            }
            return Err(e);
        }
    };
    let window = match started.recv().map_err(io::Error::other).and_then(|r| r) {
        Ok(window) => window,
        Err(e) => {
            let _ = worker.join();
            unsafe {
                CloseHandle(mutex);
            }
            return Err(e);
        }
    };
    Ok(Some((
        Primary {
            mutex,
            window,
            worker: Some(worker),
        },
        inbox,
    )))
}
/// Hands `selection` to the Ars that is running. Says no when that one is just going away.
fn forward(profile: &Path, selection: &Option<StartupSelection>) -> io::Result<bool> {
    let class = wide("Ars.Activation.Window");
    let title = wide(&name(profile));
    let window = unsafe {
        FindWindowExW(
            HWND_MESSAGE,
            std::ptr::null_mut(),
            class.as_ptr(),
            title.as_ptr(),
        )
    };
    if window.is_null() {
        return Ok(false);
    }
    let bytes = serde_json::to_vec(selection)?;
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::other("Selection is too large."));
    }
    let data = COPYDATASTRUCT {
        dwData: PROTOCOL,
        cbData: bytes.len() as u32,
        lpData: bytes.as_ptr() as _,
    };
    let mut result = 0;
    // Payload stays alive until this bounded synchronous copy completes.
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(window, &mut pid);
        if pid != 0 {
            AllowSetForegroundWindow(pid);
        }
        let sent = SendMessageTimeoutW(
            window,
            WM_COPYDATA,
            0,
            (&data as *const COPYDATASTRUCT) as isize,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            3000,
            &mut result,
        );
        if sent == 0 {
            if GetLastError() == ERROR_ACCESS_DENIED {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Ars is running with elevated permissions. Close the Administrator window and reopen Ars normally.",
                ));
            }
            return Err(io::Error::other(
                "Ars could not accept the selection. Try again after the current operation finishes.",
            ));
        }
        if result == CLOSING {
            return Ok(false);
        }
        if result != ACCEPTED {
            return Err(io::Error::other(
                "Ars could not accept the selection. Try again after the current operation finishes.",
            ));
        }
    }
    Ok(true)
}
/// The player and the tools each have one window.
///
/// Returns what this one has to open, or nothing when another Ars has taken it over.
pub fn start(
    is_player: bool,
    selection: Option<StartupSelection>,
) -> io::Result<Option<(Primary, Option<StartupSelection>)>> {
    // USERPROFILE stays the same with and without sparse-package identity.
    // AppData filesystem paths can be redirected by Windows for packaged launches.
    let profile = std::env::var_os("USERPROFILE")
        .ok_or_else(|| io::Error::other("Windows user profile is unavailable."))?;
    let mut profile = std::path::PathBuf::from(profile);
    if is_player {
        profile.push("player");
    }
    let Some((primary, inbox, selection)) = open_or_forward(&profile, selection)? else {
        return Ok(None);
    };
    INBOX
        .set(inbox)
        .map_err(|_| io::Error::other("App activation already initialized."))?;
    Ok(Some((primary, selection)))
}
type Opened = (Primary, Arc<Inbox>, Option<StartupSelection>);
fn open_or_forward(
    profile: &Path,
    mut selection: Option<StartupSelection>,
) -> io::Result<Option<Opened>> {
    let mut is_readable = false;
    // The other one may be starting or closing, which can take as long as the disk is busy.
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        if let Some((primary, inbox)) = listen(profile)? {
            return Ok(Some((primary, inbox, selection)));
        }
        if !is_readable {
            is_readable = true;
            // Consume a package-local manifest in the launching process. The existing
            // un-packaged UI cannot reliably read a path redirected by package identity.
            use StartupSelection::*;
            let read = |path: std::path::PathBuf| {
                crate::selection::read_request(&path, &crate::selection::directory())
                    .map_err(io::Error::other)
            };
            selection = match selection {
                Some(Request(path)) => Some(Files(read(path)?)),
                Some(RemuxRequest(path)) => Some(RemuxFiles(read(path)?)),
                Some(CompressRequest(path)) => Some(CompressFiles(read(path)?)),
                Some(TrimRequest(path)) => Some(TrimFiles(read(path)?)),
                Some(DiagnoseRequest(path)) => Some(DiagnoseFiles(read(path)?)),
                Some(RecoverRequest(path)) => Some(RecoverFiles(read(path)?)),
                Some(TracksRequest(path)) => Some(TracksFiles(read(path)?)),
                other => other,
            };
        }
        if forward(profile, &selection)? {
            return Ok(None);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other(
                "The running Ars window is not responding.",
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
}
/// From here on, another start of Ars waits until this one is gone.
pub fn close() {
    if let Some(inbox) = INBOX.get() {
        inbox.is_closing.store(true, Ordering::Release);
    }
}
pub fn attach(ctx: &Context) {
    if let Some(inbox) = INBOX.get()
        && let Ok(mut context) = inbox.context.lock()
    {
        *context = Some(ctx.clone());
    }
}
pub fn next() -> Option<Option<StartupSelection>> {
    INBOX.get()?.receiver.lock().ok()?.try_recv().ok()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn second_launch_forwards_arbitrary_filenames_and_lock_recovers() {
        let profile = std::env::temp_dir().join(format!("ars-instance-{}", std::process::id()));
        let (primary, inbox) = listen(&profile).unwrap().unwrap();
        assert!(listen(&profile).unwrap().is_none());
        let files = vec![std::path::PathBuf::from(
            r"C:\Videos\random capture 日本語.mp4",
        )];
        assert!(forward(&profile, &Some(StartupSelection::Files(files.clone()))).unwrap());
        let selection = inbox.receiver.lock().unwrap().try_recv().unwrap();
        assert!(matches!(selection, Some(StartupSelection::Files(received)) if received == files));
        assert!(forward(&profile, &None).unwrap());
        assert!(inbox.receiver.lock().unwrap().try_recv().unwrap().is_none());
        drop(primary);
        let (primary, _) = listen(&profile).unwrap().unwrap();
        drop(primary);
    }
    /// Closing one video and opening the next one right away.
    #[test]
    fn a_start_waits_for_the_one_that_is_closing() {
        let profile = std::env::temp_dir().join(format!("ars-closing-{}", std::process::id()));
        let (primary, inbox) = listen(&profile).unwrap().unwrap();
        inbox.is_closing.store(true, Ordering::Release);
        let files = vec![std::path::PathBuf::from(r"C:\Videos\next.mp4")];
        let selection = Some(StartupSelection::PlayFiles(files.clone()));
        let next = thread::spawn(move || {
            let (_primary, _, selection) = open_or_forward(&profile, selection).unwrap().unwrap();
            selection
        });
        // It is still saving. The next one may neither give up nor hand its file over.
        thread::sleep(Duration::from_millis(300));
        assert!(!next.is_finished());
        assert!(inbox.receiver.lock().unwrap().try_recv().is_err());
        drop(primary);
        let selection = next.join().unwrap();
        assert!(matches!(selection, Some(StartupSelection::PlayFiles(kept)) if kept == files));
    }
    #[test]
    fn separate_process_hands_off_without_starting_another_primary() {
        let profile =
            std::env::temp_dir().join(format!("ars-process-handoff-{}", std::process::id()));
        let (primary, inbox) = listen(&profile).unwrap().unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "instance::tests::activation_child", "--ignored"])
            .env("ARS_TEST_ACTIVATION_PROFILE", &profile)
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stdout)
        );
        let received = inbox.receiver.lock().unwrap().try_recv().unwrap();
        assert!(matches!(received, Some(StartupSelection::Files(files))
            if files == vec![std::path::PathBuf::from(r"C:\Videos\2026-10-26 22-10-06.mp4")]));
        drop(primary);
    }
    #[test]
    #[ignore = "only called by the separate-process handoff test"]
    fn activation_child() {
        let profile =
            std::path::PathBuf::from(std::env::var_os("ARS_TEST_ACTIVATION_PROFILE").unwrap());
        assert!(listen(&profile).unwrap().is_none());
        let file = std::path::PathBuf::from(r"C:\Videos\2026-10-26 22-10-06.mp4");
        assert!(forward(&profile, &Some(StartupSelection::Files(vec![file]))).unwrap());
    }
}
