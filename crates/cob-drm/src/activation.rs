//! Online activation: trade an activation code for a signed license.
//!
//! The Pixel-Pulse license server answers `POST /v1/licenses/activate` with a
//! small JSON document it has signed with Ed25519:
//!
//! ```text
//! {"product":"Cob","license_id":"COB-923fccb6306d","plan":"pro","seats":5,
//!  "issued_at":"2026-12-21T21:54:39.252779Z","signature":"<base64, no padding>"}
//! ```
//!
//! The signature covers the same document WITHOUT the `signature` member, in
//! exactly that member order and compact form. We never trust the server's
//! bytes: the document is parsed strictly (only those six members, only plain
//! characters, so no escapes), the signed text is rebuilt from the parsed
//! values, and the signature must verify (standard Ed25519) against one of the
//! embedded activation keys (`keys/activation_pubkeys.txt`). A man in the middle or a wrong server cannot
//! produce a license without the private key.
//!
//! A verified answer is saved as `cob.act` in the per-user config dir
//! (override: `$COB_ACTIVATION_FILE`), followed by an unsigned
//! `bound_machine=` line so the file does not simply work on another computer
//! (the same honest limit as first-run binding: this stops casual copying; the
//! server's activation counter is the real limit).
//!
//! HTTP goes through the system `curl` (like `cob_crash`), so this crate gains
//! no networking dependency.

use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::eddsa;
use crate::license::{b64decode, today_utc, Bind, LicError, License, Loaded, ACTIVATION_KEYS};

pub const DEFAULT_URL: &str = "https://api.pixel-pulse.dev/v1/licenses/activate";
const ENV_URL: &str = "COB_LICENSE_URL";
const ENV_KEY: &str = "COB_ACTIVATION_KEY";
const ENV_FILE: &str = "COB_ACTIVATION_FILE";
const ENV_NO_PROMPT: &str = "COB_NO_PROMPT";
const MAX_FILE_BYTES: u64 = 8192;

/// A signature-checked activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activation {
    pub license_id: String,
    pub plan: String,
    pub seats: i32,
    pub issued_at: String,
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
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._:+".contains(&c))
}

