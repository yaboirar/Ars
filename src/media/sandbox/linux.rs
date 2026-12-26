//! The Linux half: limits that the child puts on itself between fork and exec, for good.
//!
//! Everything that needs memory is prepared before the fork. After it, only system calls are
//! allowed, because another thread may have held a lock at that moment.
use super::Level;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

/// Starts `command` with the rights of `level`, or the next best ones this kernel can give.
pub fn spawn(command: &mut Command, level: Level) -> io::Result<Child> {
    let files = file_rules(level, Path::new(command.get_program()));
    let calls = (level != Level::Plain).then(forbidden_calls);
    let memory = super::memory_limit(physical_memory()) as libc::rlim_t;
    let parent = unsafe { libc::getpid() };
    // SAFETY: only system calls, on values made before the fork.
    unsafe {
        command.pre_exec(move || {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as usize);
            // Ars may have ended just before that call.
            if libc::getppid() != parent {
                libc::_exit(1);
            }
            libc::prctl(
                libc::PR_SET_NO_NEW_PRIVS,
                1_usize,
                0_usize,
                0_usize,
                0_usize,
            );
            limit(libc::RLIMIT_DATA, memory);
            // Not 0: with 1, the kernel does not even start a crash reporter.
            limit(libc::RLIMIT_CORE, 1);
            let guarded = files.as_ref().is_some_and(|rules| {
                libc::syscall(libc::SYS_landlock_restrict_self, rules.as_raw_fd(), 0_u32) == 0
            });
            if !guarded && level != Level::Plain {
                // An old kernel. At least no file can grow.
                libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
                limit(libc::RLIMIT_FSIZE, 0);
            }
            if let Some(calls) = &calls {
                let program = libc::sock_fprog {
                    len: calls.len() as libc::c_ushort,
                    filter: calls.as_ptr().cast_mut(),
                };
                libc::prctl(
                    libc::PR_SET_SECCOMP,
                    libc::SECCOMP_MODE_FILTER as libc::c_ulong,
                    &raw const program,
                );
            }
            Ok(())
        });
    }
    command.spawn()
}

/// Lowers a limit, never raises it.
fn limit(what: libc::__rlimit_resource_t, most: libc::rlim_t) {
    let mut now = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    unsafe {
        if libc::getrlimit(what, &mut now) == 0 {
            now.rlim_max = now.rlim_max.min(most);
            now.rlim_cur = now.rlim_max;
            libc::setrlimit(what, &now);
        }
    }
}

fn physical_memory() -> Option<u64> {
    let (pages, size) = unsafe {
        (
            libc::sysconf(libc::_SC_PHYS_PAGES),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    u64::try_from(pages)
        .ok()?
        .checked_mul(u64::try_from(size).ok()?)
}

/// Waits for a child that was told to stop, but not for long. A thread takes over if it takes
/// longer, or it would stay around as a zombie.
pub fn finish(child: &mut Child, limit: Duration) {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        thread::sleep(Duration::from_millis(1));
    }
    let pid = child.id() as libc::pid_t;
    let _ = thread::Builder::new()
        .name("ars-reap".into())
        .spawn(move || unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) });
}

// Landlock, from linux/landlock.h.
const EXECUTE: u64 = 1;
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
const IOCTL_DEV: u64 = 1 << 15;
const READ: u64 = EXECUTE | READ_FILE | READ_DIR;

#[repr(C)]
struct Ruleset {
    files: u64,
    network: u64,
    scoped: u64,
}

#[repr(C, packed)]
struct PathRule {
    allowed: u64,
    parent: i32,
}

