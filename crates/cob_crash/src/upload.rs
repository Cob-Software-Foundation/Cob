//! Sending a dump, and the bookkeeping for dumps that could not be sent.
//!
//! The wire format, for whoever implements the API (documented in
//! docs/CRASH-REPORTING.md as well):
//!
//!   POST <COB_CRASH_URL>            (default https://api.pixel-pulse.dev/v1/crashs)
//!   Content-Type: multipart/form-data
//!   User-Agent: cob_crash/<version>
//!   parts:  dump      the .dmp file (application/octet-stream)
//!           product   "cob"
//!           version   Cob version, e.g. "1.0.0"
//!           os, arch  e.g. "linux", "x86_64"
//!           kind      "signal" | "exception" | "panic"
//!           crash_id  the dump's id, e.g. "cob-67f3a1c2-4242"
//!           note      panic message (first line), may be empty
//!   Any 2xx response means "stored"; anything else is retried later.
//!
//! The upload goes through curl (Unix; curl.exe on Windows) or PowerShell, like
//! farmer's downloads, so the toolchain stays free of an HTTP/TLS library.

use crate::config::{url_is_allowed, Config};
use crate::meta::Meta;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const USER_AGENT: &str = concat!("cob_crash/", env!("CARGO_PKG_VERSION"));
pub const MAX_DUMP_BYTES: u64 = 64 << 20;
pub const MAX_ATTEMPTS: u32 = 5;
pub const MAX_AGE_SECS: u64 = 14 * 24 * 3600;
pub const MAX_KEPT: usize = 10;
const HTTP_TIMEOUT_SECS: &str = "30";

fn note_field(meta: &Meta) -> String {
    meta.note.chars().take(300).collect()
}

/// Sends one dump. `Ok(())` only for an HTTP 2xx answer.
pub fn send(cfg: &Config, dump: &Path, meta: &Meta) -> Result<(), String> {
    if !url_is_allowed(&cfg.url) {
        return Err(format!("refusing to send over an insecure URL ({})", cfg.url));
    }
    let dir = dump.parent().ok_or("dump has no directory")?;
    let name = dump.file_name().and_then(|n| n.to_str()).ok_or("bad dump name")?;
    if name.contains([';', ',', '"', '\'']) {
        return Err("unsafe dump file name".into());
    }

    #[cfg(windows)]
    {
        let curl = std::env::var_os("SystemRoot")
            .map(|r| PathBuf::from(r).join("System32").join("curl.exe"))
            .filter(|p| p.is_file());
        return match curl {
            Some(c) => send_curl(&c, cfg, dir, name, meta),
            None => send_powershell(cfg, dump, name, meta),
        };
    }
    #[cfg(not(windows))]
    {
        let curl = if Path::new("/usr/bin/curl").is_file() { PathBuf::from("/usr/bin/curl") } else { PathBuf::from("curl") };
        send_curl(&curl, cfg, dir, name, meta)
    }
}

fn send_curl(curl: &Path, cfg: &Config, dir: &Path, name: &str, meta: &Meta) -> Result<(), String> {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut c = Command::new(curl);
    c.current_dir(dir) // the file is named relative to its own directory: no ';' / ',' in a path to trip curl's -F
        .args(["-sS", "--max-time", HTTP_TIMEOUT_SECS, "--connect-timeout", "10", "-A", USER_AGENT])
        .args(["-o", null, "-w", "%{http_code}"])
        .args(["--form-string", "product=cob"])
        .args(["--form-string", &format!("version={}", meta.version)])
        .args(["--form-string", &format!("os={}", meta.os)])
        .args(["--form-string", &format!("arch={}", meta.arch)])
        .args(["--form-string", &format!("kind={}", meta.kind)])
        .args(["--form-string", &format!("crash_id={}", meta.id)])
        .args(["--form-string", &format!("note={}", note_field(meta))])
        .args(["-F", &format!("dump=@{};type=application/octet-stream", name)])
        .arg("--")
        .arg(&cfg.url)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped());
    let out = c.output().map_err(|e| format!("could not run curl: {}", e))?;
    let code = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() && code.len() == 3 && code.starts_with('2') {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if code.is_empty() || code == "000" {
        Err(if why.is_empty() { "no answer from the server".into() } else { why })
    } else {
        Err(format!("the server answered HTTP {}", code))
    }
}

