//! Online activation: trade an activation code for a signed license, and keep
//! that license fresh.
//!
//! The Pixel-Pulse license server answers `POST /v1/licenses/activate` with a
//! small JSON document it has signed with Ed25519 (a "lease"):
//!
//! ```text
//! {"product":"Cob","license_id":"COB-923fccb6306d","plan":"pro","seats":5,
//!  "issued_at":"2026-12-21T21:54:39.252779Z","verified_day":"2026-12-21",
//!  "signature":"<base64, no padding>"}
//! ```
//!
//! The signature covers the same document WITHOUT the `signature` member, in
//! exactly that member order and compact form. (`verified_day` is optional: older
//! server answers do not have it, and it is part of the signed text when present.)
//! We never trust the server's bytes: the document is parsed strictly (only those
//! members, only plain characters, so no escapes), the signed text is rebuilt from
//! the parsed values, and the signature must verify (standard Ed25519) against one
//! of the embedded activation keys (`keys/activation_pubkeys.txt`).
//!
//! A verified answer is saved as `cob.act` in the per-user config dir (override:
//! `$COB_ACTIVATION_FILE`), followed by an unsigned `bound_machine=` line so the
//! file does not simply work on another computer (the same honest limit as
//! first-run binding: this stops casual copying; the server's activation counter
//! is the real limit).
//!
//! **Leases and revocation.** The saved license is only as good as the last time
//! the server vouched for it. When it is more than a day old, `require()` asks
//! `POST /v1/licenses/verify` for a fresh lease. A revoked license is refused on
//! the spot. If the server can not be reached, the saved lease keeps working for
//! [`LEASE_GRACE_DAYS`] days, then the tool asks for an online check. (Air-gapped
//! sites should use an offline `cob.lic` instead.)
//!
//! HTTP goes through the system `curl` (like `cob_crash`), so this crate gains
//! no networking dependency.

use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::eddsa;
use crate::license::{b64decode, days_from_civil, today_utc, Bind, LicError, License, LoadError, Loaded, ACTIVATION_KEYS};

pub const DEFAULT_URL: &str = "https://api.pixel-pulse.dev/v1/licenses/activate";
const ENV_URL: &str = "COB_LICENSE_URL";
const ENV_KEY: &str = "COB_ACTIVATION_KEY";
const ENV_FILE: &str = "COB_ACTIVATION_FILE";
const ENV_NO_PROMPT: &str = "COB_NO_PROMPT";
const MAX_FILE_BYTES: u64 = 8192;

/// How long a saved lease may be used without a successful online check.
pub const LEASE_GRACE_DAYS: i64 = 14;

/// Seconds allowed for activating (a person is waiting) and for the quiet
/// background check (the tool is starting up, so keep it short).
const ACTIVATE_TIMEOUT: (u32, u32) = (30, 10);
const VERIFY_TIMEOUT: (u32, u32) = (5, 3);

/// A signature-checked lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activation {
    pub license_id: String,
    pub plan: String,
    pub seats: i32,
    pub issued_at: String,
    /// The UTC day the server last vouched for the license (newer servers only).
    pub verified_day: Option<String>,
    /// Which embedded key verified it.
    pub key_id: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub act: Activation,
    pub bound_machine: Option<String>,
}

// ---- strict parsing ---------------------------------------------------------

enum Val {
    Str(String),
    Num(i64),
}

fn skip_ws(b: &[u8], i: &mut usize) {
    while *i < b.len() && matches!(b[*i], b' ' | b'\n' | b'\t' | b'\r') {
        *i += 1;
    }
}

fn parse_string(b: &[u8], i: &mut usize) -> Option<String> {
    if b.get(*i) != Some(&b'"') {
        return None;
    }
    *i += 1;
    let start = *i;
    while *i < b.len() {
        match b[*i] {
            b'"' => {
                let s = std::str::from_utf8(&b[start..*i]).ok()?.to_string();
                *i += 1;
                return Some(s);
            }
            b'\\' | 0..=31 => return None, // no escapes, no control characters
            _ => *i += 1,
        }
    }
    None
}

