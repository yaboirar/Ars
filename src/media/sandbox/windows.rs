//! The Windows half: a job that ends the child with Ars, and a token that can hardly do anything.
//!
//! The child is made by std, but asleep. It gets its limits before its first instruction runs.
use super::Level;
use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, PoisonError, RwLock};
use std::time::Duration;
use windows_sys::Win32::Foundation::{HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT,
    SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    CreateRestrictedToken, DACL_SECURITY_INFORMATION, DISABLE_MAX_PRIVILEGE, GetTokenInformation,
    LUA_TOKEN, SID_AND_ATTRIBUTES, SUB_CONTAINERS_AND_OBJECTS_INHERIT, SetTokenInformation,
    TOKEN_ALL_ACCESS, TOKEN_GROUPS, TOKEN_MANDATORY_LABEL, TokenGroups, TokenIntegrityLevel,
    WRITE_RESTRICTED,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_EXECUTE, FILE_GENERIC_READ};
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, DETACHED_PROCESS, GetCurrentProcess, OpenProcessToken, WaitForSingleObject,
};

// Not in the official headers, but unchanged since Windows 8. Browsers make their sandbox with
// the first one. If one of them ever fails, the child gets the next best limits instead.
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateLowBoxToken(
        token: *mut HANDLE,
        existing: HANDLE,
        access: u32,
        attributes: *const c_void,
        package: *const c_void,
        capability_count: u32,
        capabilities: *const c_void,
        handle_count: u32,
        handles: *const HANDLE,
    ) -> i32;
    fn NtSetInformationProcess(process: HANDLE, class: i32, info: *const u32, size: u32) -> i32;
    fn NtResumeProcess(process: HANDLE) -> i32;
}

/// `ProcessAccessToken`
const PROCESS_ACCESS_TOKEN: i32 = 9;

/// The `SID` layout: revision, count, authority, then the numbers.
#[repr(C)]
struct Sid<const N: usize>(u8, u8, [u8; 6], [u32; N]);

static EVERYONE: Sid<1> = Sid(1, 1, [0, 0, 0, 0, 0, 1], [0]);
static LOW_INTEGRITY: Sid<1> = Sid(1, 1, [0, 0, 0, 0, 0, 16], [0x1000]);
/// All app containers. Every program in Program Files lets them in.
static ALL_CONTAINERS: Sid<2> = Sid(1, 2, [0, 0, 0, 0, 0, 15], [2, 1]);
/// An app container of our own. The numbers mean nothing, and no file on earth lets them in.
static CONTAINER: Sid<8> = Sid(
    1,
    8,
    [0, 0, 0, 0, 0, 15],
    [
        2,
        0x4172_7331,
        0x9d3c_07e5,
        0x51be_a2f8,
        0xc604_7b19,
        0x2ae8_d35f,
        0x7f91_46c2,
        0xb85d_1ea7,
    ],
);

/// Ends the child when closed, which Windows also does when Ars is gone.
pub struct Job(OwnedHandle);

impl Job {
    fn create(guard_screen: bool) -> io::Result<Self> {
        let raw = unsafe { CreateJobObjectW(null(), null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Self(unsafe { OwnedHandle::from_raw_handle(raw) });
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
            | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.ProcessMemoryLimit = memory_limit();
        job.set(JobObjectExtendedLimitInformation, &limits)?;
        if guard_screen {
            // No clipboard, no windows of other programs, no logging off, no system settings.
            let limits = JOBOBJECT_BASIC_UI_RESTRICTIONS {
                UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                    | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                    | JOB_OBJECT_UILIMIT_EXITWINDOWS
                    | JOB_OBJECT_UILIMIT_GLOBALATOMS
                    | JOB_OBJECT_UILIMIT_HANDLES
                    | JOB_OBJECT_UILIMIT_READCLIPBOARD
                    | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                    | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
            };
            job.set(JobObjectBasicUIRestrictions, &limits)?;
        }
        Ok(job)
    }

    fn set<T>(&self, class: JOBOBJECTINFOCLASS, value: &T) -> io::Result<()> {
        let size = size_of::<T>() as u32;
        let ok = unsafe {
            SetInformationJobObject(
                self.0.as_raw_handle(),
                class,
                (value as *const T).cast(),
                size,
            )
        };
        done(ok)
    }

    /// A new job with `child` in it.
    fn around(child: &Child) -> io::Result<Self> {
        // Windows refuses the screen limits when Ars itself runs inside somebody's job.
        static GUARD_SCREEN: AtomicBool = AtomicBool::new(true);
        let put = |guard_screen| {
            let job = Self::create(guard_screen)?;
            let ok =
                unsafe { AssignProcessToJobObject(job.0.as_raw_handle(), child.as_raw_handle()) };
            done(ok).map(|()| job)
        };
        if GUARD_SCREEN.load(Ordering::Relaxed)
            && let Ok(job) = put(true)
        {
            return Ok(job);
        }
        let job = put(false)?;
        GUARD_SCREEN.store(false, Ordering::Relaxed);
        Ok(job)
    }

    pub fn terminate(&self) {
        unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
    }
}

fn done(ok: i32) -> io::Result<()> {
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn memory_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) } != 0;
        super::memory_limit(ok.then_some(status.ullTotalPhys))
    })
}