/// Windows without curl.exe (before 10 build 1803): .NET's HttpClient through
/// PowerShell. Every value travels in the environment, never in the script text.
#[cfg(windows)]
fn send_powershell(cfg: &Config, dump: &Path, name: &str, meta: &Meta) -> Result<(), String> {
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Net.Http
$c = New-Object System.Net.Http.HttpClient
$c.Timeout = [TimeSpan]::FromSeconds(30)
[void]$c.DefaultRequestHeaders.UserAgent.ParseAdd($env:COB_UP_ua)
$m = New-Object System.Net.Http.MultipartFormDataContent
foreach ($k in 'product','version','os','arch','kind','crash_id','note') {
  $v = [string][Environment]::GetEnvironmentVariable('COB_UP_' + $k)
  $m.Add((New-Object System.Net.Http.StringContent($v)), $k)
}
$bytes = [IO.File]::ReadAllBytes($env:COB_UP_file)
$f = New-Object System.Net.Http.ByteArrayContent(,$bytes)
$f.Headers.ContentType = [System.Net.Http.Headers.MediaTypeHeaderValue]::Parse('application/octet-stream')
$m.Add($f, 'dump', $env:COB_UP_name)
$r = $c.PostAsync($env:COB_UP_url, $m).Result
if (-not $r.IsSuccessStatusCode) { [Console]::Error.WriteLine('the server answered HTTP ' + [int]$r.StatusCode); exit 3 }
"#;
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .env("COB_UP_ua", USER_AGENT)
        .env("COB_UP_product", "cob")
        .env("COB_UP_version", &meta.version)
        .env("COB_UP_os", &meta.os)
        .env("COB_UP_arch", &meta.arch)
        .env("COB_UP_kind", &meta.kind)
        .env("COB_UP_crash_id", &meta.id)
        .env("COB_UP_note", note_field(meta))
        .env("COB_UP_file", dump)
        .env("COB_UP_name", name)
        .env("COB_UP_url", &cfg.url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not run PowerShell: {}", e))?;
    if out.status.success() {
        Ok(())
    } else {
        let why = String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("upload failed").to_string();
        Err(why)
    }
}

pub fn meta_path_for(dump: &Path) -> PathBuf {
    dump.with_extension("meta")
}

pub fn forget(dump: &Path) {
    let _ = std::fs::remove_file(dump);
    let _ = std::fs::remove_file(meta_path_for(dump));
}

/// Dumps in `dir`, oldest first.
pub fn list_pending(dir: &Path) -> Vec<(PathBuf, Meta)> {
    let mut v: Vec<(PathBuf, Meta)> = std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().map_or(false, |x| x == "dmp"))
                .map(|p| {
                    let m = Meta::load(&meta_path_for(&p)).unwrap_or_default();
                    (p, m)
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

/// Deletes what will never be sent: half-written files, dumps that are too big,
/// too old or out of attempts, and everything beyond the newest MAX_KEPT.
pub fn prune(dir: &Path, now: u64) {
    if let Ok(d) = std::fs::read_dir(dir) {
        for e in d.flatten() {
            if e.path().extension().map_or(false, |x| x == "part") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let mut keep = Vec::new();
    for (p, m) in list_pending(dir) {
        let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        let too_old = m.time != 0 && now.saturating_sub(m.time) > MAX_AGE_SECS;
        if size > MAX_DUMP_BYTES || too_old || m.attempts >= MAX_ATTEMPTS {
            forget(&p);
        } else {
            keep.push(p);
        }
    }
    while keep.len() > MAX_KEPT {
        forget(&keep.remove(0)); // oldest first
    }
}

/// Sends a dump; on success it is deleted, on failure the attempt is counted.
pub fn try_send(cfg: &Config, dump: &Path, meta: &mut Meta) -> Result<(), String> {
    match send(cfg, dump, meta) {
        Ok(()) => {
            forget(dump);
            Ok(())
        }
        Err(e) => {
            meta.attempts += 1;
            let _ = meta.save(&meta_path_for(dump));
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_drops_exhausted_and_old_and_excess() {
        let dir = std::env::temp_dir().join(format!("cob-crash-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let now = 10_000_000u64;
        let mk = |n: &str, time: u64, attempts: u32| {
            let d = dir.join(format!("{}.dmp", n));
            std::fs::write(&d, b"x").unwrap();
            let m = Meta { id: n.into(), time, attempts, ..Meta::default() };
            m.save(&meta_path_for(&d)).unwrap();
        };
        mk("a-exhausted", now, MAX_ATTEMPTS);
        mk("b-old", now - MAX_AGE_SECS - 1, 0);
        for i in 0..12 {
            mk(&format!("c{:02}", i), now, 0);
        }
        std::fs::write(dir.join("half.part"), b"x").unwrap();
        prune(&dir, now);
        let left: Vec<String> = list_pending(&dir).iter().map(|(p, _)| p.file_stem().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(left.len(), MAX_KEPT);
        assert!(!left.iter().any(|n| n.starts_with('a') || n.starts_with('b')));
        assert_eq!(left[0], "c02"); // the two oldest of the twelve went
        assert!(!dir.join("half.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
