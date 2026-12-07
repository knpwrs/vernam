//! Runs a program from outside the app (FFmpeg) on files other people sent,
//! confined by the operating system. The program may read the files it's
//! given, its own installation and the system's libraries. It may write no
//! file, create no socket and start no other process, it can't act on the
//! app, and it inherits none of the app's open files; its CPU time is capped.
//!
//! Signal Desktop never runs such a program: it decodes video in Chromium's
//! sandboxed renderer. Vernam has no renderer, so it confines each run.
//!
//! - macOS: Seatbelt, through `/usr/bin/sandbox-exec`. Apple marks the tool
//!   deprecated but ships it, and it applies the profile in a process that
//!   is still single-threaded, which calling `sandbox_init` between fork and
//!   exec in this multithreaded app wouldn't be.
//! - Linux (x86_64 and arm64): Landlock for files (kernel 5.13 or later) and
//!   a seccomp filter for what Landlock leaves out (sockets, permissions and
//!   times of files, truncating them, other processes), applied in the child
//!   between fork and exec with raw system calls only. Without Landlock,
//!   [`command`] fails rather than run the program unconfined.
//! - Elsewhere: [`command`] fails.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// CPU time a run may use, across all its threads: decoding the first 15
/// seconds of a 4K video takes a few. Spinning on a crafted file ends here.
pub const CPU_SECONDS: u64 = 120;

/// A [`Command`] that runs `program`, confined, allowed to read `reads`
/// (files or directories) and nothing of the user's besides. Add arguments
/// and pipes as usual; the environment starts empty.
pub fn command(program: &Path, reads: &[&Path]) -> io::Result<Command> {
    let given = program;
    let program = program.canonicalize()?;
    let reads = reads.iter().map(|path| path.canonicalize()).collect::<io::Result<Vec<_>>>()?;
    let mut command = platform::command(given, &program, &reads)?;
    command.env_clear().stdin(std::process::Stdio::null());
    Ok(command)
}

/// Where `program`'s own libraries are, besides the system's: Homebrew's
/// formulas link each other's, all under its Cellar; a program in a `bin`
/// has its directory and the `lib` beside it. A program anywhere else (a
/// download, say) gets only itself, never the directory it's in, and `/` is
/// never one.
fn program_dirs(program: &Path) -> Vec<PathBuf> {
    if let Some(cellar) = program.ancestors().find(|dir| dir.file_name().is_some_and(|name| name == "Cellar")) {
        return vec![cellar.to_owned()];
    }
    let Some(dir) = program.parent().filter(|dir| dir.file_name().is_some_and(|name| name == "bin")) else { return Vec::new() };
    let mut dirs = vec![dir.to_owned()];
    if let Some(prefix) = dir.parent() {
        dirs.extend(["lib", "lib64"].map(|lib| prefix.join(lib)).into_iter().filter(|lib| lib.is_dir()));
    }
    dirs
}

/// In the child, between fork and exec: files the app opened stay out of
/// the program (marked close-on-exec), and the CPU limit is set. Raw system
/// calls only.
#[cfg(unix)]
fn prepare_child() -> io::Result<()> {
    mark_cloexec_from(3);
    let limit = |resource, value: u64| {
        let limit = libc::rlimit { rlim_cur: value as libc::rlim_t, rlim_max: value as libc::rlim_t };
        // SAFETY: setrlimit reads the struct on the stack.
        if unsafe { libc::setrlimit(resource, &limit) } != 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    };
    limit(libc::RLIMIT_CPU, CPU_SECONDS)?;
    limit(libc::RLIMIT_CORE, 0)?;
    // Memory it may take for itself (Linux counts private mappings; macOS
    // doesn't enforce it): decoding 4K takes a few hundred megabytes.
    #[cfg(target_os = "linux")]
    limit(libc::RLIMIT_DATA, 4 << 30)?;
    // It writes only to its pipes, which this doesn't limit.
    limit(libc::RLIMIT_FSIZE, 0)
}

