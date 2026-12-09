//! The Unix dump: a minidump container built from /proc/<pid> (Linux) and the
//! crash facts the hook passed along. The crashed process is still alive and
//! waiting for us, so /proc is complete. On macOS there is no /proc: the dump
//! then holds the system info, the exception and the Cob streams only.

use crate::minidump::*;
use crate::meta::Meta;
use std::io;
use std::path::Path;

pub struct Request {
    pub pid: u32,
    pub tid: Option<u32>,
    pub signal: Option<i64>,
    pub code: Option<i64>,
    pub fault_addr: Option<u64>,
    /// Raw `ucontext_t` bytes copied by the hook (may be empty).
    pub context: Vec<u8>,
    /// Panic message + backtrace, or empty.
    pub note: String,
}

fn read_proc(pid: u32, name: &str, limit: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut f = std::fs::File::open(format!("/proc/{}/{}", pid, name)).ok()?;
    let mut v = Vec::new();
    f.by_ref().take(limit as u64).read_to_end(&mut v).ok()?;
    Some(v)
}

fn thread_ids(pid: u32) -> Vec<u32> {
    let mut ids: Vec<u32> = std::fs::read_dir(format!("/proc/{}/task", pid))
        .map(|d| d.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect())
        .unwrap_or_default();
    ids.sort_unstable();
    ids
}

pub fn write_dump(path: &Path, req: &Request, meta: &Meta) -> io::Result<()> {
    let mut b = Builder::new(meta.time as u32);

    let osrel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let platform = if cfg!(target_os = "macos") { 0x8101 } else { 0x8201 };
    let ncpu = std::thread::available_parallelism().map(|n| n.get().min(255) as u8).unwrap_or(1);
    b.system_info(std::env::consts::ARCH, platform, osrel.trim(), ncpu);

    let mut tids = thread_ids(req.pid);
    if tids.is_empty() {
        tids = req.tid.into_iter().collect();
    }
    if !tids.is_empty() {
        b.thread_list(&tids);
    }

    if req.signal.is_some() || req.fault_addr.is_some() {
        let tid = req.tid.or_else(|| tids.first().copied()).unwrap_or(req.pid);
        b.exception(tid, req.signal.unwrap_or(0) as u32, req.code.unwrap_or(0) as u32, req.fault_addr.unwrap_or(0));
    }

    if let Some(maps) = read_proc(req.pid, "maps", 4 << 20) {
        let text = String::from_utf8_lossy(&maps).into_owned();
        let mods = modules_from_maps(&text);
        if !mods.is_empty() {
            b.module_list(&mods);
        }
        b.stream(STREAM_LINUX_MAPS, &maps);
    }
    if let Some(status) = read_proc(req.pid, "status", 64 << 10) {
        b.stream(STREAM_LINUX_PROC_STATUS, &status);
    }
    if let Some(cmd) = read_proc(req.pid, "cmdline", 64 << 10) {
        b.stream(STREAM_LINUX_CMD_LINE, &cmd);
    }

    if !req.context.is_empty() {
        b.stream(STREAM_COB_CONTEXT, &req.context);
    }
    if !req.note.is_empty() {
        b.stream(STREAM_COB_NOTE, req.note.as_bytes());
    }
    b.stream(STREAM_COB_META, meta.to_text().as_bytes());

    let tmp = path.with_extension("part");
    std::fs::write(&tmp, b.finish())?;
    std::fs::rename(&tmp, path)
}