/// A new one for every child: Windows takes a token only once.
fn token(level: Level) -> Option<OwnedHandle> {
    match level {
        Level::Sealed => sealed_token().ok(),
        Level::ReadOnly => read_only_token().ok(),
        Level::Plain => None,
    }
}

fn own_token() -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    done(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut token) })?;
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

/// A copy of our own token without any privilege or administrator rights. With `writers`, it
/// can only change what one of them may change.
fn weaker_token(own: &OwnedHandle, writers: &[SID_AND_ATTRIBUTES]) -> io::Result<OwnedHandle> {
    let mut flags = DISABLE_MAX_PRIVILEGE | LUA_TOKEN;
    if !writers.is_empty() {
        flags |= WRITE_RESTRICTED;
    }
    let mut token = null_mut();
    done(unsafe {
        CreateRestrictedToken(
            own.as_raw_handle(),
            flags,
            0,
            null(),
            0,
            null(),
            writers.len() as u32,
            writers.as_ptr(),
            &mut token,
        )
    })?;
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

/// Lives in an app container that was given nothing: no network, no files of the user, no other
/// programs. Windows itself and the graphics card stay within reach.
fn sealed_token() -> io::Result<OwnedHandle> {
    let weaker = weaker_token(&own_token()?, &[])?;
    let mut token = null_mut();
    let status = unsafe {
        NtCreateLowBoxToken(
            &mut token,
            weaker.as_raw_handle(),
            TOKEN_ALL_ACCESS,
            null(),
            (&raw const CONTAINER).cast(),
            0,
            null(),
            0,
            null(),
        )
    };
    if status < 0 {
        return Err(io::Error::other(format!("status {status:#x}")));
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

/// Reads what the user can read. Changes only what everyone, or this session, may change, and of
/// that only what is open to programs of low integrity.
fn read_only_token() -> io::Result<OwnedHandle> {
    const LOGON_ID: u32 = 0xC000_0000;
    const INTEGRITY: u32 = 0x20;
    let writer = |sid| SID_AND_ATTRIBUTES {
        Sid: sid,
        Attributes: 0,
    };
    let own = own_token()?;
    let groups = token_groups(&own)?;
    let mut writers = vec![writer((&raw const EVERYONE).cast_mut().cast())];
    // SAFETY: Windows filled `groups` with a TOKEN_GROUPS, and it outlives the list.
    let groups = unsafe {
        let list = groups.as_ptr().cast::<TOKEN_GROUPS>();
        let first = (&raw const (*list).Groups).cast::<SID_AND_ATTRIBUTES>();
        std::slice::from_raw_parts(first, (*list).GroupCount as usize)
    };
    // Without the session, a program cannot even load its window library.
    writers.extend(
        groups
            .iter()
            .filter(|g| g.Attributes & LOGON_ID == LOGON_ID)
            .map(|g| writer(g.Sid)),
    );
    let token = weaker_token(&own, &writers)?;
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: (&raw const LOW_INTEGRITY).cast_mut().cast(),
            Attributes: INTEGRITY,
        },
    };
    done(unsafe {
        SetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            (&raw const label).cast(),
            size_of::<TOKEN_MANDATORY_LABEL>() as u32,
        )
    })?;
    Ok(token)
}