/// Marks every descriptor from `first` close-on-exec. The pipe `Command`
/// reports exec errors through is close-on-exec already, so it still works.
#[cfg(unix)]
fn mark_cloexec_from(first: libc::c_int) {
    #[cfg(target_os = "linux")]
    {
        const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
        // SAFETY: a system call on descriptors only (Linux 5.11 and later).
        if unsafe { libc::syscall(libc::SYS_close_range, first as libc::c_uint, libc::c_uint::MAX, CLOSE_RANGE_CLOEXEC) } == 0 {
            return;
        }
    }
    // SAFETY: getrlimit and fcntl touch only the struct and descriptors.
    unsafe {
        let mut files = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        let end = if libc::getrlimit(libc::RLIMIT_NOFILE, &mut files) == 0 { files.rlim_cur.min(1 << 16) as libc::c_int } else { 1 << 16 };
        for fd in first..end {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 && flags & libc::FD_CLOEXEC == 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::OsString;
    use std::io;
    use std::os::unix::process::CommandExt as _;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// Denies everything, then allows what a program needs to start and
    /// what the caller adds. To start: the system's libraries, Rosetta's
    /// (an Intel-only program runs through it), `/` itself, which dyld
    /// reads, file metadata, which path lookups need, and the hardware and
    /// system version (thread counts, CPU features), not other processes'
    /// arguments. Forking, signals to other processes and every Mach
    /// service stay denied. Paths go in as parameters, never into the
    /// profile's text.
    const PROFILE: &str = r#"(version 1)
(deny default)
(allow process-exec (literal (param "PROGRAM")))
(allow file-read-metadata)
(allow sysctl-read (sysctl-name-prefix "hw.") (sysctl-name-prefix "machdep.") (sysctl-name-prefix "kern.os") (sysctl-name "kern.version") (sysctl-name "sysctl.proc_cputype"))
(allow file-read* (literal "/") (literal "/dev/null") (literal "/dev/urandom") (literal "/dev/random"))
(allow file-read* file-map-executable (subpath "/usr/lib") (subpath "/System") (literal (param "PROGRAM")))
(allow file-read* file-map-executable (subpath "/Library/Apple/usr/libexec/oah") (subpath "/private/var/db/oah"))
"#;

    pub fn command(_given: &Path, program: &Path, reads: &[PathBuf]) -> io::Result<Command> {
        let mut profile = String::from(PROFILE);
        let mut params: Vec<(String, &Path)> = vec![("PROGRAM".into(), program)];
        let dirs = super::program_dirs(program);
        for (i, dir) in dirs.iter().enumerate() {
            profile.push_str(&format!("(allow file-read* file-map-executable (subpath (param \"LIB{i}\")))\n"));
            params.push((format!("LIB{i}"), dir));
        }
        for (i, read) in reads.iter().enumerate() {
            let filter = if read.is_dir() { "subpath" } else { "literal" };
            profile.push_str(&format!("(allow file-read* ({filter} (param \"READ{i}\")))\n"));
            params.push((format!("READ{i}"), read));
        }
        let mut command = Command::new("/usr/bin/sandbox-exec");
        command.arg("-p").arg(profile);
        for (key, path) in params {
            let mut define = OsString::from(format!("{key}="));
            define.push(path);
            command.arg("-D").arg(define);
        }
        command.arg(program);
        // SAFETY: prepare_child makes raw system calls only.
        unsafe { command.pre_exec(super::prepare_child) };
        Ok(command)
    }
}

#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
mod platform {
    use std::io;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::process::CommandExt as _;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    // Landlock's access rights (linux/landlock.h).
    const EXECUTE: u64 = 1 << 0;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    /// Every file right of ABI 1: writing, removing and making files of
    /// every kind among them.
    const ABI1_FS: u64 = (1 << 13) - 1;
    const REFER: u64 = 1 << 13;
    const TRUNCATE: u64 = 1 << 14;
    const IOCTL_DEV: u64 = 1 << 15;
    const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
    const SCOPE_SIGNAL: u64 = 1 << 1;
    const CREATE_RULESET_VERSION: u32 = 1 << 0;
    const RULE_PATH_BENEATH: libc::c_int = 1;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
        handled_access_net: u64,
        scoped: u64,
    }

    #[repr(C, packed)]
    struct PathBeneath {
        allowed_access: u64,
        parent_fd: i32,
    }

    /// Where a program's libraries and the dynamic loader's files are.
    const SYSTEM: &[&str] = &[
        "/usr", "/lib", "/lib64", "/lib32", "/bin", "/sbin", "/etc/ld.so.cache", "/etc/ld.so.conf", "/etc/ld.so.conf.d", "/nix/store", "/gnu/store", "/app",
    ];

    // seccomp (linux/seccomp.h, linux/filter.h).
    const BPF_LD_W_ABS: u16 = 0x20;
    const BPF_JEQ_K: u16 = 0x15;
    const BPF_JGE_K: u16 = 0x35;
    const BPF_JSET_K: u16 = 0x45;
    const BPF_RET_K: u16 = 0x06;
    const RET_KILL_PROCESS: u32 = 0x8000_0000;
    const RET_ERRNO: u32 = 0x0005_0000;
    const RET_ALLOW: u32 = 0x7fff_0000;
    const SECCOMP_MODE_FILTER: libc::c_ulong = 2;
    #[cfg(target_arch = "x86_64")]
    const AUDIT_ARCH: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const AUDIT_ARCH: u32 = 0xC000_00B7;
    /// Where a system call's arguments start in `seccomp_data` (the low
    /// half of each, on these little-endian machines).
    const ARGS: u32 = 16;
    /// Newer system calls, numbered alike everywhere, which libc may not
    /// name yet.
    const SYS_FCHMODAT2: u32 = 452;
    const SYS_SETXATTRAT: u32 = 463;
    const SYS_REMOVEXATTRAT: u32 = 466;
    /// Stands for the child's own process id until it's known.
    const SELF: u32 = u32::MAX;

    /// What the child applies before exec, made beforehand so the child
    /// only makes system calls.
    struct Jail {
        rules: Vec<(OwnedFd, u64)>,
        attr: RulesetAttr,
        attr_size: usize,
        filter: Vec<libc::sock_filter>,
        /// Where `filter` compares against the child's own process id.
        own_pid_at: Vec<usize>,
    }

    pub fn command(given: &Path, program: &Path, reads: &[PathBuf]) -> io::Result<Command> {
        // SAFETY: asks for the ABI version; no pointers.
        let abi = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<RulesetAttr>(), 0usize, CREATE_RULESET_VERSION) };
        if abi < 1 {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "no Landlock (Linux 5.13 or later, with Landlock enabled), so nothing from outside the app runs on received files"));
        }
        let mut handled = ABI1_FS;
        if abi >= 2 {
            handled |= REFER;
        }
        if abi >= 3 {
            handled |= TRUNCATE;
        }
        if abi >= 5 {
            handled |= IOCTL_DEV;
        }
        // From ABI 6, it can't signal processes outside (the app) or reach
        // their abstract sockets either.
        let (scoped, attr_size) = if abi >= 6 { (SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL, 24) } else { (0, 8) };
        let mut rules = Vec::new();
        let system = SYSTEM.iter().map(PathBuf::from).chain(super::program_dirs(program)).chain(std::iter::once(program.to_owned()));
        for path in system {
            if let Some(fd) = open_path(&path) {
                rules.push((fd, if path.is_dir() { EXECUTE | READ_FILE | READ_DIR } else { EXECUTE | READ_FILE }));
            }
        }
        for dev in ["/dev/null", "/dev/urandom"] {
            if let Some(fd) = open_path(Path::new(dev)) {
                rules.push((fd, READ_FILE));
            }
        }
        for read in reads {
            let fd = open_path(read).ok_or_else(io::Error::last_os_error)?;
            rules.push((fd, if read.is_dir() { READ_FILE | READ_DIR } else { READ_FILE }));
        }
        let (filter, own_pid_at) = seccomp_filter();
        let mut jail = Jail { rules, attr: RulesetAttr { handled_access_fs: handled, handled_access_net: 0, scoped }, attr_size, filter, own_pid_at };
        let mut command = Command::new(program);
        // A multi-call binary (BusyBox) goes by the name it was called.
        command.arg0(given);
        // SAFETY: enter makes raw system calls only, on what jail holds.
        unsafe { command.pre_exec(move || jail.enter()) };
        Ok(command)
    }

    fn open_path(path: &Path) -> Option<OwnedFd> {
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: a NUL-terminated path; the descriptor is owned from here.
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// What Landlock doesn't cover. Refused: sockets of every kind (so no
    /// network) and io_uring, which can make them without the system call;
    /// a file's permissions, owner, times and extended attributes, and
    /// truncating it (before Landlock ABI 3 nothing else stops that); new
    /// processes (threads are fine); and signals, limits and scheduling for
    /// any process but itself. Returns the filter and where in it the
    /// child's own process id goes.
    fn seccomp_filter() -> (Vec<libc::sock_filter>, Vec<usize>) {
        let op = |code, k, jt, jf| libc::sock_filter { code, jt, jf, k };
        let errno = |code: libc::c_int| RET_ERRNO | code as u32;
        let mut filter = vec![
            op(BPF_LD_W_ABS, 4, 0, 0), // seccomp_data.arch
            op(BPF_JEQ_K, AUDIT_ARCH, 1, 0),
            op(BPF_RET_K, RET_KILL_PROCESS, 0, 0),
            op(BPF_LD_W_ABS, 0, 0, 0), // seccomp_data.nr
        ];
        // x32 system calls are other numbers for the same calls.
        #[cfg(target_arch = "x86_64")]
        filter.extend([op(BPF_JGE_K, 0x4000_0000, 0, 1), op(BPF_RET_K, RET_KILL_PROCESS, 0, 0)]);
        #[cfg(not(target_arch = "x86_64"))]
        let _ = BPF_JGE_K;

        #[cfg_attr(not(target_arch = "x86_64"), allow(unused_mut))]
        let mut refused: Vec<(u32, libc::c_int)> = vec![
            (libc::SYS_socket as u32, libc::EACCES),
            (libc::SYS_io_uring_setup as u32, libc::ENOSYS),
            // glibc then makes threads with clone, which is checked below.
            (libc::SYS_clone3 as u32, libc::ENOSYS),
            (libc::SYS_fchmod as u32, libc::EPERM),
            (libc::SYS_fchmodat as u32, libc::EPERM),
            (SYS_FCHMODAT2, libc::EPERM),
            (libc::SYS_fchown as u32, libc::EPERM),
            (libc::SYS_fchownat as u32, libc::EPERM),
            (libc::SYS_utimensat as u32, libc::EPERM),
            (libc::SYS_setxattr as u32, libc::EPERM),
            (libc::SYS_lsetxattr as u32, libc::EPERM),
            (libc::SYS_fsetxattr as u32, libc::EPERM),
            (SYS_SETXATTRAT, libc::EPERM),
            (libc::SYS_removexattr as u32, libc::EPERM),
            (libc::SYS_lremovexattr as u32, libc::EPERM),
            (libc::SYS_fremovexattr as u32, libc::EPERM),
            (SYS_REMOVEXATTRAT, libc::EPERM),
            (libc::SYS_truncate as u32, libc::EPERM),
            (libc::SYS_ftruncate as u32, libc::EPERM),
            // A thread id can't be told apart from another process's.
            (libc::SYS_tkill as u32, libc::EPERM),
        ];
        #[cfg(target_arch = "x86_64")]
        refused.extend([
            (libc::SYS_chmod as u32, libc::EPERM),
            (libc::SYS_chown as u32, libc::EPERM),
            (libc::SYS_lchown as u32, libc::EPERM),
            (libc::SYS_utime as u32, libc::EPERM),
            (libc::SYS_utimes as u32, libc::EPERM),
            (libc::SYS_futimesat as u32, libc::EPERM),
            (libc::SYS_fork as u32, libc::EPERM),
            (libc::SYS_vfork as u32, libc::EPERM),
        ]);
        for (nr, code) in refused {
            filter.extend([op(BPF_JEQ_K, nr, 0, 1), op(BPF_RET_K, errno(code), 0, 0)]);
        }

        // Calls naming a process: allowed for itself only (0 means itself
        // where listed). Each block returns, so a call that isn't the
        // block's leaves the number loaded for the next.
        let mut own_pid_at = Vec::new();
        let mut only_self = |filter: &mut Vec<libc::sock_filter>, nr: u32, arg: u32, zero_is_self: bool| {
            let allowed: &[u32] = if zero_is_self { &[0, SELF] } else { &[SELF] };
            let m = allowed.len() as u8;
            filter.push(op(BPF_JEQ_K, nr, 0, m + 3));
            filter.push(op(BPF_LD_W_ABS, ARGS + 8 * arg, 0, 0));
            for (j, &value) in allowed.iter().enumerate() {
                if value == SELF {
                    own_pid_at.push(filter.len());
                }
                filter.push(op(BPF_JEQ_K, value, m - j as u8, 0));
            }
            filter.push(op(BPF_RET_K, errno(libc::EPERM), 0, 0));
            filter.push(op(BPF_RET_K, RET_ALLOW, 0, 0));
        };
        // Not 0 or negative for kill: its process group (the app's) or
        // every process.
        only_self(&mut filter, libc::SYS_kill as u32, 0, false);
        only_self(&mut filter, libc::SYS_tgkill as u32, 0, false);
        only_self(&mut filter, libc::SYS_rt_sigqueueinfo as u32, 0, false);
        only_self(&mut filter, libc::SYS_rt_tgsigqueueinfo as u32, 0, false);
        only_self(&mut filter, libc::SYS_pidfd_open as u32, 0, false);
        only_self(&mut filter, libc::SYS_prlimit64 as u32, 0, true);
        only_self(&mut filter, libc::SYS_sched_setaffinity as u32, 0, true);
        only_self(&mut filter, libc::SYS_sched_setscheduler as u32, 0, true);
        only_self(&mut filter, libc::SYS_sched_setparam as u32, 0, true);
        only_self(&mut filter, libc::SYS_sched_setattr as u32, 0, true);
        // Calls naming whose priority: only "this process" (`which`), and
        // 0 for "itself" (`who`).
        for (nr, this_process) in [(libc::SYS_setpriority as u32, 0 /* PRIO_PROCESS */), (libc::SYS_ioprio_set as u32, 1 /* IOPRIO_WHO_PROCESS */)] {
            filter.extend([
                op(BPF_JEQ_K, nr, 0, 6),
                op(BPF_LD_W_ABS, ARGS, 0, 0),
                op(BPF_JEQ_K, this_process, 0, 2),
                op(BPF_LD_W_ABS, ARGS + 8, 0, 0),
                op(BPF_JEQ_K, 0, 1, 0),
                op(BPF_RET_K, errno(libc::EPERM), 0, 0),
                op(BPF_RET_K, RET_ALLOW, 0, 0),
            ]);
        }
        // clone makes threads, not processes.
        const CLONE_THREAD: u32 = 0x0001_0000;
        filter.extend([
            op(BPF_JEQ_K, libc::SYS_clone as u32, 0, 4),
            op(BPF_LD_W_ABS, ARGS, 0, 0),
            op(BPF_JSET_K, CLONE_THREAD, 1, 0),
            op(BPF_RET_K, errno(libc::EPERM), 0, 0),
            op(BPF_RET_K, RET_ALLOW, 0, 0),
        ]);
        filter.push(op(BPF_RET_K, RET_ALLOW, 0, 0));
        (filter, own_pid_at)
    }

    impl Jail {
        fn enter(&mut self) -> io::Result<()> {
            let check = |result: libc::c_long| if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result) };
            super::prepare_child()?;
            // SAFETY: system calls on structs this holds and on descriptors.
            unsafe {
                let me = libc::getpid() as u32;
                for &at in &self.own_pid_at {
                    self.filter[at].k = me;
                }
                let zero: libc::c_ulong = 0;
                check(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1 as libc::c_ulong, zero, zero, zero) as libc::c_long)?;
                let ruleset = check(libc::syscall(libc::SYS_landlock_create_ruleset, &self.attr as *const RulesetAttr, self.attr_size, 0u32))? as libc::c_int;
                for (fd, access) in &self.rules {
                    let rule = PathBeneath { allowed_access: *access, parent_fd: fd.as_raw_fd() };
                    check(libc::syscall(libc::SYS_landlock_add_rule, ruleset, RULE_PATH_BENEATH, &rule as *const PathBeneath, 0u32))?;
                }
                check(libc::syscall(libc::SYS_landlock_restrict_self, ruleset, 0u32))?;
                libc::close(ruleset);
                let program = libc::sock_fprog { len: self.filter.len() as u16, filter: self.filter.as_ptr() as *mut libc::sock_filter };
                check(libc::prctl(libc::PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &program as *const libc::sock_fprog) as libc::c_long)?;
            }
            Ok(())
        }
    }
}

