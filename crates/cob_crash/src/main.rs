//! cob_crash -- the Cob crash reporter.
//!
//! cob / cob_interp never writes a dump or touches the network itself. When it
//! crashes, a tiny hook launches this program and waits; this program (a healthy
//! process) writes the .dmp about the crashed one and uploads it.
//!
//!   cob_crash --report --pid N [--kind signal|exception|panic] [--tid N]
//!             [--signal N] [--code N] [--addr N]   (Unix: from the signal)
//!             [--exc ADDR]                          (Windows: EXCEPTION_POINTERS)
//!             [--ctx-fd N] [--note-stdin]
//!   cob_crash --upload-pending
//!   cob_crash --version | --help
//!
//! Settings: COB_CRASH_REPORTS=off|ask|on  COB_CRASH_URL  COB_CRASH_DIR

mod config;
mod meta;
mod minidump;
mod upload;
#[cfg(unix)]
mod unix_dump;
#[cfg(windows)]
mod win_dump;

use config::{ensure_dir, url_is_allowed, Config, Policy, ENV_POLICY};
use meta::Meta;
use std::io::{Read, Write};

fn say(msg: &str) {
    let _ = writeln!(std::io::stderr(), "[cob_crash] {}", msg);
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn parse_num(s: &str) -> Option<u64> {
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => s.parse::<u64>().ok().or_else(|| s.parse::<i64>().ok().map(|v| v as u64)),
    }
}

fn usage() {
    say("usage: cob_crash --report --pid N [options]   (started by cob; not meant to be run by hand)");
    say("       cob_crash --upload-pending              send reports that could not be sent earlier");
    say("       settings: COB_CRASH_REPORTS=off|ask|on  COB_CRASH_URL=<url>  COB_CRASH_DIR=<dir>");
}

#[derive(Default)]
struct Args {
    report: bool,
    upload_pending: bool,
    pid: Option<u32>,
    tid: Option<u32>,
    kind: Option<String>,
    signal: Option<i64>,
    code: Option<i64>,
    addr: Option<u64>,
    exc: Option<u64>,
    ctx_fd: Option<i32>,
    note_stdin: bool,
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut i = 0;
    let val = |i: &mut usize| -> Result<String, String> {
        *i += 1;
        argv.get(*i).cloned().ok_or_else(|| format!("{} needs a value", argv[*i - 1]))
    };
    while i < argv.len() {
        match argv[i].as_str() {
            "--report" => a.report = true,
            "--upload-pending" => a.upload_pending = true,
            "--note-stdin" => a.note_stdin = true,
            "--pid" => a.pid = parse_num(&val(&mut i)?).map(|v| v as u32),
            "--tid" => a.tid = parse_num(&val(&mut i)?).map(|v| v as u32),
            "--kind" => a.kind = Some(val(&mut i)?),
            "--signal" => a.signal = parse_num(&val(&mut i)?).map(|v| v as i64),
            "--code" => a.code = parse_num(&val(&mut i)?).map(|v| v as i64),
            "--addr" => a.addr = parse_num(&val(&mut i)?),
            "--exc" => a.exc = parse_num(&val(&mut i)?),
            "--ctx-fd" => a.ctx_fd = parse_num(&val(&mut i)?).map(|v| v as i32),
            other => return Err(format!("unrecognized argument '{}'", other)),
        }
        i += 1;
    }
    Ok(a)
}

/// Asks on the controlling terminal (not stdin: in the panic path stdin is a
/// pipe). `None` when there is no terminal to ask on.
fn ask_user(question: &str) -> Option<bool> {
    let (mut tty_in, mut tty_out) = open_tty()?;
    let _ = write!(tty_out, "{} [y/N] ", question);
    let _ = tty_out.flush();
    let mut line = String::new();
    let mut byte = [0u8; 1];
    while tty_in.read(&mut byte).ok()? == 1 {
        if byte[0] == b'\n' {
            break;
        }
        if line.len() < 16 {
            line.push(byte[0] as char);
        }
    }
    let a = line.trim().to_ascii_lowercase();
    Some(a == "y" || a == "yes")
}

