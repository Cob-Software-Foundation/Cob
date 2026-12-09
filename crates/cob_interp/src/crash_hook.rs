//! The crash hook: the only crash-reporting code inside the interpreter.
//!
//! It does NOT write a dump and does NOT touch the network. If the program dies
//! from a signal (Unix), an unhandled exception (Windows) or a Rust panic, it
//! launches the separate `cob_crash` program that sits next to this executable,
//! waits for it (with a hard time limit) and then lets the process die exactly
//! as it would have without the hook (same signal / same exit code).
//!
//! It installs nothing when COB_CRASH_REPORTS=off, or when there is no
//! `cob_crash` next to the executable (the embeddable package, for one), so the
//! interpreter then behaves exactly as before. `cob_crash` is looked up ONLY
//! beside the real executable, never on PATH.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const REPORTER: &str = if cfg!(windows) { "cob_crash.exe" } else { "cob_crash" };
const ENV_POLICY: &str = "COB_CRASH_REPORTS";
const ENV_TIMEOUT: &str = "COB_CRASH_TIMEOUT";
const DEFAULT_TIMEOUT_SECS: u32 = 90;

static PANIC_REPORTED: AtomicBool = AtomicBool::new(false);

fn disabled_by_env() -> bool {
    match std::env::var(ENV_POLICY) {
        Ok(v) => matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0" | "false" | "no" | "never"),
        Err(_) => false,
    }
}

/// Seconds the crashed process waits for the reporter (dump + question + upload).
fn timeout_secs() -> u32 {
    std::env::var(ENV_TIMEOUT)
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .map(|v| v.clamp(5, 600))
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
}

fn find_reporter() -> Option<PathBuf> {
    let exe = cob_core::consts::exe_path()?;
    let p = exe.parent()?.join(REPORTER);
    p.is_file().then_some(p)
}

/// Call once, early, on the thread that runs the program.
pub fn install() {
    if disabled_by_env() {
        return;
    }
    let Some(reporter) = find_reporter() else { return };
    let timeout = timeout_secs();
    sys::install(&reporter, timeout);
    install_panic_hook(reporter, timeout);
}

// ---- Rust panics (all platforms) ---------------------------------------------

fn install_panic_hook(reporter: PathBuf, timeout: u32) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        prev(info); // the usual message first
        if PANIC_REPORTED.swap(true, Ordering::SeqCst) {
            return;
        }
        let place = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let first = format!("panic at {}: {}", place, payload.lines().next().unwrap_or(""));
        let note = format!("{}\n\n{}", first, std::backtrace::Backtrace::force_capture());
        run_reporter_for_panic(&reporter, timeout, &note);
    }));
}

fn run_reporter_for_panic(reporter: &Path, timeout: u32, note: &str) {
    let spawned = Command::new(reporter)
        .args(["--report", "--kind", "panic", "--note-stdin", "--pid"])
        .arg(std::process::id().to_string())
        .stdin(Stdio::piped())
        .spawn();
    let Ok(mut child) = spawned else { return };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(note.as_bytes());
    } // dropped here: the reporter sees end-of-input
    let deadline = Instant::now() + Duration::from_secs(timeout as u64);
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

// ---- Unix: fatal signals --------------------------------------------------------