/// A flat JSON object whose values are strings or (non-negative) integers.
fn parse_flat(text: &str) -> Option<Vec<(String, Val)>> {
    let b = text.as_bytes();
    let mut i = 0;
    skip_ws(b, &mut i);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    let mut out = Vec::new();
    loop {
        skip_ws(b, &mut i);
        let key = parse_string(b, &mut i)?;
        skip_ws(b, &mut i);
        if b.get(i) != Some(&b':') {
            return None;
        }
        i += 1;
        skip_ws(b, &mut i);
        let val = if b.get(i) == Some(&b'"') {
            Val::Str(parse_string(b, &mut i)?)
        } else {
            let st = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i == st || i - st > 9 {
                return None;
            }
            Val::Num(text[st..i].parse().ok()?)
        };
        out.push((key, val));
        skip_ws(b, &mut i);
        match b.get(i) {
            Some(b',') => i += 1,
            Some(b'}') => {
                i += 1;
                break;
            }
            _ => return None,
        }
    }
    skip_ws(b, &mut i);
    if i != b.len() || out.len() > 16 {
        return None;
    }
    Some(out)
}

/// Only characters that can never need JSON escaping, so the text we rebuild
/// for the signature check is byte-for-byte what the server signed.
fn plain(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"-._:+".contains(&c))
}

