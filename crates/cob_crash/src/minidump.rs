//! A small, dependency-free writer for the Windows minidump container format
//! ("MDMP"), used for the Unix dumps. (On Windows the OS writes the dump itself:
//! see `win_dump.rs`.)
//!
//! What goes in is deliberately limited: system info, the exception, the thread
//! ids, the loaded-module list (built from /proc/<pid>/maps), the Breakpad Linux
//! extension streams for maps / status / command line, and three Cob streams
//! (raw crash context, a note such as a panic message + backtrace, and the
//! metadata). **No program memory is written**, so no program data, no SQLite
//! contents and no heap leave the machine.
//!
//! Limitation, on purpose: the CPU registers are stored raw in the Cob context
//! stream, not as the standard per-architecture CONTEXT record, so a generic
//! stackwalker reads the exception, modules and threads but cannot unwind a stack.

pub const STREAM_THREAD_LIST: u32 = 3;
pub const STREAM_MODULE_LIST: u32 = 4;
pub const STREAM_EXCEPTION: u32 = 6;
pub const STREAM_SYSTEM_INFO: u32 = 7;
pub const STREAM_LINUX_PROC_STATUS: u32 = 0x4767_0004;
pub const STREAM_LINUX_CMD_LINE: u32 = 0x4767_0006;
pub const STREAM_LINUX_MAPS: u32 = 0x4767_0008;
/// Cob extension streams ("COB" + n).
pub const STREAM_COB_CONTEXT: u32 = 0x434F_4201;
pub const STREAM_COB_NOTE: u32 = 0x434F_4202;
pub const STREAM_COB_META: u32 = 0x434F_4203;

const MAX_STREAMS: usize = 16;
const HEADER_LEN: usize = 32;
const DIR_ENTRY_LEN: usize = 12;

pub struct Builder {
    buf: Vec<u8>,
    dir: Vec<(u32, u32, u32)>, // type, size, rva
    time: u32,
}

fn le32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn le64(v: &mut Vec<u8>, x: u64) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn le16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}

impl Builder {
    pub fn new(time: u32) -> Builder {
        Builder { buf: vec![0; HEADER_LEN + MAX_STREAMS * DIR_ENTRY_LEN], dir: Vec::new(), time }
    }

    fn align(&mut self) {
        while self.buf.len() % 4 != 0 {
            self.buf.push(0);
        }
    }

    /// Appends raw bytes and returns (size, rva).
    fn put(&mut self, data: &[u8]) -> (u32, u32) {
        self.align();
        let rva = self.buf.len() as u32;
        self.buf.extend_from_slice(data);
        (data.len() as u32, rva)
    }

    /// A MINIDUMP_STRING (u32 byte length, UTF-16LE, NUL); returns its rva.
    fn put_string(&mut self, s: &str) -> u32 {
        let units: Vec<u16> = s.encode_utf16().collect();
        let mut b = Vec::new();
        le32(&mut b, (units.len() * 2) as u32);
        for u in &units {
            le16(&mut b, *u);
        }
        le16(&mut b, 0);
        self.put(&b).1
    }

    /// Adds a stream. Streams past MAX_STREAMS are dropped (never the case here).
    pub fn stream(&mut self, ty: u32, data: &[u8]) {
        if self.dir.len() >= MAX_STREAMS {
            return;
        }
        let (size, rva) = self.put(data);
        self.dir.push((ty, size, rva));
    }

