//! The Windows dump: a real minidump written by dbghelp's MiniDumpWriteDump,
//! called from THIS process about the crashed one (the officially recommended way:
//! a process that has just hit an unhandled exception must not write its own).
//! Dump type: normal + thread info + unloaded modules. No heap, so no program data.

use std::ffi::c_void;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

#[repr(C)]
struct MinidumpExceptionInformation {
    thread_id: u32,
    exception_pointers: *mut c_void,
    client_pointers: i32,
}

extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    fn CloseHandle(h: *mut c_void) -> i32;
}

#[link(name = "dbghelp")]
extern "system" {
    fn MiniDumpWriteDump(
        process: *mut c_void,
        pid: u32,
        file: *mut c_void,
        dump_type: u32,
        exception: *const MinidumpExceptionInformation,
        user_streams: *const c_void,
        callback: *const c_void,
    ) -> i32;
}

const PROCESS_VM_READ: u32 = 0x0010;
const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
const MINIDUMP_WITH_UNLOADED_MODULES: u32 = 0x0000_0020;
const MINIDUMP_WITH_THREAD_INFO: u32 = 0x0000_1000;

pub struct Request {
    pub pid: u32,
    pub tid: Option<u32>,
    /// Address of the EXCEPTION_POINTERS **in the crashed process**.
    pub exception_ptr: Option<u64>,
}

pub fn write_dump(path: &Path, req: &Request) -> io::Result<()> {
    let tmp = path.with_extension("part");
    let file = std::fs::File::create(&tmp)?;
    let process = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, req.pid) };
    if process.is_null() {
        let e = io::Error::last_os_error();
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let exc = match (req.tid, req.exception_ptr) {
        (Some(tid), Some(ptr)) if ptr != 0 => Some(MinidumpExceptionInformation {
            thread_id: tid,
            exception_pointers: ptr as usize as *mut c_void,
            client_pointers: 1, // the pointers are addresses in the other process
        }),
        _ => None,
    };
    let ok = unsafe {
        MiniDumpWriteDump(
            process,
            req.pid,
            file.as_raw_handle() as *mut c_void,
            MINIDUMP_WITH_THREAD_INFO | MINIDUMP_WITH_UNLOADED_MODULES,
            exc.as_ref().map_or(std::ptr::null(), |e| e as *const _),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    let err = io::Error::last_os_error();
    unsafe { CloseHandle(process) };
    drop(file);
    if ok == 0 {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    std::fs::rename(&tmp, path)
}