/// What the child may do with files, and no TCP. `None` before Linux 5.13.
fn file_rules(level: Level, program: &Path) -> Option<OwnedFd> {
    /// Where systems keep programs, drivers and settings, and never the files of a user.
    const SYSTEM: [&str; 14] = [
        "/usr", "/lib", "/lib32", "/lib64", "/bin", "/sbin", "/etc", "/opt", "/nix", "/gnu",
        "/snap", "/app", "/sys", "/proc",
    ];
    const DEVICES: [&str; 6] = [
        "/dev/null",
        "/dev/zero",
        "/dev/random",
        "/dev/urandom",
        "/dev/dri",
        "/dev/dxg",
    ];
    const VERSION: u32 = 1;
    if level == Level::Plain {
        return None;
    }
    let version = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<Ruleset>(),
            0_usize,
            VERSION,
        )
    };
    // Each version knows more: 13 rights at first, then moving, shortening, devices.
    let known: u32 = match version {
        ..=0 => return None,
        1 => 13,
        2 => 14,
        3 | 4 => 15,
        _ => 16,
    };
    let all = Ruleset {
        files: (1 << known) - 1,
        network: if version >= 4 { 0b11 } else { 0 },
        scoped: if version >= 6 { 0b11 } else { 0 },
    };
    let rules = unsafe {
        let fd = libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &raw const all,
            size_of::<Ruleset>(),
            0_u32,
        );
        if fd < 0 {
            return None;
        }
        OwnedFd::from_raw_fd(fd as i32)
    };
    let allow = |path: &Path, rights: u64| {
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open(path)
            .ok()?;
        let rights = if file.metadata().ok()?.is_dir() {
            rights
        } else {
            rights & !READ_DIR
        };
        let rule = PathRule {
            allowed: rights & all.files,
            parent: file.as_raw_fd(),
        };
        const PATH_RULE: libc::c_int = 1;
        let status = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                rules.as_raw_fd(),
                PATH_RULE,
                &raw const rule,
                0_u32,
            )
        };
        (status == 0).then_some(())
    };
    if level == Level::ReadOnly {
        allow(Path::new("/"), READ)?;
    } else {
        for path in SYSTEM {
            allow(Path::new(path), READ);
        }
        allow(program, READ);
        // The FFmpeg that comes with Ars has its libraries beside its own folder.
        if let Some(folder) = program.parent().filter(|p| p.ends_with("ffmpeg")) {
            allow(&folder.with_file_name("lib"), READ);
        }
    }
    let nvidia = std::fs::read_dir("/dev").into_iter().flatten().flatten();
    let nvidia = nvidia
        .filter(|f| f.file_name().to_string_lossy().starts_with("nvidia"))
        .map(|f| f.path());
    for path in DEVICES.iter().map(PathBuf::from).chain(nvidia) {
        allow(&path, READ_FILE | READ_DIR | WRITE_FILE | IOCTL_DEV);
    }
    Some(rules)
}

/// A filter that refuses system calls for the network, for starting programs beside this one,
/// for reaching into other programs, and for changing files in ways Landlock does not cover.
/// Replacing itself with another program is allowed: that one is held by the same limits.
fn forbidden_calls() -> Vec<libc::sock_filter> {
    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xC000_00B7;
    const LOAD: u32 = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
    const IF_EQUAL: u32 = libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K;
    const IF_SET: u32 = libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K;
    const IF_AT_LEAST: u32 = libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K;
    const RETURN: u32 = libc::BPF_RET | libc::BPF_K;
    // Where `struct seccomp_data` keeps them.
    const NUMBER: u32 = 0;
    const ARCHITECTURE: u32 = 4;
    const FIRST_ARGUMENT: u32 = 16;
    // Numbers from here on are the 32-bit pointer variant of the same calls.
    const X32: u32 = 0x4000_0000;
    const REFUSE: u32 = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
    // Makes the C library fall back to an older call, whose arguments a filter can see.
    const UNKNOWN: u32 = libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32;

    let refused = [
        libc::SYS_socket,
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_kill,
        libc::SYS_tkill,
        libc::SYS_rt_sigqueueinfo,
        libc::SYS_rt_tgsigqueueinfo,
        libc::SYS_pidfd_open,
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_mount,
        libc::SYS_bpf,
        libc::SYS_perf_event_open,
        libc::SYS_userfaultfd,
        libc::SYS_keyctl,
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_fchmod,
        libc::SYS_fchmodat,
        libc::SYS_fchown,
        libc::SYS_fchownat,
        libc::SYS_utimensat,
        libc::SYS_setxattr,
        libc::SYS_lsetxattr,
        libc::SYS_fsetxattr,
        libc::SYS_removexattr,
        libc::SYS_lremovexattr,
        libc::SYS_fremovexattr,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_fork,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_vfork,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_chmod,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_chown,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_lchown,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_utime,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_utimes,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_futimesat,
    ];
    let unknown = [libc::SYS_clone3, libc::SYS_io_uring_setup];

    let step = |code: u32, k: u32, yes: u8, no: u8| libc::sock_filter {
        code: code as u16,
        jt: yes,
        jf: no,
        k,
    };
    let mut filter = vec![
        step(LOAD, ARCHITECTURE, 0, 0),
        step(IF_EQUAL, ARCH, 1, 0),
        step(RETURN, REFUSE, 0, 0),
        step(LOAD, NUMBER, 0, 0),
        step(IF_AT_LEAST, X32, 0, 1),
        step(RETURN, UNKNOWN, 0, 0),
    ];
    for (calls, answer) in [(&refused[..], REFUSE), (&unknown[..], UNKNOWN)] {
        for call in calls {
            filter.push(step(IF_EQUAL, *call as u32, 0, 1));
            filter.push(step(RETURN, answer, 0, 0));
        }
    }
    // New threads are fine, new processes are not.
    filter.extend([
        step(IF_EQUAL, libc::SYS_clone as u32, 0, 3),
        step(LOAD, FIRST_ARGUMENT, 0, 0),
        step(IF_SET, libc::CLONE_THREAD as u32, 1, 0),
        step(RETURN, REFUSE, 0, 0),
        step(RETURN, libc::SECCOMP_RET_ALLOW, 0, 0),
    ]);
    filter
}

#[cfg(test)]
pub fn can_stop(process: u32) -> bool {
    unsafe { libc::kill(process as libc::pid_t, 0) == 0 }
}