#[cfg(unix)]
fn open_tty() -> Option<(std::fs::File, std::fs::File)> {
    let r = std::fs::OpenOptions::new().read(true).open("/dev/tty").ok()?;
    let w = std::fs::OpenOptions::new().write(true).open("/dev/tty").ok()?;
    Some((r, w))
}

#[cfg(windows)]
fn open_tty() -> Option<(std::fs::File, std::fs::File)> {
    let r = std::fs::OpenOptions::new().read(true).write(true).open("CONIN$").ok()?;
    let w = std::fs::OpenOptions::new().read(true).write(true).open("CONOUT$").ok()?;
    Some((r, w))
}

fn contents_description() -> &'static str {
    if cfg!(windows) {
        "It holds the crash location, the loaded modules, the command line and each thread's stack (no heap)"
    } else {
        "It holds the crash location, the loaded modules and the command line (no program memory)"
    }
}

fn confirm_send(cfg: &Config, what: &str) -> Option<bool> {
    ask_user(&format!(
        "{} {}. Send it to {}?",
        what,
        contents_description(),
        cfg.url
    ))
}

/// Writes the dump + sidecar for the crashed process described by `a`.
fn make_dump(cfg: &Config, a: &Args, meta: &mut Meta) -> Result<std::path::PathBuf, String> {
    let dump = cfg.dir.join(format!("{}.dmp", meta.id));
    let pid = a.pid.ok_or("--pid is required")?;

    #[cfg(unix)]
    {
        let mut context = Vec::new();
        if let Some(fd) = a.ctx_fd {
            use std::os::unix::io::FromRawFd;
            // SAFETY: the hook opened this descriptor for us and nobody else owns it.
            let f = unsafe { std::fs::File::from_raw_fd(fd) };
            let _ = f.take(1 << 20).read_to_end(&mut context);
        }
        let mut note = String::new();
        if a.note_stdin {
            let mut raw = Vec::new();
            let _ = std::io::stdin().take(64 << 10).read_to_end(&mut raw);
            note = String::from_utf8_lossy(&raw).into_owned();
        }
        meta.note = note.lines().next().unwrap_or("").chars().take(300).collect();
        let req = unix_dump::Request { pid, tid: a.tid, signal: a.signal, code: a.code, fault_addr: a.addr, context, note };
        unix_dump::write_dump(&dump, &req, meta).map_err(|e| format!("could not write the dump: {}", e))?;
    }
    #[cfg(windows)]
    {
        if a.note_stdin {
            let mut raw = Vec::new();
            let _ = std::io::stdin().take(64 << 10).read_to_end(&mut raw);
            let note = String::from_utf8_lossy(&raw).into_owned();
            meta.note = note.lines().next().unwrap_or("").chars().take(300).collect();
            // keep the full text (message + backtrace) next to the dump
            let _ = std::fs::write(dump.with_extension("txt"), note);
        }
        let req = win_dump::Request { pid, tid: a.tid, exception_ptr: a.exc };
        win_dump::write_dump(&dump, &req).map_err(|e| format!("could not write the dump: {}", e))?;
    }
    meta.save(&upload::meta_path_for(&dump)).map_err(|e| format!("could not write the sidecar: {}", e))?;
    Ok(dump)
}