fn is_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Verifies one lease document (the first line of a saved file, or a server
/// answer) against the given keys.
pub fn verify_document(json: &str, keys: &[(i32, [u8; 32])]) -> Result<Activation, LicError> {
    let members = parse_flat(json.trim()).ok_or(LicError::Malformed)?;
    let (mut product, mut id, mut plan, mut issued, mut verified, mut sig) = (None, None, None, None, None, None);
    let mut seats = None;
    for (k, v) in members {
        match (k.as_str(), v) {
            ("product", Val::Str(s)) if product.is_none() => product = Some(s),
            ("license_id", Val::Str(s)) if id.is_none() => id = Some(s),
            ("plan", Val::Str(s)) if plan.is_none() => plan = Some(s),
            ("seats", Val::Num(n)) if seats.is_none() => seats = Some(n),
            ("issued_at", Val::Str(s)) if issued.is_none() => issued = Some(s),
            ("verified_day", Val::Str(s)) if verified.is_none() => verified = Some(s),
            ("signature", Val::Str(s)) if sig.is_none() => sig = Some(s),
            _ => return Err(LicError::Malformed), // unknown, repeated or mistyped member
        }
    }
    let (Some(product), Some(id), Some(plan), Some(seats), Some(issued), Some(sig)) = (product, id, plan, seats, issued, sig) else {
        return Err(LicError::Malformed);
    };
    let seats = i32::try_from(seats).map_err(|_| LicError::Malformed)?;
    if product != "Cob" || !plain(&id) || !plain(&plan) || !plain(&issued) || !(1..=1000).contains(&seats) {
        return Err(LicError::Malformed);
    }
    if verified.as_deref().is_some_and(|v| !plain(v)) {
        return Err(LicError::Malformed);
    }
    let verified_part = verified.as_deref().map(|v| format!(",\"verified_day\":\"{v}\"")).unwrap_or_default();
    let signed = format!(
        "{{\"product\":\"Cob\",\"license_id\":\"{id}\",\"plan\":\"{plan}\",\"seats\":{seats},\"issued_at\":\"{issued}\"{verified_part}}}"
    );
    let sig: [u8; 64] = b64decode(&sig).ok_or(LicError::Malformed)?.try_into().map_err(|_| LicError::Malformed)?;
    if keys.is_empty() {
        return Err(LicError::UnknownKey);
    }
    for (kid, key) in keys {
        if eddsa::verify_std(&sig, key, signed.as_bytes()) {
            return Ok(Activation { license_id: id, plan, seats, issued_at: issued, verified_day: verified, key_id: *kid });
        }
    }
    Err(LicError::BadSignature)
}

/// A saved file: the document on the first line, then unsigned `key=value` lines.
pub fn verify_saved(raw: &[u8], keys: &[(i32, [u8; 32])]) -> Result<Saved, LicError> {
    let text = String::from_utf8_lossy(raw).replace('\r', "");
    let mut lines = text.split('\n');
    let act = verify_document(lines.next().unwrap_or(""), keys)?;
    let mut bound_machine = None;
    for l in lines {
        if let Some(v) = l.strip_prefix("bound_machine=") {
            let v = v.trim().to_ascii_lowercase();
            if is_hash(&v) {
                bound_machine = Some(v);
            }
        }
    }
    Ok(Saved { act, bound_machine })
}

/// What an activation grants: the whole Enterprise build, no expiry. (The plan
/// name is shown as part of the customer text; no feature is plan-gated yet.)
pub fn to_license(a: &Activation) -> License {
    License {
        customer: format!("{} ({})", a.license_id, a.plan),
        issued: a.issued_at.split('T').next().unwrap_or("").to_string(),
        expires: "never".into(),
        features: "*".into(),
        seats: a.seats,
        key_id: a.key_id,
        expires_at: 0,
        bind: Bind::None,
        machine: None,
    }
}

/// Binding policy for a saved activation: bound to the machine it was
/// activated on, when that machine had an id.
pub fn check_binding(s: &Saved, this_machine: Option<&str>) -> Result<(), LicError> {
    match (&s.bound_machine, this_machine) {
        (None, _) => Ok(()),
        (Some(_), None) => Err(LicError::NoMachineId),
        (Some(b), Some(me)) if b.eq_ignore_ascii_case(me) => Ok(()),
        (Some(_), Some(_)) => Err(LicError::WrongMachine),
    }
}

// ---- leases -------------------------------------------------------------------

/// Days since 1970-01-01 for a `YYYY-MM-DD` text, or an ISO date-time that starts
/// with one (`2026-12-25T10:30:00Z`). Anything else is `None`.
fn parse_day(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let digits = |from: usize, to: usize| -> Option<i64> {
        let part = b.get(from..to)?;
        if part.iter().all(u8::is_ascii_digit) {
            std::str::from_utf8(part).ok()?.parse().ok()
        } else {
            None
        }
    };
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' || (b.len() > 10 && b[10] != b'T') {
        return None;
    }
    let (y, m, d) = (digits(0, 4)?, digits(5, 7)?, digits(8, 10)?);
    if y < 1970 || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

/// The day the server last vouched for this license: `verified_day`, or (older
/// servers) the day of `issued_at`.
fn lease_day(a: &Activation) -> Option<i64> {
    a.verified_day.as_deref().and_then(parse_day).or_else(|| parse_day(&a.issued_at))
}

#[derive(Debug, PartialEq, Eq)]
pub enum LeaseState {
    /// Vouched for today: nothing to do.
    Fresh,
    /// Older than a day. `age_days` is `None` when the dates could not be read.
    Due { age_days: Option<i64> },
}

pub fn lease_state(a: &Activation, today: i64) -> LeaseState {
    match lease_day(a) {
        Some(day) if today <= day => LeaseState::Fresh, // today, or a clock that runs behind the server's
        Some(day) => LeaseState::Due { age_days: Some(today - day) },
        None => LeaseState::Due { age_days: None },
    }
}

/// May a lease that could not be checked online still be used?
pub fn within_grace(age_days: Option<i64>) -> bool {
    age_days.is_some_and(|n| n <= LEASE_GRACE_DAYS)
}

// ---- the saved file -----------------------------------------------------------

pub fn saved_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(ENV_FILE) {
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    let dir = if cfg!(windows) {
        PathBuf::from(std::env::var_os("APPDATA").filter(|v| !v.is_empty())?).join("cob")
    } else {
        PathBuf::from(std::env::var_os("HOME").filter(|v| !v.is_empty())?).join(".config/cob")
    };
    Some(dir.join("cob.act"))
}

/// Is `path` the saved activation (so a license loaded from it is a lease)?
pub fn is_saved_path(path: &Path) -> bool {
    saved_path().is_some_and(|p| p == path)
}

fn read_saved(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    fs::read(path).ok()
}

/// Used by `license::load` once no `cob.lic` was found: `None` = nothing saved.
pub fn load_saved(machine: Option<&str>) -> Option<Result<Loaded, LoadError>> {
    let path = saved_path()?;
    let raw = read_saved(&path)?;
    Some(match verify_saved(&raw, ACTIVATION_KEYS) {
        Err(e) => Err(Box::new((e, None))),
        Ok(s) => {
            let lic = to_license(&s.act);
            match check_binding(&s, machine) {
                Ok(()) => Ok(Loaded { lic, path, newly_bound: false }),
                Err(e) => Err(Box::new((e, Some(lic)))),
            }
        }
    })
}

fn write_saved(path: &Path, json: &str, machine: Option<&str>) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut out = format!("{}\n", json.trim());
    if let Some(m) = machine {
        out.push_str(&format!("bound_machine={}\nbound_on={}\n", m, today_utc()));
    }
    let tmp = path.with_extension(format!("act.tmp{}", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(out.as_bytes())?;
        f.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

// ---- talking to the server -------------------------------------------------------

fn url_is_allowed(url: &str) -> bool {
    if url.starts_with("https://") {
        return true;
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
        let name = if let Some(v6) = host.strip_prefix('[') { v6.split(']').next().unwrap_or("") } else { host.split(':').next().unwrap_or("") };
        return name == "localhost" || name == "127.0.0.1" || name == "::1";
    }
    false
}

fn server_url() -> Result<String, String> {
    let url = match std::env::var(ENV_URL) {
        Ok(u) if !u.trim().is_empty() => u.trim().to_string(),
        _ => DEFAULT_URL.to_string(),
    };
    if url_is_allowed(&url) {
        Ok(url)
    } else {
        Err(format!("${ENV_URL} must be an https:// address (http:// only for localhost)"))
    }
}

/// The address of `/verify`, next to the activation address.
fn verify_url() -> Result<String, String> {
    let url = server_url()?;
    match url.strip_suffix("/activate") {
        Some(base) => Ok(format!("{base}/verify")),
        None => Err(format!("${ENV_URL} must end in /activate so the check address can be derived")),
    }
}

/// The code goes into a JSON string, so it may only hold plain characters.
fn clean_code(code: &str) -> Option<String> {
    let c = code.trim();
    if c.is_empty() || c.len() > 64 || !c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        None
    } else {
        Some(c.to_string())
    }
}

struct Reply {
    status: u16,
    body: String,
}

/// POSTs a JSON body with the system curl. `Err` means no answer at all.
fn post_json(url: &str, json: &str, timeout: (u32, u32)) -> Result<Reply, String> {
    let curl = if cfg!(windows) {
        PathBuf::from("curl.exe")
    } else if Path::new("/usr/bin/curl").is_file() {
        PathBuf::from("/usr/bin/curl")
    } else {
        PathBuf::from("curl")
    };
    let mut child = Command::new(curl)
        .args(["-sS", "--max-time", &timeout.0.to_string(), "--connect-timeout", &timeout.1.to_string(), "--max-filesize", "65536"])
        .args(["-A", concat!("cob-activate/", env!("CARGO_PKG_VERSION"))])
        .args(["-H", "Content-Type: application/json", "--data-binary", "@-"])
        .args(["-w", "\n%{http_code}"])
        .arg("--")
        .arg(url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run curl (is it installed?): {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // a failed write shows up as a failed request below
        let _ = stdin.write_all(json.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| format!("curl failed: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let (body, status) = text.rsplit_once('\n').unwrap_or(("", text.as_str()));
    match status.trim().parse::<u16>() {
        Ok(code) if code != 0 => Ok(Reply { status: code, body: body.to_string() }),
        _ => {
            let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(if why.is_empty() { "no answer from the license server".into() } else { why })
        }
    }
}

/// Trades `code` for a license, verifies the answer and saves it. Returns the
/// license id.
pub fn activate(code: &str) -> Result<String, String> {
    let code = clean_code(code).ok_or("an activation code only has letters, digits and dashes")?;
    if ACTIVATION_KEYS.is_empty() {
        return Err("this build has no license-server key, so online activation is off (keys/activation_pubkeys.txt)".into());
    }
    let url = server_url()?;
    let reply = post_json(&url, &format!("{{\"code\":\"{code}\"}}"), ACTIVATE_TIMEOUT)?;
    match reply.status {
        200 => {}
        400 => return Err("the server did not accept that code (wrong format)".into()),
        403 => return Err("that activation code is invalid, revoked, or has no activations left".into()),
        429 => return Err("too many attempts; try again in a minute".into()),
        other => return Err(format!("the license server answered HTTP {other}")),
    }
    let act = verify_document(&reply.body, ACTIVATION_KEYS).map_err(|e| format!("the server's answer was rejected: {}", e.text()))?;
    let path = saved_path().ok_or("no home folder to save the activation in (set $COB_ACTIVATION_FILE)")?;
    let machine = crate::machine::id_hash();
    write_saved(&path, &reply.body, machine.as_deref()).map_err(|e| format!("could not save the activation to {}: {}", path.display(), e))?;
    Ok(act.license_id)
}

// ---- keeping the lease fresh -------------------------------------------------------

enum Refresh {
    /// The server says the license is revoked (or no longer valid).
    Revoked,
    /// No usable answer (offline, server error, or an answer we reject).
    Unreachable(String),
}

fn refresh(path: &Path, saved: &Saved) -> Result<Activation, Refresh> {
    let url = verify_url().map_err(Refresh::Unreachable)?;
    let body = format!("{{\"license_id\":\"{}\"}}", saved.act.license_id);
    let reply = post_json(&url, &body, VERIFY_TIMEOUT).map_err(Refresh::Unreachable)?;
    match reply.status {
        200 => {}
        403 => return Err(Refresh::Revoked),
        other => return Err(Refresh::Unreachable(format!("the license server answered HTTP {other}"))),
    }
    let act = verify_document(&reply.body, ACTIVATION_KEYS)
        .map_err(|e| Refresh::Unreachable(format!("the server's answer was rejected: {}", e.text())))?;
    if act.license_id != saved.act.license_id {
        return Err(Refresh::Unreachable("the server answered for a different license".into()));
    }
    write_saved(path, &reply.body, saved.bound_machine.as_deref())
        .map_err(|e| Refresh::Unreachable(format!("could not save the refreshed license: {e}")))?;
    Ok(act)
}

/// Called by `license::require` for a license that came from the saved
/// activation. `Ok(Some(license))` = refreshed (use that one), `Ok(None)` = the
/// saved lease is fine as it is, `Err` = it can not be used.
pub fn ensure_fresh(tool: &str, path: &Path) -> Result<Option<License>, String> {
    let raw = read_saved(path).ok_or("the saved activation can not be read")?;
    let saved = verify_saved(&raw, ACTIVATION_KEYS).map_err(|e| e.text().to_string())?;
    let today = parse_day(&today_utc()).ok_or("the clock is not readable")?;
    let age = match lease_state(&saved.act, today) {
        LeaseState::Fresh => return Ok(None),
        LeaseState::Due { age_days } => age_days,
    };
    match refresh(path, &saved) {
        Ok(act) => Ok(Some(to_license(&act))),
        Err(Refresh::Revoked) => Err(format!(
            "license {} has been revoked. Ask whoever issued your activation key.",
            saved.act.license_id
        )),
        Err(Refresh::Unreachable(why)) if within_grace(age) => {
            let days = age.unwrap_or(0);
            eprintln!(
                "[{tool}] note: could not check the license online ({why}); using the saved one ({days} day(s) old, {LEASE_GRACE_DAYS} allowed)"
            );
            Ok(None)
        }
        Err(Refresh::Unreachable(why)) => Err(format!(
            "the license has not been checked online for more than {LEASE_GRACE_DAYS} days and the server can not be reached ({why}). Connect to the internet and run again."
        )),
    }
}

// ---- asking the person -------------------------------------------------------------

fn interactive() -> bool {
    std::env::var_os(ENV_NO_PROMPT).is_none() && std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Called by `license::require` when no license exists anywhere. Activates from
/// `$COB_ACTIVATION_KEY`, or by asking in the terminal. `true` = a license was
/// saved and the caller should load again.
pub fn try_activate(tool: &str) -> bool {
    if let Ok(k) = std::env::var(ENV_KEY) {
        if !k.trim().is_empty() {
            return match activate(&k) {
                Ok(id) => {
                    eprintln!("[{tool}] activated license {id}");
                    true
                }
                Err(e) => {
                    eprintln!("[{tool}] activation failed: {e}");
                    false
                }
            };
        }
    }
    if !interactive() {
        return false;
    }
    eprintln!("[{tool}] This is a Cob Enterprise build and no license was found.");
    eprintln!("  Enter your activation key to activate this computer (empty line to cancel).");
    let stdin = std::io::stdin();
    for _ in 0..3 {
        eprint!("  Activation key: ");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        if stdin.lock().read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
            return false;
        }
        match activate(&line) {
            Ok(id) => {
                eprintln!("  Activated: license {id}. You will not be asked again on this computer.");
                return true;
            }
            Err(e) => eprintln!("  {e}"),
        }
    }
    false
}

// ---- tests ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::license::b64encode;

    // An answer from the first version of the Pixel-Pulse server (no verified_day)
    // and the public half of the throwaway key that signed it.
    const OLD: &str = r#"{"product":"Cob","license_id":"COB-923fccb6306d","plan":"pro","seats":5,"issued_at":"2026-12-21T21:54:39.252779Z","signature":"3Ka+9wRhCjHT2i8vCgyS9OUEDcKOix4AblkgJMTQZ1g2AKMWoCYcYF60Ea1VcRLbNCGDRnuaGPExXE11lQLCBA"}"#;
    const OLD_PK: &str = "4ed16c23f051791fcbf5066ae6abcbe6bd0ee54b3a07c491bd1ad00f37b753ac";
    // A lease made by the updated server's own sign_lease() (with verified_day).
    const NEW: &str = r#"{"product":"Cob","license_id":"COB-0123456789ab","plan":"pro","seats":5,"issued_at":"2026-12-25T10:30:00.123456Z","verified_day":"2026-12-25","signature":"0bVxP3FH/46TAqVZ7mqFrLhuCXuGZPpOD4VlTX3v1OL9ZF4xcIVU2FF7/3lVDAdtelKSmSl1axuJikVwZZdWAw"}"#;
    const NEW_PK: &str = "882e6163a33a4067b99c2b5bdfc4995687fc4d16d2aafbd8f34835c553d8dae2";
    const ME: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn unhex(h: &str) -> [u8; 32] {
        let mut out = [0u8; 32];
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap();
        }
        out
    }
    fn keys(pk: &str) -> Vec<(i32, [u8; 32])> {
        vec![(2, unhex(pk))]
    }
    /// Signs the way the server does (compact JSON, base64 without padding).
    fn make(seed: &[u8; 32], plan: &str, seats: i32, verified: Option<&str>) -> String {
        let extra = verified.map(|v| format!(r#","verified_day":"{v}""#)).unwrap_or_default();
        let signed = format!(r#"{{"product":"Cob","license_id":"COB-abc123","plan":"{plan}","seats":{seats},"issued_at":"2026-01-02T03:04:05Z"{extra}}}"#);
        let sig = b64encode(&eddsa::sign_std(seed, signed.as_bytes())).trim_end_matches('=').to_string();
        format!(r#"{},"signature":"{sig}"}}"#, signed.trim_end_matches('}'))
    }
    fn act(issued: &str, verified: Option<&str>) -> Activation {
        Activation { license_id: "COB-x".into(), plan: "pro".into(), seats: 1, issued_at: issued.into(), verified_day: verified.map(str::to_string), key_id: 1 }
    }

    #[test]
    fn real_server_answers_verify() {
        let a = verify_document(OLD, &keys(OLD_PK)).unwrap();
        assert_eq!((a.license_id.as_str(), a.plan.as_str(), a.seats, a.key_id), ("COB-923fccb6306d", "pro", 5, 2));
        assert_eq!(a.verified_day, None);
        let l = to_license(&a);
        assert_eq!((l.features.as_str(), l.expires.as_str(), l.issued.as_str(), l.expires_at), ("*", "never", "2026-12-21", 0));

        let a = verify_document(NEW, &keys(NEW_PK)).unwrap();
        assert_eq!((a.license_id.as_str(), a.verified_day.as_deref()), ("COB-0123456789ab", Some("2026-12-25")));
    }

    #[test]
    fn the_signed_text_includes_verified_day() {
        // dropping or changing verified_day must break the signature
        let k = keys(NEW_PK);
        let without = NEW.replace(r#""verified_day":"2026-12-25","#, "");
        assert_eq!(verify_document(&without, &k).unwrap_err(), LicError::BadSignature);
        let later = NEW.replace("2026-12-25\",\"signature", "2027-12-25\",\"signature");
        assert_eq!(verify_document(&later, &k).unwrap_err(), LicError::BadSignature);
    }

    #[test]
    fn tampering_and_wrong_keys_are_rejected() {
        let tampered = OLD.replace("\"seats\":5", "\"seats\":500");
        assert_eq!(verify_document(&tampered, &keys(OLD_PK)).unwrap_err(), LicError::BadSignature);
        assert_eq!(verify_document(&OLD.replace("\"plan\":\"pro\"", "\"plan\":\"lite\""), &keys(OLD_PK)).unwrap_err(), LicError::BadSignature);
        let other = vec![(1, eddsa::public_key_std(&[7u8; 32]))];
        assert_eq!(verify_document(OLD, &other).unwrap_err(), LicError::BadSignature);
        assert_eq!(verify_document(NEW, &keys(OLD_PK)).unwrap_err(), LicError::BadSignature);
        assert_eq!(verify_document(OLD, &[]).unwrap_err(), LicError::UnknownKey);
    }

    #[test]
    fn roundtrip_with_our_own_key_and_any_embedded_key_id() {
        let seed = [9u8; 32];
        let ks = vec![(1, eddsa::public_key_std(&[1u8; 32])), (4, eddsa::public_key_std(&seed))];
        let a = verify_document(&make(&seed, "enterprise", 12, None), &ks).unwrap();
        assert_eq!((a.plan.as_str(), a.seats, a.key_id), ("enterprise", 12, 4));
        let a = verify_document(&make(&seed, "lite", 1, Some("2026-02-03")), &ks).unwrap();
        assert_eq!(a.verified_day.as_deref(), Some("2026-02-03"));
    }

    #[test]
    fn strict_about_shape() {
        let k = keys(OLD_PK);
        let long_day = format!("\"verified_day\":\"{}\"", "9".repeat(70));
        for bad in [
            "",
            "[]",
            OLD.replace("\"product\":\"Cob\"", "\"product\":\"Other\"").as_str(),
            &OLD.replace("\"plan\":\"pro\"", "\"plan\":\"pro\",\"extra\":\"x\""),
            &OLD.replace("\"license_id\":\"COB-923fccb6306d\"", "\"license_id\":\"COB-\\u0041\""),
            &OLD.replace("\"seats\":5", "\"seats\":\"5\""),
            &OLD.replace("\"seats\":5", "\"seats\":0"),
            &OLD.replace("\"plan\":\"pro\"", &format!("\"plan\":\"pro\",{long_day}")),
            &OLD.replace("\"plan\":\"pro\"", "\"plan\":\"pro\",\"verified_day\":5"),
            &OLD.replace("\"plan\":\"pro\"", "\"plan\":\"pro\",\"verified_day\":\"a\\\"b\""),
            &OLD.replace("\"plan\":\"pro\"", "\"plan\":\"pro\",\"verified_day\":\"2026-01-01\",\"verified_day\":\"2026-01-02\""),
            &(OLD.to_string() + "x"),
        ] {
            assert_eq!(verify_document(bad, &k).unwrap_err(), LicError::Malformed, "{bad}");
        }
    }

    #[test]
    fn days_are_read_strictly() {
        assert_eq!(parse_day("1970-01-01"), Some(0));
        assert_eq!(parse_day("1970-01-02"), Some(1));
        assert_eq!(parse_day("2026-12-25T10:30:00.1Z"), parse_day("2026-12-25"));
        assert_eq!(parse_day("2026-12-26").unwrap() - parse_day("2026-12-25").unwrap(), 1);
        assert_eq!(parse_day("2027-01-01").unwrap() - parse_day("2026-12-31").unwrap(), 1);
        for bad in ["", "2026-12", "2026/12/25", "2026-13-01", "2026-00-10", "2026-12-32", "1969-12-31", "2026-12-25x", "+026-12-25", "20a6-12-25", "２０２６-12-25"] {
            assert_eq!(parse_day(bad), None, "{bad}");
        }
    }

    #[test]
    fn leases_go_stale_after_a_day_and_lapse_after_the_grace_period() {
        let today = parse_day("2026-12-25").unwrap();
        assert_eq!(lease_state(&act("2026-12-25T01:00:00Z", Some("2026-12-25")), today), LeaseState::Fresh);
        // a clock behind the server's is not treated as stale
        assert_eq!(lease_state(&act("2026-12-26T01:00:00Z", Some("2026-12-26")), today), LeaseState::Fresh);
        assert_eq!(lease_state(&act("2026-12-24T01:00:00Z", Some("2026-12-24")), today), LeaseState::Due { age_days: Some(1) });
        // verified_day wins over issued_at
        assert_eq!(lease_state(&act("2026-01-01T00:00:00Z", Some("2026-12-24")), today), LeaseState::Due { age_days: Some(1) });
        // older servers: fall back to the issued_at day
        assert_eq!(lease_state(&act("2026-12-20T00:00:00Z", None), today), LeaseState::Due { age_days: Some(5) });
        // an unreadable verified_day falls back to issued_at, an unreadable pair is unknown
        assert_eq!(lease_state(&act("2026-12-20T00:00:00Z", Some("someday")), today), LeaseState::Due { age_days: Some(5) });
        assert_eq!(lease_state(&act("garbage", Some("someday")), today), LeaseState::Due { age_days: None });

        assert!(within_grace(Some(1)) && within_grace(Some(LEASE_GRACE_DAYS)));
        assert!(!within_grace(Some(LEASE_GRACE_DAYS + 1)));
        assert!(!within_grace(None), "an unreadable date must not get the grace period");
    }

    #[test]
    fn saved_file_binding() {
        let k = keys(OLD_PK);
        let unbound = verify_saved(format!("{OLD}\n").as_bytes(), &k).unwrap();
        assert_eq!(check_binding(&unbound, Some(ME)), Ok(()));
        let bound = verify_saved(format!("{OLD}\r\nbound_machine={ME}\r\nbound_on=2026-12-21\r\n").as_bytes(), &k).unwrap();
        assert_eq!(bound.bound_machine.as_deref(), Some(ME));
        assert_eq!(check_binding(&bound, Some(ME)), Ok(()));
        assert_eq!(check_binding(&bound, Some(OTHER)), Err(LicError::WrongMachine));
        assert_eq!(check_binding(&bound, None), Err(LicError::NoMachineId));
        // junk in the trailer is ignored
        let junk = verify_saved(format!("{OLD}\nbound_machine=nothex\n").as_bytes(), &k).unwrap();
        assert_eq!(junk.bound_machine, None);
    }

    #[test]
    fn urls_and_codes() {
        assert!(url_is_allowed("https://api.pixel-pulse.dev/v1/licenses/activate"));
        assert!(url_is_allowed("http://127.0.0.1:8080/x") && url_is_allowed("http://localhost/x"));
        assert!(!url_is_allowed("http://example.com/x") && !url_is_allowed("ftp://x") && !url_is_allowed("http://localhost.evil.com/x"));
        assert_eq!(clean_code(" F2721-6265C-B745D-9A814-4A7D5\n").as_deref(), Some("F2721-6265C-B745D-9A814-4A7D5"));
        assert!(clean_code("a\"b").is_none() && clean_code("").is_none() && clean_code(&"A".repeat(65)).is_none());
    }
}
