// Turns keys/drm_pubkeys.txt (the PUBLIC keys -- safe to commit; one
// "<key_id> <64 hex chars>" per line, '#' comments allowed) into a Rust table.
// A missing file gives an empty table, so cob_sign and the tests still build;
// an enterprise binary with no keys can't validate any license.
use std::{env, fs, path::Path};

fn table(name: &str, rel: &str, what: &str, warn_if_missing: bool) -> String {
    let src = Path::new(rel);
    println!("cargo:rerun-if-changed={}", src.display());
    let mut out = format!("pub const {}: &[(i32, [u8; 32])] = &[\n", name);
    if let Ok(text) = fs::read_to_string(src) {
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut it = line.split_whitespace();
            let id: i32 = it.next().and_then(|s| s.parse().ok()).unwrap_or_else(|| panic!("{}:{}: bad key id", rel, n + 1));
            let hex = it.next().unwrap_or_else(|| panic!("{}:{}: missing key", rel, n + 1));
            assert!(hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()), "{}:{}: key must be 64 hex chars", rel, n + 1);
            let bytes: Vec<String> = (0..32).map(|i| format!("0x{}", &hex[2 * i..2 * i + 2])).collect();
            out.push_str(&format!("    ({}, [{}]),\n", id, bytes.join(", ")));
        }
    } else if warn_if_missing {
        println!("cargo:warning={} not found: {}", rel, what);
    }
    out.push_str("];\n");
    out
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let mut out = table("EMBEDDED_KEYS", "../../keys/drm_pubkeys.txt", "enterprise builds will reject every license (see ENTERPRISE.md)", true);
    // keys of the online activation server (standard Ed25519); optional
    out.push_str(&table("ACTIVATION_KEYS", "../../keys/activation_pubkeys.txt", "online activation is disabled in this build (see ENTERPRISE.md)", false));
    fs::write(Path::new(&env::var("OUT_DIR").unwrap()).join("keys_gen.rs"), out).unwrap();
}