#[cfg(not(any(target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))))]
mod platform {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub fn command(_given: &Path, _program: &Path, _reads: &[PathBuf]) -> io::Result<Command> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "no sandbox on this system, so nothing from outside the app runs on received files"))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Stdio;

    fn found(candidates: &[&str]) -> Option<PathBuf> {
        candidates.iter().map(PathBuf::from).find(|path| path.exists())
    }

    #[test]
    fn it_reads_what_its_given_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let given = dir.path().join("given.txt");
        let other = dir.path().join("other.txt");
        std::fs::write(&given, "given").unwrap();
        std::fs::write(&other, "other").unwrap();
        let cat = |path: &Path| command(Path::new("/bin/cat"), &[&given]).unwrap().arg(path).stderr(Stdio::null()).output().unwrap();
        let read = cat(&given);
        assert!(read.status.success(), "{read:?}");
        assert_eq!(read.stdout, b"given");
        let refused = cat(&other);
        assert!(!refused.status.success() && refused.stdout.is_empty(), "{refused:?}");
        // Unconfined, the same read works: the sandbox refused it.
        assert!(Command::new("/bin/cat").arg(&other).output().unwrap().status.success());
    }

    #[test]
    fn it_writes_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let made = dir.path().join("made");
        let touch = found(&["/usr/bin/touch", "/bin/touch"]).unwrap();
        let status = command(&touch, &[dir.path()]).unwrap().arg(&made).stderr(Stdio::null()).status().unwrap();
        assert!(!status.success() && !made.exists());
    }

    #[test]
    fn it_opens_no_network_connection() {
        let Some(nc) = found(&["/usr/bin/nc", "/bin/nc"]) else {
            eprintln!("no nc; skipping");
            return;
        };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        // Unconfined, it connects: the sandbox is what stops it.
        let mut unconfined = Command::new(&nc).args(["-w", "1", "127.0.0.1", &port]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        listener.accept().unwrap();
        let _ = unconfined.wait();
        let status = command(&nc, &[]).unwrap().args(["-w", "2", "127.0.0.1", &port]).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
        assert!(!status.success());
        listener.set_nonblocking(true).unwrap();
        assert_eq!(listener.accept().map(|_| ()).unwrap_err().kind(), io::ErrorKind::WouldBlock, "nothing connected");
    }

    #[test]
    fn it_inherits_none_of_the_apps_open_files() {
        let Some(bash) = found(&["/bin/bash", "/usr/bin/bash"]) else {
            eprintln!("no bash; skipping");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("secret");
        std::fs::write(&secret, "secret\n").unwrap();
        let path = std::ffi::CString::new(secret.to_str().unwrap()).unwrap();
        // Opened as a library might, without close-on-exec.
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY) };
        assert!(fd > 2);
        let script = format!("read line <&{fd} && echo \"$line\"");
        let run = |mut command: Command| command.args(["-c", &script]).stderr(Stdio::null()).output().unwrap();
        let unconfined = run(Command::new(&bash));
        assert_eq!(unconfined.stdout, b"secret\n", "the descriptor is inherited without the sandbox");
        let confined = run(command(&bash, &[]).unwrap());
        unsafe { libc::close(fd) };
        assert!(!confined.status.success() && confined.stdout.is_empty(), "{confined:?}");
    }

    #[test]
    fn ffmpeg_decodes_a_video_confined() {
        let Some(ffmpeg) = found(&["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg", "/usr/bin/ffmpeg"]) else {
            eprintln!("no ffmpeg; skipping");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("clip.mp4");
        let made = Command::new(&ffmpeg)
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc=size=64x48:rate=10", "-t", "1", "-pix_fmt", "yuv420p"])
            .arg(&clip)
            .status()
            .unwrap();
        assert!(made.success());
        let out = command(&ffmpeg, &[&clip])
            .unwrap()
            .args(["-v", "error", "-i"])
            .arg(&clip)
            .args(["-frames:v", "1", "-c:v", "png", "-f", "image2pipe", "-"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stdout.starts_with(b"\x89PNG"));
    }

    #[test]
    fn libraries_come_from_the_program_and_never_from_root() {
        assert_eq!(program_dirs(Path::new("/opt/homebrew/Cellar/ffmpeg/9.0/bin/ffmpeg")), [PathBuf::from("/opt/homebrew/Cellar")]);
        assert!(program_dirs(Path::new("/ffmpeg")).is_empty());
        assert!(program_dirs(Path::new("/Users/someone/Downloads/ffmpeg")).is_empty(), "not the user's downloads");
        assert_eq!(program_dirs(Path::new("/bin/cat"))[0], PathBuf::from("/bin"));
    }

    #[test]
    fn it_changes_no_files_permissions_or_length() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "kept").unwrap();
        let mode = || std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&file).unwrap().permissions());
        let before = mode();
        let chmod = found(&["/bin/chmod", "/usr/bin/chmod"]).unwrap();
        let status = command(&chmod, &[&file]).unwrap().arg("000").arg(&file).stderr(Stdio::null()).status().unwrap();
        assert!(!status.success());
        assert_eq!(mode(), before);
        if let Some(truncate) = found(&["/usr/bin/truncate", "/bin/truncate"]) {
            let status = command(&truncate, &[&file]).unwrap().args(["-s", "0"]).arg(&file).stderr(Stdio::null()).status().unwrap();
            assert!(!status.success());
        }
        assert_eq!(std::fs::read(&file).unwrap(), b"kept");
    }

    #[test]
    fn it_signals_no_other_process() {
        let Some(kill) = found(&["/bin/kill", "/usr/bin/kill"]) else {
            eprintln!("no kill; skipping");
            return;
        };
        let me = std::process::id().to_string();
        // Signal 0 only asks whether it could.
        assert!(Command::new(&kill).args(["-0", &me]).status().unwrap().success(), "unconfined, it could");
        let status = command(&kill, &[]).unwrap().args(["-0", &me]).stderr(Stdio::null()).status().unwrap();
        assert!(!status.success());
    }

    #[test]
    fn it_starts_no_other_process() {
        let Some(bash) = found(&["/bin/bash", "/usr/bin/bash"]) else {
            eprintln!("no bash; skipping");
            return;
        };
        // Command substitution forks.
        let script = "x=$(echo forked); echo \"$x\"";
        assert_eq!(Command::new(&bash).args(["-c", script]).output().unwrap().stdout, b"forked\n");
        let confined = command(&bash, &[]).unwrap().args(["-c", script]).stderr(Stdio::null()).output().unwrap();
        assert_ne!(confined.stdout, b"forked\n");
    }
}
