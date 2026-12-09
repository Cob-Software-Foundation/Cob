//! The small `key=value` sidecar kept next to each dump (`<id>.meta`).

use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meta {
    pub id: String,
    pub kind: String, // signal | exception | panic
    pub version: String,
    pub os: String,
    pub arch: String,
    pub pid: u32,
    pub time: u64,
    pub signal: Option<i64>,
    pub code: Option<i64>,
    pub fault_addr: Option<u64>,
    pub note: String,
    pub attempts: u32,
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect()
}

impl Meta {
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let mut put = |k: &str, v: String| {
            s.push_str(k);
            s.push('=');
            s.push_str(&clean(&v));
            s.push('\n');
        };
        put("id", self.id.clone());
        put("kind", self.kind.clone());
        put("version", self.version.clone());
        put("os", self.os.clone());
        put("arch", self.arch.clone());
        put("pid", self.pid.to_string());
        put("time", self.time.to_string());
        if let Some(v) = self.signal {
            put("signal", v.to_string());
        }
        if let Some(v) = self.code {
            put("code", v.to_string());
        }
        if let Some(v) = self.fault_addr {
            put("fault_addr", format!("0x{:x}", v));
        }
        put("attempts", self.attempts.to_string());
        put("note", self.note.clone());
        s
    }

    pub fn parse(text: &str) -> Meta {
        let mut m = Meta::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "id" => m.id = v.to_string(),
                "kind" => m.kind = v.to_string(),
                "version" => m.version = v.to_string(),
                "os" => m.os = v.to_string(),
                "arch" => m.arch = v.to_string(),
                "pid" => m.pid = v.parse().unwrap_or(0),
                "time" => m.time = v.parse().unwrap_or(0),
                "signal" => m.signal = v.parse().ok(),
                "code" => m.code = v.parse().ok(),
                "fault_addr" => m.fault_addr = u64::from_str_radix(v.trim_start_matches("0x"), 16).ok(),
                "attempts" => m.attempts = v.parse().unwrap_or(0),
                "note" => m.note = v.to_string(),
                _ => {}
            }
        }
        m
    }

    pub fn load(path: &Path) -> Option<Meta> {
        std::fs::read_to_string(path).ok().map(|t| Meta::parse(&t))
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(path, self.to_text())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let m = Meta {
            id: "cob-1-2".into(),
            kind: "signal".into(),
            version: "1.0.0".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            pid: 2,
            time: 1,
            signal: Some(11),
            code: Some(1),
            fault_addr: Some(0xdead),
            note: "line one\nline two".into(),
            attempts: 3,
        };
        let back = Meta::parse(&m.to_text());
        assert_eq!(back.note, "line one line two");
        assert_eq!(back.fault_addr, Some(0xdead));
        assert_eq!(back.signal, Some(11));
        assert_eq!(back.attempts, 3);
    }
}