fn report(a: Args) -> i32 {
    let cfg = Config::from_env();
    if cfg.policy == Policy::Off {
        return 0;
    }
    let Some(pid) = a.pid else {
        say("--report needs --pid");
        return 1;
    };
    if let Err(e) = ensure_dir(&cfg.dir) {
        say(&format!("cannot use the crash directory {}: {}", cfg.dir.display(), e));
        return 1;
    }
    let now = now_secs();
    upload::prune(&cfg.dir, now);

    let kind = a.kind.clone().unwrap_or_else(|| if cfg!(windows) { "exception".into() } else { "signal".into() });
    let mut meta = Meta {
        id: format!("cob-{:x}-{}", now, pid),
        kind,
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        pid,
        time: now,
        signal: a.signal,
        code: a.code,
        fault_addr: a.addr,
        note: String::new(),
        attempts: 0,
    };
    let dump = match make_dump(&cfg, &a, &mut meta) {
        Ok(d) => d,
        Err(e) => {
            say(&e);
            return 1;
        }
    };
    say(&format!("cob crashed; crash report saved to {}", dump.display()));

    let send_now = match cfg.policy {
        Policy::On => true,
        Policy::Ask => match confirm_send(&cfg, "The crash report") {
            Some(true) => true,
            Some(false) => {
                upload::forget(&dump);
                say("report discarded, nothing was sent");
                return 0;
            }
            None => {
                say(&format!("not sent (no terminal to ask on). Send it with COB_CRASH_REPORTS=on cob_crash --upload-pending, or set COB_CRASH_REPORTS=on"));
                false
            }
        },
        Policy::Off => false,
    };
    if !send_now {
        return 0;
    }
    if !url_is_allowed(&cfg.url) {
        say(&format!("not sent: {} is not an https URL", cfg.url));
        return 0;
    }
    match upload::try_send(&cfg, &dump, &mut meta) {
        Ok(()) => say(&format!("report {} sent, thank you", meta.id)),
        Err(e) => say(&format!("could not send the report ({}); it is kept and will be retried", e)),
    }
    if cfg.policy == Policy::On {
        send_others(&cfg, &meta.id, 3);
    }
    0
}

/// Retries older reports (never the one just handled), at most `limit` of them.
fn send_others(cfg: &Config, skip_id: &str, limit: usize) {
    let mut n = 0;
    for (p, mut m) in upload::list_pending(&cfg.dir) {
        if m.id == skip_id || n >= limit {
            continue;
        }
        n += 1;
        match upload::try_send(cfg, &p, &mut m) {
            Ok(()) => say(&format!("earlier report {} sent", m.id)),
            Err(e) => say(&format!("earlier report {} not sent ({})", m.id, e)),
        }
    }
}

fn upload_pending() -> i32 {
    let cfg = Config::from_env();
    if cfg.policy == Policy::Off {
        say(&format!("crash reporting is off ({}=off)", ENV_POLICY));
        return 0;
    }
    upload::prune(&cfg.dir, now_secs());
    let pending = upload::list_pending(&cfg.dir);
    if pending.is_empty() {
        say("no pending crash reports");
        return 0;
    }
    if cfg.policy == Policy::Ask {
        let what = format!("{} saved crash report(s).", pending.len());
        match confirm_send(&cfg, &what) {
            Some(true) => {}
            Some(false) => {
                for (p, _) in &pending {
                    upload::forget(p);
                }
                say("reports discarded, nothing was sent");
                return 0;
            }
            None => {
                say(&format!("{} pending; no terminal to ask on. Set {}=on to send them.", pending.len(), ENV_POLICY));
                return 0;
            }
        }
    }
    let mut failed = 0;
    for (p, mut m) in pending {
        match upload::try_send(&cfg, &p, &mut m) {
            Ok(()) => say(&format!("report {} sent", m.id)),
            Err(e) => {
                failed += 1;
                say(&format!("report {} not sent ({})", m.id, e));
            }
        }
    }
    if failed == 0 { 0 } else { 1 }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.iter().any(|a| a == "--version") {
        println!("cob_crash {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if argv.is_empty() || argv.iter().any(|a| a == "--help" || a == "-h") {
        usage();
        std::process::exit(if argv.is_empty() { 1 } else { 0 });
    }
    let args = match parse_args(&argv) {
        Ok(a) => a,
        Err(e) => {
            say(&e);
            usage();
            std::process::exit(1);
        }
    };
    let code = if args.report {
        report(args)
    } else if args.upload_pending {
        upload_pending()
    } else {
        usage();
        1
    };
    std::process::exit(code);
}
