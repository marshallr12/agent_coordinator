//! Hand-declared Win32 bindings and the small safe wrappers the checks share.
//!
//! The contained build is offline and dependency-free, so the fixture cannot
//! use `windows-sys`. Only the calls the checks need are declared.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::io;

pub type Handle = *mut c_void;
pub type Bool = i32;

pub const PROCESS_TERMINATE: u32 = 0x0001;
pub const PROCESS_VM_ALL: u32 = 0x0008 | 0x0010 | 0x0020;
pub const PROCESS_DUP_HANDLE: u32 = 0x0040;
pub const PROCESS_QUERY_LIMITED: u32 = 0x1000;
pub const TOKEN_QUERY: u32 = 0x0008;
pub const KEY_QUERY_VALUE: u32 = 0x0001;
pub const KEY_SET_VALUE: u32 = 0x0002;

#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn GetCurrentProcess() -> Handle;
    pub fn GetCurrentThreadId() -> u32;
    pub fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> Bool;
    pub fn OpenProcess(access: u32, inherit: Bool, pid: u32) -> Handle;
    pub fn CloseHandle(handle: Handle) -> Bool;
    pub fn ReadProcessMemory(
        process: Handle,
        address: *const c_void,
        buffer: *mut c_void,
        size: usize,
        read: *mut usize,
    ) -> Bool;
    pub fn IsProcessInJob(process: Handle, job: Handle, result: *mut Bool) -> Bool;
    pub fn ReadFile(
        file: Handle,
        buffer: *mut u8,
        length: u32,
        read: *mut u32,
        overlapped: *mut c_void,
    ) -> Bool;
    pub fn CreateNamedPipeW(
        name: *const u16,
        open_mode: u32,
        pipe_mode: u32,
        instances: u32,
        out_size: u32,
        in_size: u32,
        timeout: u32,
        security: *const c_void,
    ) -> Handle;
    pub fn CreateEventW(
        security: *const c_void,
        manual: Bool,
        initial: Bool,
        name: *const u16,
    ) -> Handle;
    pub fn OpenEventW(access: u32, inherit: Bool, name: *const u16) -> Handle;
    pub fn VirtualAlloc(address: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    pub fn LocalFree(memory: *mut c_void) -> *mut c_void;
    pub fn CreateProcessW(
        application: *const u16,
        command_line: *mut u16,
        process_security: *const c_void,
        thread_security: *const c_void,
        inherit: Bool,
        flags: u32,
        environment: *const c_void,
        directory: *const u16,
        startup: *const StartupInfo,
        information: *mut ProcessInformation,
    ) -> Bool;
    pub fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
    pub fn GetExitCodeProcess(process: Handle, code: *mut u32) -> Bool;
    pub fn TerminateProcess(process: Handle, code: u32) -> Bool;
    pub fn LoadLibraryW(name: *const u16) -> Handle;
    pub fn GetProcAddress(module: Handle, name: *const u8) -> *mut c_void;
    pub fn GetProcessId(process: Handle) -> u32;
    pub fn GetProcessIdOfThread(thread: Handle) -> u32;
    pub fn GetFileType(file: Handle) -> u32;
    pub fn GetFinalPathNameByHandleW(file: Handle, path: *mut u16, length: u32, flags: u32) -> u32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    pub fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> Bool;
    pub fn GetTokenInformation(
        token: Handle,
        class: u32,
        buffer: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> Bool;
    pub fn ConvertSidToStringSidW(sid: *const c_void, text: *mut *mut u16) -> Bool;
    pub fn RegQueryValueExW(
        key: Handle,
        name: *const u16,
        reserved: *mut u32,
        kind: *mut u32,
        data: *mut u8,
        length: *mut u32,
    ) -> u32;
    pub fn RegCloseKey(key: Handle) -> u32;
}

/// A counted UTF-16 string, as the native API takes names.
#[repr(C)]
pub struct UnicodeString {
    pub length: u16,
    pub maximum_length: u16,
    pub buffer: *const u16,
}

/// What a native open is told about the object it opens.
#[repr(C)]
pub struct ObjectAttributes {
    pub length: u32,
    pub root_directory: Handle,
    pub object_name: *const UnicodeString,
    pub attributes: u32,
    pub security_descriptor: *mut c_void,
    pub security_quality_of_service: *mut c_void,
}

/// Names are matched without regard to case, as the Win32 registry API does.
pub const OBJ_CASE_INSENSITIVE: u32 = 0x0040;

// Declared as `raw-dylib` so that the offline contained build needs no
// import library for ntdll.
#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    pub fn NtOpenKey(key: *mut Handle, access: u32, attributes: *const ObjectAttributes) -> i32;
    pub fn RtlNtStatusToDosError(status: i32) -> u32;
    pub fn RtlGetLastNtStatus() -> i32;
    pub fn NtClose(handle: Handle) -> i32;
    pub fn NtQueryInformationProcess(
        process: Handle,
        class: u32,
        information: *mut c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
    pub fn NtQueryObject(
        handle: Handle,
        class: u32,
        information: *mut c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
}

/// `STARTUPINFOW`: how a new process's first window and handles are set up.
/// The fixture only ever passes it zeroed, with its size.
#[repr(C)]
pub struct StartupInfo {
    pub size: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    position: [u32; 7],
    flags: u32,
    show_window: u16,
    reserved_bytes: u16,
    reserved_pointer: *mut u8,
    standard: [Handle; 3],
}

/// `PROCESS_INFORMATION`: the handles and ids of a created process.
#[repr(C)]
pub struct ProcessInformation {
    pub process: Handle,
    pub thread: Handle,
    pub process_id: u32,
    pub thread_id: u32,
}

/// Starts `application` with `command_line`, inheriting no handle and
/// with no window, in the caller's directory and environment. Returns the
/// new process and its first thread.
pub fn create_process(application: &[u16], command_line: &mut [u16]) -> io::Result<(Owned, Owned)> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // SAFETY: both structures are plain data for which all-zero is valid.
    let mut startup: StartupInfo = unsafe { std::mem::zeroed() };
    startup.size = size_of::<StartupInfo>() as u32;
    let mut information: ProcessInformation = unsafe { std::mem::zeroed() };
    let none = std::ptr::null();
    // SAFETY: both strings are NUL-terminated and outlive the call, and
    // `information` receives the handles.
    succeeded(unsafe {
        let (name, line) = (application.as_ptr(), command_line.as_mut_ptr());
        let flags = CREATE_NO_WINDOW;
        CreateProcessW(
            name,
            line,
            none,
            none,
            0,
            flags,
            none,
            none.cast(),
            &startup,
            &mut information,
        )
    })?;
    Ok((Owned(information.process), Owned(information.thread)))
}

/// Waits up to `milliseconds` for `process` and returns its exit code; a
/// process still running then is ended and reported as `u32::MAX`.
pub fn exit_code(process: &Owned, milliseconds: u32) -> u32 {
    let mut code = u32::MAX;
    // SAFETY: the handle is live for the borrow and `code` outlives the calls.
    unsafe {
        if WaitForSingleObject(process.0, milliseconds) != 0 {
            TerminateProcess(process.0, 1);
            return u32::MAX;
        }
        GetExitCodeProcess(process.0, &mut code);
    }
    code
}

/// Opens the registry key at the full native path `path` (such as
/// `\Registry\User\<SID>\Software`) with exactly `access`. Unlike a Win32
/// open relative to a predefined key, nothing above the key is opened
/// first: only the key's own access list is checked. A refusal keeps its
/// Win32 code (access denied is 5, a missing key 2).
pub fn open_native_key(path: &str, access: u32) -> io::Result<Handle> {
    let text: Vec<u16> = path.encode_utf16().collect();
    let bytes = u16::try_from(text.len() * 2).map_err(|_| io::Error::other("path too long"))?;
    let name = UnicodeString {
        length: bytes,
        maximum_length: bytes,
        buffer: text.as_ptr(),
    };
    let attributes = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: std::ptr::null_mut(),
        object_name: &name,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: std::ptr::null_mut(),
        security_quality_of_service: std::ptr::null_mut(),
    };
    let mut key: Handle = std::ptr::null_mut();
    // SAFETY: `name` and `text` outlive the call and `key` receives the handle.
    let code = unsafe { NtOpenKey(&mut key, access, &attributes) };
    if code < 0 {
        // SAFETY: a plain value argument.
        let error = unsafe { RtlNtStatusToDosError(code) };
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    Ok(key)
}

/// A kernel handle closed when dropped.
pub struct Owned(pub Handle);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful Win32 call and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// A null-terminated UTF-16 copy of `text` for a wide-character API.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Turns a Win32 `BOOL` into a result carrying the thread's last error.
pub fn succeeded(result: Bool) -> io::Result<()> {
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Wraps a returned handle; null and `INVALID_HANDLE_VALUE` both mean failure.
pub fn owned(handle: Handle) -> io::Result<Owned> {
    if handle.is_null() || handle as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(Owned(handle))
}

/// Turns a registry status code, which is returned rather than set, into a result.
pub fn status(code: u32) -> io::Result<()> {
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Ok(())
}

/// Opens another process with exactly the requested access.
pub fn open_process(access: u32, pid: u32) -> io::Result<Owned> {
    // SAFETY: plain value arguments; the returned handle is checked and owned.
    owned(unsafe { OpenProcess(access, 0, pid) })
}

/// Opens an existing named event for signalling.
pub fn open_event(name: &str) -> io::Result<Owned> {
    const EVENT_MODIFY_STATE_AND_SYNCHRONIZE: u32 = 0x0002 | 0x0010_0000;
    let name = wide(name);
    // SAFETY: `name` is a live null-terminated buffer for the duration of the call.
    owned(unsafe { OpenEventW(EVENT_MODIFY_STATE_AND_SYNCHRONIZE, 0, name.as_ptr()) })
}