fn is_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Verifies one activation document (`first line` of a saved file, or a
/// server answer) against the given keys.
pub fn verify_document(json: &str, keys: &[(i32, [u8; 32])]) -> Result<Activation, LicError> {
    let members = parse_flat(json.trim()).ok_or(LicError::Malformed)?;
    let (mut product, mut id, mut plan, mut issued, mut sig) = (None, None, None, None, None);
    let mut seats = None;
    for (k, v) in members {
        match (k.as_str(), v) {
            ("product", Val::Str(s)) if product.is_none() => product = Some(s),
            ("license_id", Val::Str(s)) if id.is_none() => id = Some(s),
            ("plan", Val::Str(s)) if plan.is_none() => plan = Some(s),
            ("seats", Val::Num(n)) if seats.is_none() => seats = Some(n),
            ("issued_at", Val::Str(s)) if issued.is_none() => issued = Some(s),
            ("signature", Val::Str(s)) if sig.is_none() => sig = Some(s),
            _ => return Err(LicError::Malformed), // unknown, repeated or mistyped member
        }
    }
    let (product, id, plan, seats, issued, sig) = match (product, id, plan, seats, issued, sig) {
        (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) => (a, b, c, d, e, f),
        _ => return Err(LicError::Malformed),
    };
    if product != "Cob"
        || !plain(&id)
        || !plain(&plan)
        || !plain(&issued)
        || !(1..=1000).contains(&seats)
    {
        return Err(LicError::Malformed);
    }
    let signed = format!(
        "{{\"product\":\"Cob\",\"license_id\":\"{}\",\"plan\":\"{}\",\"seats\":{},\"issued_at\":\"{}\"}}",
        id, plan, seats, issued
    );
    let sig: [u8; 64] = b64decode(&sig)
        .ok_or(LicError::Malformed)?
        .try_into()
        .map_err(|_| LicError::Malformed)?;
    if keys.is_empty() {
        return Err(LicError::UnknownKey);
    }
    for (kid, key) in keys {
        if eddsa::verify_std(&sig, key, signed.as_bytes()) {
            return Ok(Activation {
                license_id: id,
                plan,
                seats: seats as i32,
                issued_at: issued,
                key_id: *kid,
            });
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

fn read_saved(path: &Path) -> Option<Vec<u8>> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    fs::read(path).ok()
}

/// Used by `license::load` once no `cob.lic` was found: `None` = nothing saved.
pub fn load_saved(machine: Option<&str>) -> Option<Result<Loaded, (LicError, Option<License>)>> {
    let path = saved_path()?;
    let raw = read_saved(&path)?;
    let keys: Vec<(i32, [u8; 32])> = ACTIVATION_KEYS.to_vec();
    Some(match verify_saved(&raw, &keys) {
        Err(e) => Err((e, None)),
        Ok(s) => {
            let lic = to_license(&s.act);
            match check_binding(&s, machine) {
                Ok(()) => Ok(Loaded {
                    lic,
                    path,
                    newly_bound: false,
                }),
                Err(e) => Err((e, Some(lic))),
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
    let r = (|| -> std::io::Result<()> {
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
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

// ---- talking to the server -------------------------------------------------------

fn url_is_allowed(url: &str) -> bool {
    if url.starts_with("https://") {
        return true;
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
        let name = if let Some(v6) = host.strip_prefix('[') {
            v6.split(']').next().unwrap_or("")
        } else {
            host.split(':').next().unwrap_or("")
        };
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
        Err(format!(
            "${} must be an https:// address (http:// only for localhost)",
            ENV_URL
        ))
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

fn post_code(url: &str, code: &str) -> Result<String, String> {
    let curl = if cfg!(windows) {
        PathBuf::from("curl.exe")
    } else if Path::new("/usr/bin/curl").is_file() {
        PathBuf::from("/usr/bin/curl")
    } else {
        PathBuf::from("curl")
    };
    let mut child = Command::new(curl)
        .args([
            "-sS",
            "--max-time",
            "30",
            "--connect-timeout",
            "10",
            "--max-filesize",
            "65536",
        ])
        .args(["-A", concat!("cob-activate/", env!("CARGO_PKG_VERSION"))])
        .args([
            "-H",
            "Content-Type: application/json",
            "--data-binary",
            "@-",
        ])
        .args(["-w", "\n%{http_code}"])
        .arg("--")
        .arg(url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run curl (is it installed?): {}", e))?;
    if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(format!("{{\"code\":\"{}\"}}", code).as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("curl failed: {}", e))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let (body, status) = text.rsplit_once('\n').unwrap_or(("", text.as_str()));
    match status.trim() {
        "200" => Ok(body.to_string()),
        "400" => Err("the server did not accept that code (wrong format)".into()),
        "403" => Err("that activation code is invalid or has no activations left".into()),
        "429" => Err("too many attempts; try again in a minute".into()),
        "" | "000" => {
            let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(if why.is_empty() {
                "no answer from the license server".into()
            } else {
                why
            })
        }
        other => Err(format!("the license server answered HTTP {}", other)),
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
    let body = post_code(&url, &code)?;
    let keys: Vec<(i32, [u8; 32])> = ACTIVATION_KEYS.to_vec();
    let act = verify_document(&body, &keys)
        .map_err(|e| format!("the server's answer was rejected: {}", e.text()))?;
    let path = saved_path()
        .ok_or("no home folder to save the activation in (set $COB_ACTIVATION_FILE)")?;
    let machine = crate::machine::id_hash();
    write_saved(&path, &body, machine.as_deref())
        .map_err(|e| format!("could not save the activation to {}: {}", path.display(), e))?;
    Ok(act.license_id)
}

// ---- asking the person -------------------------------------------------------------

fn interactive() -> bool {
    std::env::var_os(ENV_NO_PROMPT).is_none()
        && std::io::stdin().is_terminal()
        && std::io::stderr().is_terminal()
}

/// Called by `license::require` when no license exists anywhere. Activates from
/// `$COB_ACTIVATION_KEY`, or by asking in the terminal. `true` = a license was
/// saved and the caller should load again.
pub fn try_activate(tool: &str) -> bool {
    if let Ok(k) = std::env::var(ENV_KEY) {
        if !k.trim().is_empty() {
            return match activate(&k) {
                Ok(id) => {
                    eprintln!("[{}] activated license {}", tool, id);
                    true
                }
                Err(e) => {
                    eprintln!("[{}] activation failed: {}", tool, e);
                    false
                }
            };
        }
    }
    if !interactive() {
        return false;
    }
    eprintln!(
        "[{}] This is a Cob Enterprise build and no license was found.",
        tool
    );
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
                eprintln!(
                    "  Activated: license {}. You will not be asked again on this computer.",
                    id
                );
                return true;
            }
            Err(e) => eprintln!("  {}", e),
        }
    }
    false
}

// ---- tests ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::license::b64encode;

    // A real answer from the Pixel-Pulse server (main.py) and the public half of
    // the throwaway key that signed it: proves we verify what it really sends.
    const REAL: &str = r#"{"product":"Cob","license_id":"COB-923fccb6306d","plan":"pro","seats":5,"issued_at":"2026-12-21T21:54:39.252779Z","signature":"3Ka+9wRhCjHT2i8vCgyS9OUEDcKOix4AblkgJMTQZ1g2AKMWoCYcYF60Ea1VcRLbNCGDRnuaGPExXE11lQLCBA"}"#;
    const REAL_PK: &str = "4ed16c23f051791fcbf5066ae6abcbe6bd0ee54b3a07c491bd1ad00f37b753ac";
    const ME: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn unhex(h: &str) -> [u8; 32] {
        let mut out = [0u8; 32];
        for i in 0..32 {
            out[i] = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap();
        }
        out
    }
    fn real_keys() -> Vec<(i32, [u8; 32])> {
        vec![(2, unhex(REAL_PK))]
    }
    /// Signs the way main.py does (compact JSON, base64 without padding).
    fn make(seed: &[u8; 32], plan: &str, seats: i32) -> String {
        let signed = format!(
            r#"{{"product":"Cob","license_id":"COB-abc123","plan":"{}","seats":{},"issued_at":"2026-01-02T03:04:05Z"}}"#,
            plan, seats
        );
        let sig = b64encode(&eddsa::sign_std(seed, signed.as_bytes()))
            .trim_end_matches('=')
            .to_string();
        signed.trim_end_matches('}').to_string() + &format!(r#","signature":"{}"}}"#, sig)
    }

    #[test]
    fn real_server_answer_verifies() {
        let a = verify_document(REAL, &real_keys()).unwrap();
        assert_eq!(
            (a.license_id.as_str(), a.plan.as_str(), a.seats, a.key_id),
            ("COB-923fccb6306d", "pro", 5, 2)
        );
        let l = to_license(&a);
        assert_eq!(
            (
                l.features.as_str(),
                l.expires.as_str(),
                l.issued.as_str(),
                l.expires_at
            ),
            ("*", "never", "2026-12-21", 0)
        );
    }

    #[test]
    fn tampering_and_wrong_keys_are_rejected() {
        let tampered = REAL.replace("\"seats\":5", "\"seats\":500");
        assert_eq!(
            verify_document(&tampered, &real_keys()).unwrap_err(),
            LicError::BadSignature
        );
        assert_eq!(
            verify_document(
                &REAL.replace("\"plan\":\"pro\"", "\"plan\":\"lite\""),
                &real_keys()
            )
            .unwrap_err(),
            LicError::BadSignature
        );
        let other = vec![(1, eddsa::public_key_std(&[7u8; 32]))];
        assert_eq!(
            verify_document(REAL, &other).unwrap_err(),
            LicError::BadSignature
        );
        assert_eq!(
            verify_document(REAL, &[]).unwrap_err(),
            LicError::UnknownKey
        );
    }

    #[test]
    fn roundtrip_with_our_own_key_and_any_embedded_key_id() {
        let seed = [9u8; 32];
        let keys = vec![
            (1, eddsa::public_key_std(&[1u8; 32])),
            (4, eddsa::public_key_std(&seed)),
        ];
        let a = verify_document(&make(&seed, "enterprise", 12), &keys).unwrap();
        assert_eq!((a.plan.as_str(), a.seats, a.key_id), ("enterprise", 12, 4));
    }

    #[test]
    fn strict_about_shape() {
        let k = real_keys();
        for bad in [
            "",
            "[]",
            REAL.replace("\"product\":\"Cob\"", "\"product\":\"Other\"")
                .as_str(),
            &REAL.replace("\"plan\":\"pro\"", "\"plan\":\"pro\",\"extra\":\"x\""),
            &REAL.replace(
                "\"license_id\":\"COB-923fccb6306d\"",
                "\"license_id\":\"COB-\\u0041\"",
            ),
            &REAL.replace("\"seats\":5", "\"seats\":\"5\""),
            &REAL.replace("\"seats\":5", "\"seats\":0"),
            &(REAL.to_string() + "x"),
        ] {
            assert_eq!(
                verify_document(bad, &k).unwrap_err(),
                LicError::Malformed,
                "{}",
                bad
            );
        }
    }

    #[test]
    fn saved_file_binding() {
        let k = real_keys();
        let unbound = verify_saved(format!("{}\n", REAL).as_bytes(), &k).unwrap();
        assert_eq!(check_binding(&unbound, Some(ME)), Ok(()));
        let bound = verify_saved(
            format!(
                "{}\r\nbound_machine={}\r\nbound_on=2026-12-21\r\n",
                REAL, ME
            )
            .as_bytes(),
            &k,
        )
        .unwrap();
        assert_eq!(bound.bound_machine.as_deref(), Some(ME));
        assert_eq!(check_binding(&bound, Some(ME)), Ok(()));
        assert_eq!(
            check_binding(&bound, Some(OTHER)),
            Err(LicError::WrongMachine)
        );
        assert_eq!(check_binding(&bound, None), Err(LicError::NoMachineId));
        // junk in the trailer can not turn a bound file into a valid unbound one for a different key
        let junk =
            verify_saved(format!("{}\nbound_machine=nothex\n", REAL).as_bytes(), &k).unwrap();
        assert_eq!(junk.bound_machine, None);
    }

    #[test]
    fn urls_and_codes() {
        assert!(url_is_allowed(
            "https://api.pixel-pulse.dev/v1/licenses/activate"
        ));
        assert!(url_is_allowed("http://127.0.0.1:8080/x") && url_is_allowed("http://localhost/x"));
        assert!(
            !url_is_allowed("http://example.com/x")
                && !url_is_allowed("ftp://x")
                && !url_is_allowed("http://localhost.evil.com/x")
        );
        assert_eq!(
            clean_code(" F2721-6265C-B745D-9A814-4A7D5\n").as_deref(),
            Some("F2721-6265C-B745D-9A814-4A7D5")
        );
        assert!(
            clean_code("a\"b").is_none()
                && clean_code("").is_none()
                && clean_code(&"A".repeat(65)).is_none()
        );
    }
}
