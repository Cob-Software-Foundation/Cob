//! Settings, all from the environment (the same `COB_*` style as the rest of Cob).
//!
//!   COB_CRASH_REPORTS   off | ask (default) | on
//!   COB_CRASH_URL       where to POST the report (https only, except localhost)
//!   COB_CRASH_DIR       where dumps are kept until they are sent

use std::path::PathBuf;

pub const DEFAULT_URL: &str = "https://api.pixel-pulse.dev/v1/crashs";
pub const ENV_POLICY: &str = "COB_CRASH_REPORTS";
pub const ENV_URL: &str = "COB_CRASH_URL";
pub const ENV_DIR: &str = "COB_CRASH_DIR";

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Policy {
    Off,
    Ask,
    On,
}

pub fn parse_policy(s: &str) -> Policy {
    match s.trim().to_ascii_lowercase().as_str() {
        "off" | "0" | "false" | "no" | "never" => Policy::Off,
        "on" | "1" | "true" | "yes" | "always" => Policy::On,
        // "ask", empty and anything unrecognised: the safe choice
        _ => Policy::Ask,
    }
}

pub struct Config {
    pub policy: Policy,
    pub url: String,
    pub dir: PathBuf,
}

/// A dump travels over TLS. Plain http is accepted only for a local test server.
pub fn url_is_allowed(url: &str) -> bool {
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

impl Config {
    pub fn from_env() -> Config {
        let policy = std::env::var(ENV_POLICY).map(|v| parse_policy(&v)).unwrap_or(Policy::Ask);
        let url = match std::env::var(ENV_URL) {
            Ok(u) if !u.trim().is_empty() => u.trim().to_string(),
            _ => DEFAULT_URL.to_string(),
        };
        Config { policy, url, dir: crash_dir() }
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Where dumps wait until they have been sent (or the user declined).
pub fn crash_dir() -> PathBuf {
    if let Some(d) = env_path(ENV_DIR) {
        return d;
    }
    if cfg!(windows) {
        if let Some(base) = env_path("LOCALAPPDATA") {
            return base.join("Cob").join("crashes");
        }
    } else if cfg!(target_os = "macos") {
        if let Some(home) = env_path("HOME") {
            return home.join("Library").join("Caches").join("Cob").join("crashes");
        }
    } else {
        if let Some(x) = env_path("XDG_CACHE_HOME") {
            return x.join("cob").join("crashes");
        }
        if let Some(home) = env_path("HOME") {
            return home.join(".cache").join("cob").join("crashes");
        }
    }
    std::env::temp_dir().join("cob-crashes")
}

/// Creates the directory, readable by its owner only on Unix (a dump is private).
pub fn ensure_dir(dir: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_parsing() {
        assert_eq!(parse_policy("OFF"), Policy::Off);
        assert_eq!(parse_policy(" on "), Policy::On);
        assert_eq!(parse_policy("ask"), Policy::Ask);
        assert_eq!(parse_policy(""), Policy::Ask);
        assert_eq!(parse_policy("banana"), Policy::Ask);
    }

    #[test]
    fn url_rules() {
        assert!(url_is_allowed("https://api.pixel-pulse.dev/v1/crashs"));
        assert!(url_is_allowed("http://127.0.0.1:8080/v1/crashs"));
        assert!(url_is_allowed("http://localhost/x"));
        assert!(!url_is_allowed("http://api.pixel-pulse.dev/v1/crashs"));
        assert!(!url_is_allowed("http://localhost.evil.com/x"));
        assert!(!url_is_allowed("http://127.0.0.1@evil.com/x"));
        assert!(!url_is_allowed("ftp://x/y"));
    }
}