#[cfg(unix)]
mod sys {
    use libc::{c_char, c_int, c_void, sigaction, siginfo_t};
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};

    const SIGNALS: [c_int; 5] = [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGABRT];

    static PATH: AtomicPtr<c_char> = AtomicPtr::new(ptr::null_mut());
    static TIMEOUT: AtomicU32 = AtomicU32::new(0);
    static IN_HANDLER: AtomicBool = AtomicBool::new(false);
    const UNINIT: MaybeUninit<sigaction> = MaybeUninit::uninit();
    // Written once by install(), before any handler can run; read-only afterwards.
    static mut PREVIOUS: [MaybeUninit<sigaction>; 5] = [UNINIT; 5];

    pub fn install(reporter: &Path, timeout: u32) {
        let Ok(path) = CString::new(reporter.as_os_str().as_bytes()) else { return };
        PATH.store(path.into_raw(), Ordering::SeqCst); // leaked on purpose: the handler needs it forever
        TIMEOUT.store(timeout, Ordering::SeqCst);
        unsafe {
            ensure_alt_stack();
            for (i, &sig) in SIGNALS.iter().enumerate() {
                let mut act: sigaction = std::mem::zeroed();
                act.sa_sigaction = on_signal as usize;
                act.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
                libc::sigemptyset(&mut act.sa_mask);
                let slot = ptr::addr_of_mut!(PREVIOUS) as *mut MaybeUninit<sigaction>;
                libc::sigaction(sig, &act, (*slot.add(i)).as_mut_ptr());
            }
        }
    }

    /// A stack overflow leaves no stack to run a handler on. Rust's runtime gives
    /// its threads an alternate stack; add one only if this thread has none.
    unsafe fn ensure_alt_stack() {
        let mut cur: libc::stack_t = std::mem::zeroed();
        if libc::sigaltstack(ptr::null(), &mut cur) == 0 && (cur.ss_flags & libc::SS_DISABLE) == 0 && !cur.ss_sp.is_null() {
            return;
        }
        const SIZE: usize = 64 * 1024;
        let mem = Box::leak(vec![0u8; SIZE].into_boxed_slice());
        let st = libc::stack_t { ss_sp: mem.as_mut_ptr() as *mut c_void, ss_flags: 0, ss_size: SIZE };
        libc::sigaltstack(&st, ptr::null_mut());
    }

    /// Decimal text of `v` into `buf`, NUL-terminated. No allocation (signal-safe).
    fn fmt_i64(v: i64, buf: &mut [u8; 24]) {
        let mut tmp = [0u8; 24];
        let mut n = 0;
        let neg = v < 0;
        let mut u = v.unsigned_abs();
        if u == 0 {
            tmp[0] = b'0';
            n = 1;
        }
        while u > 0 {
            tmp[n] = b'0' + (u % 10) as u8;
            u /= 10;
            n += 1;
        }
        let mut o = 0;
        if neg {
            buf[0] = b'-';
            o = 1;
        }
        while n > 0 {
            n -= 1;
            buf[o] = tmp[n];
            o += 1;
        }
        buf[o] = 0;
    }

    fn fmt_u64(v: u64, buf: &mut [u8; 24]) {
        // addresses above i64::MAX are rare but legal; split to stay in 24 bytes
        let mut tmp = [0u8; 24];
        let mut n = 0;
        let mut u = v;
        if u == 0 {
            tmp[0] = b'0';
            n = 1;
        }
        while u > 0 {
            tmp[n] = b'0' + (u % 10) as u8;
            u /= 10;
            n += 1;
        }
        let mut o = 0;
        while n > 0 {
            n -= 1;
            buf[o] = tmp[n];
            o += 1;
        }
        buf[o] = 0;
    }

    #[cfg(target_os = "linux")]
    unsafe fn thread_id() -> i64 {
        libc::syscall(libc::SYS_gettid) as i64
    }
    #[cfg(not(target_os = "linux"))]
    unsafe fn thread_id() -> i64 {
        0
    }

    #[cfg(target_os = "linux")]
    unsafe fn fault_addr(info: *mut siginfo_t) -> u64 {
        (*info).si_addr() as usize as u64
    }
    #[cfg(not(target_os = "linux"))]
    unsafe fn fault_addr(info: *mut siginfo_t) -> u64 {
        (*info).si_addr as usize as u64
    }

    /// Everything here must be async-signal-safe: no allocation, no locks.
    unsafe fn report(sig: c_int, info: *mut siginfo_t, ctx: *mut c_void) {
        let path = PATH.load(Ordering::SeqCst);
        if path.is_null() {
            return;
        }
        // Watchdog: SIGALRM's default action ends the process, so even a reporter
        // (or a fork() stuck on a lock the crash left behind) can never hang Cob.
        libc::alarm(TIMEOUT.load(Ordering::SeqCst));

        let mut fds = [-1 as c_int; 2];
        let have_pipe = libc::pipe(fds.as_mut_ptr()) == 0 && !ctx.is_null();
        if have_pipe {
            libc::fcntl(fds[1], libc::F_SETFD, libc::FD_CLOEXEC); // only the read end survives exec
        }

        let (mut b_pid, mut b_tid, mut b_sig, mut b_code, mut b_addr, mut b_fd) = ([0u8; 24], [0u8; 24], [0u8; 24], [0u8; 24], [0u8; 24], [0u8; 24]);
        fmt_i64(libc::getpid() as i64, &mut b_pid);
        let tid = thread_id();
        fmt_i64(tid, &mut b_tid);
        fmt_i64(sig as i64, &mut b_sig);
        fmt_i64((*info).si_code as i64, &mut b_code);
        fmt_u64(fault_addr(info), &mut b_addr);
        fmt_i64(fds[0] as i64, &mut b_fd);

        let mut argv: [*const c_char; 20] = [ptr::null(); 20];
        let mut n = 0;
        let mut push = |s: *const u8| {
            argv[n] = s as *const c_char;
            n += 1;
        };
        push(b"cob_crash\0".as_ptr());
        push(b"--report\0".as_ptr());
        push(b"--kind\0".as_ptr());
        push(b"signal\0".as_ptr());
        push(b"--pid\0".as_ptr());
        push(b_pid.as_ptr());
        if tid > 0 {
            push(b"--tid\0".as_ptr());
            push(b_tid.as_ptr());
        }
        push(b"--signal\0".as_ptr());
        push(b_sig.as_ptr());
        push(b"--code\0".as_ptr());
        push(b_code.as_ptr());
        push(b"--addr\0".as_ptr());
        push(b_addr.as_ptr());
        if have_pipe {
            push(b"--ctx-fd\0".as_ptr());
            push(b_fd.as_ptr());
        }

        let child = libc::fork();
        if child == 0 {
            libc::execv(path, argv.as_ptr());
            libc::_exit(127);
        }
        if have_pipe {
            if child > 0 {
                libc::write(fds[1], ctx as *const c_void, std::mem::size_of::<libc::ucontext_t>());
            }
            libc::close(fds[1]);
            libc::close(fds[0]);
        }
        if child > 0 {
            let mut status: c_int = 0;
            loop {
                let r = libc::waitpid(child, &mut status, 0);
                if r == child {
                    break;
                }
                if r < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                    break;
                }
            }
        }
        libc::alarm(0);
    }

    unsafe fn die_as_before(sig: c_int) {
        let mut dfl: sigaction = std::mem::zeroed();
        dfl.sa_sigaction = libc::SIG_DFL;
        libc::sigemptyset(&mut dfl.sa_mask);
        libc::sigaction(sig, &dfl, ptr::null_mut());
        libc::raise(sig);
    }

    extern "C" fn on_signal(sig: c_int, info: *mut siginfo_t, ctx: *mut c_void) {
        unsafe {
            if IN_HANDLER.swap(true, Ordering::SeqCst) {
                die_as_before(sig); // a second fault while reporting: just die
                return;
            }
            report(sig, info, ctx);

            // Hand over to whoever was installed before us (Rust's own stack-overflow
            // handler, a native library's handler); if nobody was, die as before.
            let idx = SIGNALS.iter().position(|&s| s == sig).unwrap_or(0);
            let slot = ptr::addr_of!(PREVIOUS) as *const MaybeUninit<sigaction>;
            let prev = (*slot.add(idx)).assume_init_ref();
            let h = prev.sa_sigaction;
            if h != libc::SIG_DFL && h != libc::SIG_IGN {
                if prev.sa_flags & libc::SA_SIGINFO != 0 {
                    let f: extern "C" fn(c_int, *mut siginfo_t, *mut c_void) = std::mem::transmute(h);
                    f(sig, info, ctx);
                } else {
                    let f: extern "C" fn(c_int) = std::mem::transmute(h);
                    f(sig);
                }
            }
            die_as_before(sig);
        }
    }
}