    /// MINIDUMP_SYSTEM_INFO. `os_version` = "major.minor.patch..." (best effort).
    pub fn system_info(&mut self, arch: &str, platform_id: u32, os_version: &str, ncpu: u8) {
        let csd = self.put_string(os_version);
        let arch_id: u16 = match arch {
            "x86" => 0,
            "arm" => 5,
            "x86_64" => 9,
            "aarch64" => 12,
            _ => 0xffff,
        };
        let mut nums = os_version.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).map(|p| p.parse::<u32>().unwrap_or(0));
        let (major, minor, build) = (nums.next().unwrap_or(0), nums.next().unwrap_or(0), nums.next().unwrap_or(0));
        let mut b = Vec::new();
        le16(&mut b, arch_id);
        le16(&mut b, 0); // processor level
        le16(&mut b, 0); // processor revision
        b.push(ncpu);
        b.push(0); // product type
        le32(&mut b, major);
        le32(&mut b, minor);
        le32(&mut b, build);
        le32(&mut b, platform_id);
        le32(&mut b, csd);
        le16(&mut b, 0); // suite mask
        le16(&mut b, 0); // reserved
        b.extend_from_slice(&[0u8; 24]); // CPU information union
        debug_assert_eq!(b.len(), 56);
        self.stream(STREAM_SYSTEM_INFO, &b);
    }

    /// MINIDUMP_EXCEPTION_STREAM without a CPU context.
    pub fn exception(&mut self, thread_id: u32, code: u32, flags: u32, address: u64) {
        let mut b = Vec::new();
        le32(&mut b, thread_id);
        le32(&mut b, 0); // alignment
        le32(&mut b, code);
        le32(&mut b, flags);
        le64(&mut b, 0); // chained record
        le64(&mut b, address);
        le32(&mut b, 0); // parameter count
        le32(&mut b, 0); // unused
        b.extend_from_slice(&[0u8; 15 * 8]); // information[15]
        le32(&mut b, 0); // thread context size
        le32(&mut b, 0); // thread context rva
        debug_assert_eq!(b.len(), 168);
        self.stream(STREAM_EXCEPTION, &b);
    }

    /// MINIDUMP_THREAD_LIST with only the ids filled in.
    pub fn thread_list(&mut self, ids: &[u32]) {
        let mut b = Vec::new();
        le32(&mut b, ids.len() as u32);
        for id in ids {
            le32(&mut b, *id);
            b.extend_from_slice(&[0u8; 44]); // the other MINIDUMP_THREAD fields
        }
        self.stream(STREAM_THREAD_LIST, &b);
    }

    /// MINIDUMP_MODULE_LIST from (base, size, path).
    pub fn module_list(&mut self, mods: &[(u64, u32, String)]) {
        let name_rvas: Vec<u32> = mods.iter().map(|m| self.put_string(&m.2)).collect();
        let mut b = Vec::new();
        le32(&mut b, mods.len() as u32);
        for (m, name) in mods.iter().zip(name_rvas) {
            le64(&mut b, m.0);
            le32(&mut b, m.1);
            le32(&mut b, 0); // checksum
            le32(&mut b, 0); // time/date stamp
            le32(&mut b, name);
            b.extend_from_slice(&[0u8; 52]); // VS_FIXEDFILEINFO
            b.extend_from_slice(&[0u8; 8]); // CodeView record
            b.extend_from_slice(&[0u8; 8]); // misc record
            b.extend_from_slice(&[0u8; 16]); // reserved
        }
        self.stream(STREAM_MODULE_LIST, &b);
    }

    pub fn finish(mut self) -> Vec<u8> {
        let n = self.dir.len();
        let dir_rva = HEADER_LEN as u32;
        let mut head = Vec::new();
        le32(&mut head, 0x504d_444d); // "MDMP"
        le32(&mut head, 0xa793); // version
        le32(&mut head, n as u32);
        le32(&mut head, dir_rva);
        le32(&mut head, 0); // checksum
        le32(&mut head, self.time);
        le64(&mut head, 0); // flags: MiniDumpNormal
        self.buf[..HEADER_LEN].copy_from_slice(&head);
        for (i, (ty, size, rva)) in self.dir.iter().enumerate() {
            let mut e = Vec::new();
            le32(&mut e, *ty);
            le32(&mut e, *size);
            le32(&mut e, *rva);
            let at = HEADER_LEN + i * DIR_ENTRY_LEN;
            self.buf[at..at + DIR_ENTRY_LEN].copy_from_slice(&e);
        }
        self.buf
    }
}

/// Groups /proc/<pid>/maps lines into modules: consecutive ranges of one file
/// (a path starting with '/') become one (base, size, path).
pub fn modules_from_maps(maps: &str) -> Vec<(u64, u32, String)> {
    let mut out: Vec<(u64, u64, String)> = Vec::new();
    for line in maps.lines() {
        let range = line.split_whitespace().next().unwrap_or("");
        let path = line.split_whitespace().nth(5).unwrap_or("");
        if !path.starts_with('/') {
            continue;
        }
        let Some((a, b)) = range.split_once('-') else { continue };
        let (Ok(start), Ok(end)) = (u64::from_str_radix(a, 16), u64::from_str_radix(b, 16)) else { continue };
        match out.iter_mut().find(|m| m.2 == path) {
            Some(m) => {
                m.0 = m.0.min(start);
                m.1 = m.1.max(end);
            }
            None => out.push((start, end, path.to_string())),
        }
    }
    out.into_iter().map(|(s, e, p)| (s, (e - s).min(u32::MAX as u64) as u32, p)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn header_and_directory_are_valid() {
        let mut b = Builder::new(1234);
        b.system_info("x86_64", 0x8201, "6.5.0-generic", 4);
        b.exception(77, 11, 1, 0xdead_beef);
        b.thread_list(&[77, 78]);
        b.module_list(&[(0x1000, 0x2000, "/usr/bin/cob".to_string())]);
        b.stream(STREAM_COB_NOTE, b"hello");
        let d = b.finish();
        assert_eq!(&d[0..4], b"MDMP");
        assert_eq!(u32_at(&d, 4) & 0xffff, 0xa793);
        assert_eq!(u32_at(&d, 8), 5); // five streams
        assert_eq!(u32_at(&d, 12), 32);
        assert_eq!(u32_at(&d, 20), 1234);
        // every directory entry points inside the file
        for i in 0..5 {
            let at = 32 + i * 12;
            let (size, rva) = (u32_at(&d, at + 4) as usize, u32_at(&d, at + 8) as usize);
            assert!(rva + size <= d.len(), "stream {} out of bounds", i);
        }
        // the system-info stream is the documented 56 bytes, the exception 168
        assert_eq!(u32_at(&d, 32 + 4), 56);
        assert_eq!(u32_at(&d, 32 + 12 + 4), 168);
        // the exception stream carries the thread id and the signal
        let exc_rva = u32_at(&d, 32 + 12 + 8) as usize;
        assert_eq!(u32_at(&d, exc_rva), 77);
        assert_eq!(u32_at(&d, exc_rva + 8), 11);
    }

    #[test]
    fn maps_become_modules() {
        let maps = "\
7f00-7f10 r-xp 00000000 08:01 1 /usr/bin/cob
7f10-7f20 rw-p 00010000 08:01 1 /usr/bin/cob
7f30-7f40 r-xp 00000000 08:01 2 /lib/libc.so.6
7ff0-8000 rw-p 00000000 00:00 0 [stack]
8000-8100 rw-p 00000000 00:00 0
";
        let m = modules_from_maps(maps);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0], (0x7f00, 0x20, "/usr/bin/cob".to_string()));
        assert_eq!(m[1].2, "/lib/libc.so.6");
    }
}
