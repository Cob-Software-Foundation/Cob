// Turns keys/drm_pubkeys.txt (the PUBLIC keys -- safe to commit; one
// "<key_id> <64 hex chars>" per line, '#' comments allowed) into a Rust table.
// A missing file gives an empty table, so cob_sign and the tests still build;
// an enterprise binary with no keys can't validate any license. A malformed
// line fails the build with a message (no panics: errors are returned).
use std::{env, fs, path::Path};

fn table(name: &str, rel: &str, what: &str, warn_if_missing: bool) -> Result<String, String> {
    let src = Path::new(rel);
    println!("cargo:rerun-if-changed={}", src.display());
    let mut out = format!("pub const {name}: &[(i32, [u8; 32])] = &[\n");
    if let Ok(text) = fs::read_to_string(src) {
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let at = n + 1;
            let mut it = line.split_whitespace();
            let id: i32 = it.next().and_then(|s| s.parse().ok()).ok_or_else(|| format!("{rel}:{at}: bad key id"))?;
            let hex = it.next().ok_or_else(|| format!("{rel}:{at}: missing key"))?;
            if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("{rel}:{at}: key must be 64 hex chars"));
            }
            let bytes: Vec<String> = (0..32).map(|i| format!("0x{}", &hex[2 * i..2 * i + 2])).collect();
            out.push_str(&format!("    ({id}, [{}]),\n", bytes.join(", ")));
        }
    } else if warn_if_missing {
        println!("cargo:warning={rel} not found: {what}");
    }
    out.push_str("];\n");
    Ok(out)
}

fn main() -> Result<(), String> {
    println!("cargo:rerun-if-changed=build.rs");
    let mut out = table("EMBEDDED_KEYS", "../../keys/drm_pubkeys.txt", "enterprise builds will reject every license (see ENTERPRISE.md)", true)?;
    // keys of the online activation server (standard Ed25519); optional
    out.push_str(&table("ACTIVATION_KEYS", "../../keys/activation_pubkeys.txt", "online activation is disabled in this build (see ENTERPRISE.md)", false)?);
    let out_dir = env::var("OUT_DIR").map_err(|e| format!("OUT_DIR is not set: {e}"))?;
    fs::write(Path::new(&out_dir).join("keys_gen.rs"), out).map_err(|e| format!("could not write keys_gen.rs: {e}"))
}