// ---- Windows: unhandled exceptions ----------------------------------------------

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

    type Filter = Option<unsafe extern "system" fn(*mut c_void) -> i32>;

    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        reserved: *mut u16,
        desktop: *mut u16,
        title: *mut u16,
        x: u32,
        y: u32,
        x_size: u32,
        y_size: u32,
        x_count_chars: u32,
        y_count_chars: u32,
        fill_attribute: u32,
        flags: u32,
        show_window: u16,
        cb_reserved2: u16,
        reserved2: *mut u8,
        std_input: *mut c_void,
        std_output: *mut c_void,
        std_error: *mut c_void,
    }

    #[repr(C)]
    struct ProcessInformation {
        process: *mut c_void,
        thread: *mut c_void,
        process_id: u32,
        thread_id: u32,
    }

    extern "system" {
        fn SetUnhandledExceptionFilter(f: Filter) -> Filter;
        fn GetCurrentProcessId() -> u32;
        fn GetCurrentThreadId() -> u32;
        fn CreateProcessW(
            app: *const u16,
            cmd: *mut u16,
            pa: *mut c_void,
            ta: *mut c_void,
            inherit: i32,
            flags: u32,
            env: *mut c_void,
            cwd: *const u16,
            si: *mut StartupInfoW,
            pi: *mut ProcessInformation,
        ) -> i32;
        fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32;
        fn TerminateProcess(h: *mut c_void, code: u32) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }

    const WAIT_TIMEOUT: u32 = 0x102;
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

    static IN_FILTER: AtomicBool = AtomicBool::new(false);
    static TIMEOUT: AtomicU32 = AtomicU32::new(0);
    static PREVIOUS: AtomicUsize = AtomicUsize::new(0);
    static mut REPORTER: Vec<u16> = Vec::new(); // set once in install(), read-only afterwards

    pub fn install(reporter: &Path, timeout: u32) {
        use std::os::windows::ffi::OsStrExt;
        TIMEOUT.store(timeout, Ordering::SeqCst);
        let wide: Vec<u16> = reporter.as_os_str().encode_wide().collect();
        unsafe {
            REPORTER = wide;
            let prev = SetUnhandledExceptionFilter(Some(filter));
            PREVIOUS.store(prev.map_or(0, |f| f as usize), Ordering::SeqCst);
        }
    }

    unsafe extern "system" fn filter(exception_pointers: *mut c_void) -> i32 {
        if !IN_FILTER.swap(true, Ordering::SeqCst) {
            launch(exception_pointers);
        }
        let prev = PREVIOUS.load(Ordering::SeqCst);
        if prev != 0 {
            let f: unsafe extern "system" fn(*mut c_void) -> i32 = std::mem::transmute(prev);
            return f(exception_pointers);
        }
        EXCEPTION_CONTINUE_SEARCH // the system then ends the process as it always did
    }

    unsafe fn launch(exception_pointers: *mut c_void) {
        let reporter = &*std::ptr::addr_of!(REPORTER);
        if reporter.is_empty() {
            return;
        }
        let cmd_text = format!(
            "--report --kind exception --pid {} --tid {} --exc 0x{:x}",
            GetCurrentProcessId(),
            GetCurrentThreadId(),
            exception_pointers as usize
        );
        let mut cmd: Vec<u16> = Vec::with_capacity(reporter.len() + cmd_text.len() + 4);
        cmd.push(b'"' as u16);
        cmd.extend_from_slice(reporter);
        cmd.push(b'"' as u16);
        cmd.push(b' ' as u16);
        cmd.extend(cmd_text.encode_utf16());
        cmd.push(0);
        let mut app: Vec<u16> = reporter.clone();
        app.push(0);

        let mut si: StartupInfoW = std::mem::zeroed();
        si.cb = std::mem::size_of::<StartupInfoW>() as u32;
        let mut pi: ProcessInformation = std::mem::zeroed();
        let ok = CreateProcessW(
            app.as_ptr(),
            cmd.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null(),
            &mut si,
            &mut pi,
        );
        if ok == 0 {
            return;
        }
        let ms = TIMEOUT.load(Ordering::SeqCst).saturating_mul(1000);
        if WaitForSingleObject(pi.process, ms) == WAIT_TIMEOUT {
            TerminateProcess(pi.process, 1);
        }
        CloseHandle(pi.process);
        CloseHandle(pi.thread);
    }
}

#[cfg(not(any(unix, windows)))]
mod sys {
    pub fn install(_reporter: &std::path::Path, _timeout: u32) {}
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn panic_path_launches_the_reporter_with_the_note_on_stdin() {
        let dir = std::env::temp_dir().join(format!("cob-hook-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("cob_crash");
        let log = dir.join("log");
        std::fs::write(&fake, format!("#!/bin/sh\necho \"$@\" > '{0}'\ncat >> '{0}'\n", log.display())).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

        run_reporter_for_panic(&fake, 10, "panic at x.rs:1: boom\n\nbacktrace");

        let got = std::fs::read_to_string(&log).unwrap();
        assert!(got.contains("--report --kind panic --note-stdin --pid"), "args: {}", got);
        assert!(got.contains(&std::process::id().to_string()));
        assert!(got.contains("panic at x.rs:1: boom"), "stdin: {}", got);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_hung_reporter_is_killed_at_the_timeout() {
        let dir = std::env::temp_dir().join(format!("cob-hook-hang-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("cob_crash");
        std::fs::write(&fake, "#!/bin/sh\nsleep 60\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let t = Instant::now();
        run_reporter_for_panic(&fake, 1, "x");
        assert!(t.elapsed() < Duration::from_secs(10), "did not give up");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