/// Lets a sealed program read `folder`. FFmpeg needs that for the libraries it is made of.
///
/// This has to be the group of all containers. With only `CONTAINER` in the list, Windows no
/// longer finds the libraries for a program with a read-only token.
pub fn let_in(folder: &Path) -> io::Result<()> {
    let folder: Vec<u16> = folder.as_os_str().encode_wide().chain(Some(0)).collect();
    let reader = EXPLICIT_ACCESS_W {
        grfAccessPermissions: FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: (&raw const ALL_CONTAINERS).cast_mut().cast(),
        },
    };
    let (path, kind, part) = (folder.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION);
    let (mut old, mut all, mut new) = (null_mut(), null_mut(), null_mut());
    // SAFETY: Windows fills in `old`, a part of `all`, and `new`. Both are freed once, here.
    let error = unsafe {
        let (owner, group, audit) = (null_mut(), null_mut(), null_mut());
        let mut error =
            GetNamedSecurityInfoW(path, kind, part, owner, group, &mut old, audit, &mut all);
        if error == 0 {
            error = SetEntriesInAclW(1, &reader, old, &mut new);
        }
        if error == 0 {
            error = SetNamedSecurityInfoW(path, kind, part, null_mut(), null_mut(), new, null());
        }
        LocalFree(new.cast());
        LocalFree(all);
        error
    };
    match error {
        0 => Ok(()),
        error => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

fn token_groups(token: &OwnedHandle) -> io::Result<Vec<u64>> {
    let token = token.as_raw_handle();
    let mut size = 0;
    unsafe { GetTokenInformation(token, TokenGroups, null_mut(), 0, &mut size) };
    // Whole u64s, so that the pointers inside are aligned.
    let mut data = vec![0_u64; (size as usize).div_ceil(8).max(1)];
    let room = (data.len() * 8) as u32;
    let into = data.as_mut_ptr().cast();
    done(unsafe { GetTokenInformation(token, TokenGroups, into, room, &mut size) })?;
    Ok(data)
}

/// Only possible before the first instruction of the child.
fn give_token(child: &Child, token: &OwnedHandle) -> bool {
    let info = [token.as_raw_handle(), null_mut()];
    let status = unsafe {
        NtSetInformationProcess(
            child.as_raw_handle(),
            PROCESS_ACCESS_TOKEN,
            info.as_ptr().cast(),
            size_of::<[HANDLE; 2]>() as u32,
        )
    };
    status >= 0
}

/// Starts `command` with the rights of `level`, or the next best ones this Windows can give.
pub fn spawn(command: &mut Command, level: Level) -> io::Result<(Child, Job)> {
    // Without a console there is no console host to start either.
    command.creation_flags(DETACHED_PROCESS | CREATE_SUSPENDED);
    let (child, job) = spawn_in_job(command)?;
    let _ = [Level::Sealed, Level::ReadOnly]
        .into_iter()
        .filter(|l| *l >= level)
        .filter_map(token)
        .any(|token| give_token(&child, &token));
    if unsafe { NtResumeProcess(child.as_raw_handle()) } >= 0 {
        return Ok((child, job));
    }
    job.terminate();
    command.creation_flags(DETACHED_PROCESS);
    spawn_in_job(command)
}

/// Held while there is a child that does not belong to a job yet.
static STARTING: RwLock<()> = RwLock::new(());

/// Waits for a child that is just being made, and lets no other one start. Without a job it would
/// stay behind asleep when Ars ends now.
pub fn end_starts() {
    std::mem::forget(STARTING.write().unwrap_or_else(PoisonError::into_inner));
}

fn spawn_in_job(command: &mut Command) -> io::Result<(Child, Job)> {
    let _starting = STARTING.read().unwrap_or_else(PoisonError::into_inner);
    let mut child = command.spawn()?;
    match Job::around(&child) {
        Ok(job) => Ok((child, job)),
        Err(e) => {
            let _ = child.kill();
            Err(e)
        }
    }
}

/// Waits for a child that was told to stop, but not for long. Nothing is left behind if it takes
/// longer: the job sees to it.
pub fn finish(child: &mut Child, limit: Duration) {
    unsafe { WaitForSingleObject(child.as_raw_handle(), limit.as_millis() as u32) };
}

/// Whether the file is on another computer, which has its own idea of what this child may do.
pub fn is_remote(path: &std::path::Path) -> bool {
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_REMOTE: u32 = 4;
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
            unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
        }
        _ => true,
    }
}

#[cfg(test)]
pub fn can_stop(process: u32) -> bool {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_CREATE_THREAD, PROCESS_VM_WRITE,
    };
    let open = |rights| {
        let handle = unsafe { OpenProcess(rights, 0, process) };
        if handle.is_null() {
            return false;
        }
        drop(unsafe { OwnedHandle::from_raw_handle(handle) });
        true
    };
    open(PROCESS_VM_WRITE) || open(PROCESS_CREATE_THREAD)
}
