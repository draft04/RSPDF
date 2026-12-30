//! Windows Job Object constraints for the PDFium auxiliary process.
//!
//! The job gives the owner three guarantees while it holds the handle:
//! - the auxiliary process is terminated when the owner closes the handle
//!   (including an owner crash),
//! - the auxiliary process cannot create secondary processes,
//! - committed memory is capped.
//!
//! It also launches the auxiliary with a restricted token (LUA and
//! DISABLE_MAX_PRIVILEGE). File ACL and network access are not restricted; see
//! docs/architecture/PDFIUM-PROCESS.md for the threat model.

use std::ffi::{OsStr, c_void};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::FromRawHandle;
use std::process::Child;

type Handle = *mut c_void;

const JOB_OBJECT_LIMIT_PROCESS_MEMORY: u32 = 0x0100;
const JOB_OBJECT_LIMIT_ACTIVE_PROCESS: u32 = 0x0008;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
/// Memory limit for the auxiliary process (512 MiB).
pub const AUXILIARY_MEMORY_LIMIT: usize = 512 * 1024 * 1024;

#[repr(C)]
struct IoCounters {
    read_operation_count: u64,
    write_operation_count: u64,
    other_operation_count: u64,
    read_transfer_count: u64,
    write_transfer_count: u64,
    other_transfer_count: u64,
}

#[repr(C)]
struct BasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
struct ExtendedLimitInformation {
    basic: BasicLimitInformation,
    io: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateProcessW(
        application: *const u16,
        command_line: *mut u16,
        process_attributes: *mut c_void,
        thread_attributes: *mut c_void,
        inherit_handles: i32,
        creation_flags: u32,
        environment: *mut c_void,
        current_directory: *const u16,
        startup_info: *mut c_void,
        process_information: *mut ProcessInformation,
    ) -> i32;
    fn DuplicateHandle(
        source_process: Handle,
        source: Handle,
        target_process: Handle,
        target: *mut Handle,
        access: u32,
        inherit: i32,
        options: u32,
    ) -> i32;
    fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> Handle;
    fn SetInformationJobObject(job: Handle, class: u32, info: *mut c_void, len: u32) -> i32;
    fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
    fn GetCurrentProcess() -> Handle;
    fn CreatePipe(read: *mut Handle, write: *mut Handle, attrs: *mut c_void, size: u32) -> i32;
    fn SetHandleInformation(handle: Handle, mask: u32, flags: u32) -> i32;
    fn InitializeProcThreadAttributeList(
        list: *mut c_void,
        count: u32,
        flags: u32,
        size: *mut usize,
    ) -> i32;
    fn UpdateProcThreadAttribute(
        list: *mut c_void,
        flags: u32,
        attribute: usize,
        value: *mut c_void,
        size: usize,
        previous: *mut c_void,
        return_size: *mut usize,
    ) -> i32;
    fn DeleteProcThreadAttributeList(list: *mut c_void);
    fn TerminateProcess(handle: Handle, code: u32) -> i32;
    fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn CreateRestrictedToken(
        existing: Handle,
        flags: u32,
        disable_sid_count: u32,
        disable_sids: *const c_void,
        delete_privilege_count: u32,
        delete_privileges: *const c_void,
        restrict_sid_count: u32,
        restrict_sids: *const c_void,
        token: *mut Handle,
    ) -> i32;
    fn CreateProcessAsUserW(
        token: Handle,
        application: *const u16,
        command_line: *mut u16,
        process_attributes: *mut c_void,
        thread_attributes: *mut c_void,
        inherit_handles: i32,
        creation_flags: u32,
        environment: *mut c_void,
        current_directory: *const u16,
        startup_info: *mut c_void,
        process_information: *mut ProcessInformation,
    ) -> i32;
}

const TOKEN_FOR_RESTRICTED_SPAWN: u32 = 0x000B;
const DISABLE_MAX_PRIVILEGE: u32 = 0x1;
const LUA_TOKEN: u32 = 0x4;
const HANDLE_FLAG_INHERIT: u32 = 0x1;
const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
const CREATE_SUSPENDED: u32 = 4;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
const STARTF_USESTDHANDLES: u32 = 0x100;
const INFINITE: u32 = 0xFFFF_FFFF;

#[repr(C)]
struct StartupInfo {
    cb: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    x: u32,
    y: u32,
    x_size: u32,
    y_size: u32,
    x_chars: u32,
    y_chars: u32,
    fill_attribute: u32,
    flags: u32,
    show_window: u16,
    reserved2: u16,
    reserved2_ptr: *mut c_void,
    std_input: Handle,
    std_output: Handle,
    std_error: Handle,
}

#[repr(C)]
struct StartupInfoEx {
    startup: StartupInfo,
    attribute_list: *mut c_void,
}

#[repr(C)]
struct ProcessInformation {
    process: Handle,
    thread: Handle,
    process_id: u32,
    thread_id: u32,
}

/// A child started with a restricted token and only its two IPC pipe handles.
pub struct RestrictedChild {
    process: Option<usize>,
    pid: u32,
    primary_thread: Option<usize>,
    stdin: Option<File>,
    stdout: File,
}

impl RestrictedChild {
    pub fn id(&self) -> u32 {
        self.pid
    }

    pub fn raw_process(&self) -> Handle {
        self.process.unwrap_or(0) as Handle
    }

    pub fn grant_read_file(&self, file: &File) -> io::Result<u64> {
        let mut remote = std::ptr::null_mut();
        // SAFETY: file and target process are live. The resulting handle is
        // owned by the target and cannot be used by the parent.
        let duplicated = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                file.as_raw_handle(),
                self.raw_process(),
                &mut remote,
                0x0012_0089,
                0,
                0,
            )
        };
        if duplicated == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(remote as usize as u64)
    }

    pub fn resume(&mut self) -> Result<(), String> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn ResumeThread(thread: Handle) -> u32;
        }
        let Some(thread) = self.primary_thread.take() else {
            return Ok(());
        };
        // SAFETY: this struct exclusively owns the suspended primary thread handle.
        unsafe {
            let thread = thread as Handle;
            let result = ResumeThread(thread);
            let error = (result == u32::MAX).then(io::Error::last_os_error);
            CloseHandle(thread);
            error.map_or(Ok(()), |error| Err(format!("ResumeThread failed: {error}")))
        }
    }

    pub(crate) fn close_input(&mut self) {
        self.stdin.take();
    }

    pub(crate) fn successful_exit(&self) -> bool {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetExitCodeProcess(process: Handle, code: *mut u32) -> i32;
        }
        let mut code = 1;
        // SAFETY: self holds the process until after this query.
        unsafe {
            WaitForSingleObject(self.raw_process(), INFINITE) == 0
                && GetExitCodeProcess(self.raw_process(), &mut code) != 0
                && code == 0
        }
    }

    pub(crate) fn abort_handle(&self) -> usize {
        self.raw_process() as usize
    }

    pub fn terminate_and_wait(&mut self) {
        if let Some(process) = self.process.take() {
            let handle = process as Handle;
            // SAFETY: the handle is owned by this struct and closed once.
            unsafe {
                TerminateProcess(handle, 1);
                WaitForSingleObject(handle, INFINITE);
                CloseHandle(handle);
            }
        }
    }
}

impl Drop for RestrictedChild {
    fn drop(&mut self) {
        if let Some(thread) = self.primary_thread.take() {
            self.terminate_and_wait();
            // SAFETY: this is the outstanding primary thread handle owned by self.
            unsafe { CloseHandle(thread as Handle) };
        }
        if let Some(process) = self.process.take() {
            // SAFETY: the handle is owned by this struct and closed once.
            unsafe {
                CloseHandle(process as Handle);
            }
        }
    }
}

impl io::Read for RestrictedChild {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stdout.read(buffer)
    }
}

impl io::Write for RestrictedChild {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.stdin
            .as_mut()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stdin
            .as_mut()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .flush()
    }
}

fn push_quoted(buffer: &mut Vec<u16>, value: &OsStr) -> Result<(), String> {
    let units: Vec<u16> = value.encode_wide().collect();
    if units.contains(&(b'"' as u16)) || units.contains(&0) {
        return Err("Unsafe quote or NUL in auxiliary command line".into());
    }
    buffer.push(b'"' as u16);
    buffer.extend(units);
    buffer.push(b'"' as u16);
    Ok(())
}

/// Refuses the handle-only worker mode outside a capability-free AppContainer.
pub fn verify_container_token() -> Result<(), String> {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetTokenInformation(
            token: Handle,
            class: u32,
            data: *mut c_void,
            size: u32,
            written: *mut u32,
        ) -> i32;
    }
    // SAFETY: query-only token, bounded writable buffers and no SID dereference.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), 8, &mut token) == 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        let mut is_container = 0u32;
        let mut length = 0;
        let identity =
            GetTokenInformation(token, 29, (&raw mut is_container).cast(), 4, &mut length);
        let mut groups = [0usize; 4];
        let capabilities = GetTokenInformation(
            token,
            30,
            groups.as_mut_ptr().cast(),
            std::mem::size_of_val(&groups) as u32,
            &mut length,
        );
        CloseHandle(token);
        if identity == 0 || capabilities == 0 || is_container != 1 || groups[0] != 0 {
            return Err("Expected a capability-free AppContainer token".into());
        }
    }
    Ok(())
}

/// Private staged binaries and a per-reader capability-free profile.
pub struct PortableContainer {
    pub(crate) exe: std::path::PathBuf,
    pub(crate) dll: std::path::PathBuf,
    pub(crate) profile: std::ffi::OsString,
    directory: Option<std::path::PathBuf>,
}

#[link(name = "userenv")]
unsafe extern "system" {
    fn CreateAppContainerProfile(
        name: *const u16,
        display: *const u16,
        description: *const u16,
        capabilities: Handle,
        count: u32,
        sid: *mut Handle,
    ) -> i32;
    fn DeleteAppContainerProfile(name: *const u16) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn ConvertSidToStringSidW(sid: Handle, text: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        text: *const u16,
        revision: u32,
        descriptor: *mut Handle,
        size: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateDirectoryW(path: *const u16, attributes: *mut SecurityAttributes) -> i32;
    fn LocalFree(memory: Handle) -> Handle;
}
#[repr(C)]
struct SecurityAttributes {
    size: u32,
    descriptor: Handle,
    inherit: i32,
}

fn nul_wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

impl PortableContainer {
    pub fn provision(exe: &std::path::Path, dll: &std::path::Path) -> Result<Self, String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let profile = format!(
            "RSPDF.{}.{time:X}.{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let directory = std::env::temp_dir().join(&profile);
        let name = nul_wide(OsStr::new(&profile));
        let mut sid = std::ptr::null_mut();
        // SAFETY: name is NUL terminated and the API owns the SID until returned.
        let status = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                name.as_ptr(),
                name.as_ptr(),
                std::ptr::null_mut(),
                0,
                &mut sid,
            )
        };
        if status != 0 {
            return Err(format!(
                "Cannot create the PDF isolation profile (HRESULT {status:#x})"
            ));
        }
        let mut stage = Self {
            exe: directory.join("rspdf.exe"),
            dll: directory.join("pdfium.dll"),
            profile: profile.into(),
            directory: None,
        };
        let created = private_runtime_directory(&directory, sid);
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn FreeSid(sid: Handle) -> Handle;
        }
        // SAFETY: sid belongs to this successful profile creation.
        unsafe { FreeSid(sid) };
        created?;
        stage.directory = Some(directory);
        for (source, target) in [(exe, &stage.exe), (dll, &stage.dll)] {
            let copy = || -> io::Result<()> {
                let mut source = File::open(source)?;
                let mut target = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(target)?;
                io::copy(&mut source, &mut target)?;
                Ok(())
            };
            copy().map_err(|error| format!("Cannot prepare the isolated PDF runtime: {error}"))?;
        }
        Ok(stage)
    }
}

fn private_runtime_directory(path: &std::path::Path, sid: Handle) -> Result<(), String> {
    let path = nul_wide(path.as_os_str());
    // SAFETY: sid is live, path NUL terminated and all API allocations are released.
    unsafe {
        let mut sid_string = std::ptr::null_mut();
        if ConvertSidToStringSidW(sid, &mut sid_string) == 0 {
            return Err(format!(
                "Cannot encode the PDF isolation SID: {}",
                io::Error::last_os_error()
            ));
        }
        let mut len = 0;
        while *sid_string.add(len) != 0 {
            len += 1;
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(sid_string, len));
        LocalFree(sid_string.cast());
        let sddl = format!("D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)(A;OICI;GRGX;;;{sid})");
        let sddl = nul_wide(OsStr::new(&sddl));
        let mut descriptor = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(format!(
                "Cannot define the PDF runtime DACL: {}",
                io::Error::last_os_error()
            ));
        }
        let mut attributes = SecurityAttributes {
            size: std::mem::size_of::<SecurityAttributes>() as u32,
            descriptor,
            inherit: 0,
        };
        let ok = CreateDirectoryW(path.as_ptr(), &mut attributes);
        let error = (ok == 0).then(io::Error::last_os_error);
        LocalFree(descriptor);
        error.map_or(Ok(()), |error| {
            Err(format!("Cannot create the isolated PDF runtime: {error}"))
        })
    }
}

impl Drop for PortableContainer {
    fn drop(&mut self) {
        if let Some(directory) = &self.directory {
            let _ = std::fs::remove_file(&self.exe);
            let _ = std::fs::remove_file(&self.dll);
            let _ = std::fs::remove_dir(directory);
        }
        let name = nul_wide(&self.profile);
        // SAFETY: only a profile successfully created by this instance is deleted.
        unsafe { DeleteAppContainerProfile(name.as_ptr()) };
    }
}

/// Starts an explicit AppContainer using a pre-provisioned local profile.
pub fn spawn_appcontainer(
    exe: &OsStr,
    dll: &OsStr,
    name: &OsStr,
) -> Result<RestrictedChild, String> {
    spawn_profile_args(
        exe,
        &[
            OsStr::new("--auxiliary"),
            OsStr::new("--container-ipc"),
            OsStr::new("--dll"),
            dll,
        ],
        name,
    )
}

/// # Safety
/// The caller keeps the process handle alive until the watchdog joins.
pub(crate) unsafe fn interrupt_process(handle: usize) {
    // SAFETY: the watchdog borrows the process lifetime as documented.
    unsafe { TerminateProcess(handle as Handle, 1) };
}

pub(crate) fn spawn_profile_args(
    exe: &OsStr,
    args: &[&OsStr],
    name: &OsStr,
) -> Result<RestrictedChild, String> {
    #[link(name = "userenv")]
    unsafe extern "system" {
        fn DeriveAppContainerSidFromAppContainerName(name: *const u16, sid: *mut Handle) -> i32;
    }
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn FreeSid(sid: Handle) -> Handle;
    }
    let mut name: Vec<_> = name.encode_wide().collect();
    if name.is_empty() || name.contains(&0) {
        return Err("Invalid AppContainer profile name".into());
    }
    name.push(0);
    let mut sid = std::ptr::null_mut();
    // SAFETY: name is NUL-terminated and sid receives a heap-allocated SID.
    let status = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
    if status != 0 || sid.is_null() {
        return Err(format!("Cannot derive AppContainer SID: {status:#x}"));
    }
    let result = spawn_suspended(exe, args, sid);
    // SAFETY: CreateProcess has returned and no longer references the SID.
    unsafe { FreeSid(sid) };
    result
}

#[repr(C)]
struct SecurityCapabilities {
    sid: Handle,
    capabilities: Handle,
    count: u32,
    reserved: u32,
}

/// Starts `exe --auxiliary --dll dll` with a restricted token, a handle-list
/// restricted inheritance set, and without a console window. The child keeps
/// the same user identity (so authorized documents remain readable) but all
/// privileges except SeChangeNotifyPrivilege are removed.
pub fn spawn_restricted(exe: &OsStr, dll: &OsStr) -> Result<RestrictedChild, String> {
    spawn_suspended(
        exe,
        &[OsStr::new("--auxiliary"), OsStr::new("--dll"), dll],
        std::ptr::null_mut(),
    )
}

/// Generic restricted-token launcher used by tests and IPC startup.
#[cfg(test)]
pub fn spawn_restricted_args(exe: &OsStr, args: &[&OsStr]) -> Result<RestrictedChild, String> {
    let mut child = spawn_suspended(exe, args, std::ptr::null_mut())?;
    if let Err(error) = child.resume() {
        child.terminate_and_wait();
        return Err(error);
    }
    Ok(child)
}

fn spawn_suspended(exe: &OsStr, args: &[&OsStr], sid: Handle) -> Result<RestrictedChild, String> {
    let application = nul_wide(exe);
    let working_directory = std::path::Path::new(exe)
        .parent()
        .filter(|path| path.is_absolute())
        .ok_or("Expected an absolute auxiliary executable path")?;
    let working_directory = nul_wide(working_directory.as_os_str());
    let mut command_line = Vec::new();
    push_quoted(&mut command_line, exe)?;
    for arg in args {
        command_line.push(b' ' as u16);
        push_quoted(&mut command_line, arg)?;
    }
    command_line.push(0);

    // SAFETY: all handles are created and closed in this function.
    unsafe {
        let mut restricted = std::ptr::null_mut();
        if sid.is_null() {
            let mut token = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_FOR_RESTRICTED_SPAWN, &mut token) == 0 {
                return Err(format!(
                    "OpenProcessToken failed: {}",
                    io::Error::last_os_error()
                ));
            }
            let created = CreateRestrictedToken(
                token,
                DISABLE_MAX_PRIVILEGE | LUA_TOKEN,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                &mut restricted,
            );
            CloseHandle(token);
            if created == 0 {
                return Err(format!(
                    "CreateRestrictedToken failed: {}",
                    io::Error::last_os_error()
                ));
            }
        }
        let close_token = || {
            if !restricted.is_null() {
                CloseHandle(restricted);
            }
        };
        let mut stdin_read = std::ptr::null_mut();
        let mut stdin_write = std::ptr::null_mut();
        let mut stdout_read = std::ptr::null_mut();
        let mut stdout_write = std::ptr::null_mut();
        let pipes_ok = CreatePipe(&mut stdin_read, &mut stdin_write, std::ptr::null_mut(), 0) != 0
            && CreatePipe(&mut stdout_read, &mut stdout_write, std::ptr::null_mut(), 0) != 0;
        if !pipes_ok {
            close_token();
            for handle in [stdin_read, stdin_write, stdout_read, stdout_write] {
                if !handle.is_null() {
                    CloseHandle(handle);
                }
            }
            return Err(format!("CreatePipe failed: {}", io::Error::last_os_error()));
        }
        let cleanup = |handles: [Handle; 4]| {
            for handle in handles {
                if !handle.is_null() {
                    CloseHandle(handle);
                }
            }
        };
        let nul = match OpenOptions::new().write(true).open("NUL") {
            Ok(file) => file,
            Err(error) => {
                cleanup([stdin_read, stdin_write, stdout_read, stdout_write]);
                close_token();
                return Err(format!("Cannot open NUL for auxiliary stderr: {error}"));
            }
        };
        let nul_handle = nul.as_raw_handle() as Handle;
        if SetHandleInformation(stdin_read, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == 0
            || SetHandleInformation(stdout_write, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == 0
            || SetHandleInformation(nul_handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == 0
        {
            cleanup([stdin_read, stdin_write, stdout_read, stdout_write]);
            close_token();
            return Err(format!(
                "SetHandleInformation failed: {}",
                io::Error::last_os_error()
            ));
        }

        let count = if sid.is_null() { 1 } else { 2 };
        let mut attribute_size = 0usize;
        InitializeProcThreadAttributeList(std::ptr::null_mut(), count, 0, &mut attribute_size);
        let mut attribute_buffer = vec![0u8; attribute_size.max(1)];
        let list = attribute_buffer.as_mut_ptr().cast::<c_void>();
        if InitializeProcThreadAttributeList(list, count, 0, &mut attribute_size) == 0 {
            cleanup([stdin_read, stdin_write, stdout_read, stdout_write]);
            close_token();
            return Err(format!(
                "InitializeProcThreadAttributeList failed: {}",
                io::Error::last_os_error()
            ));
        }
        let mut inherited = [stdin_read, stdout_write, nul_handle];
        let updated = UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            inherited.as_mut_ptr().cast(),
            std::mem::size_of_val(&inherited),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        let mut capabilities = SecurityCapabilities {
            sid,
            capabilities: std::ptr::null_mut(),
            count: 0,
            reserved: 0,
        };
        if updated == 0
            || (!sid.is_null()
                && UpdateProcThreadAttribute(
                    list,
                    0,
                    0x20009,
                    (&raw mut capabilities).cast(),
                    std::mem::size_of::<SecurityCapabilities>(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ) == 0)
        {
            DeleteProcThreadAttributeList(list);
            cleanup([stdin_read, stdin_write, stdout_read, stdout_write]);
            close_token();
            return Err(format!(
                "UpdateProcThreadAttribute failed: {}",
                io::Error::last_os_error()
            ));
        }

        let mut startup = StartupInfoEx {
            startup: StartupInfo {
                cb: std::mem::size_of::<StartupInfoEx>() as u32,
                reserved: std::ptr::null_mut(),
                desktop: std::ptr::null_mut(),
                title: std::ptr::null_mut(),
                x: 0,
                y: 0,
                x_size: 0,
                y_size: 0,
                x_chars: 0,
                y_chars: 0,
                fill_attribute: 0,
                flags: STARTF_USESTDHANDLES,
                show_window: 0,
                reserved2: 0,
                reserved2_ptr: std::ptr::null_mut(),
                std_input: stdin_read,
                std_output: stdout_write,
                std_error: nul_handle,
            },
            attribute_list: list,
        };
        let mut info = ProcessInformation {
            process: std::ptr::null_mut(),
            thread: std::ptr::null_mut(),
            process_id: 0,
            thread_id: 0,
        };
        crate::startup_trace::mark("aux_create_start");
        let launched = if sid.is_null() {
            CreateProcessAsUserW(
                restricted,
                std::ptr::null(),
                command_line.as_mut_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                1,
                CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED,
                std::ptr::null_mut(),
                std::ptr::null(),
                (&raw mut startup).cast(),
                &mut info,
            )
        } else {
            let mut environment = Vec::new();
            for key in [
                "APPDATA",
                "LOCALAPPDATA",
                "PROGRAMDATA",
                "SystemDrive",
                "SystemRoot",
                "USERPROFILE",
                "WINDIR",
            ] {
                if let Some(value) = std::env::var_os(key) {
                    environment.extend(key.encode_utf16());
                    environment.push(u16::from(b'='));
                    environment.extend(value.encode_wide());
                    environment.push(0);
                }
            }
            environment.push(0);
            CreateProcessW(
                application.as_ptr(),
                command_line.as_mut_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                1,
                CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | 0x400,
                environment.as_mut_ptr().cast(),
                working_directory.as_ptr(),
                (&raw mut startup).cast(),
                &mut info,
            )
        };
        crate::startup_trace::mark("aux_create_end");
        DeleteProcThreadAttributeList(list);
        close_token();
        // Parent keeps only its write-to-stdin and read-from-stdout ends.
        CloseHandle(stdin_read);
        CloseHandle(stdout_write);
        drop(nul);
        if launched == 0 {
            CloseHandle(stdin_write);
            CloseHandle(stdout_read);
            return Err(format!(
                "Auxiliary process creation failed: {}",
                io::Error::last_os_error()
            ));
        }
        Ok(RestrictedChild {
            process: Some(info.process as usize),
            pid: info.process_id,
            primary_thread: Some(info.thread as usize),
            stdin: Some(File::from_raw_handle(stdin_write as _)),
            stdout: File::from_raw_handle(stdout_read as _),
        })
    }
}

/// Owns a Job Object handle. Dropping it kills every process in the job.
pub struct ChildJob {
    // Stored as an integer so the handle can move between threads.
    handle: usize,
}

impl ChildJob {
    /// Creates a job with limits and assigns `child` to it. The child must not
    /// have spawned descendants before this call; the auxiliary blocks on its
    /// stdin until the first request, which the owner sends after assignment.
    pub fn attach(child: &Child) -> Result<Self, String> {
        // SAFETY: `child` owns a live process handle for the duration of the call.
        unsafe { Self::attach_process(child.as_raw_handle() as Handle) }
    }

    /// Assigns a process handle obtained from a custom spawn.
    ///
    /// # Safety
    /// `process` must be a live process handle with PROCESS_SET_QUOTA and
    /// PROCESS_TERMINATE access. The caller keeps ownership of the handle.
    pub unsafe fn attach_process(process: Handle) -> Result<Self, String> {
        // SAFETY: documented kernel32 call with no inputs; a null name creates
        // an anonymous job object.
        let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
        if handle.is_null() {
            return Err(format!(
                "CreateJobObjectW failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let job = Self {
            handle: handle as usize,
        };
        let limits = ExtendedLimitInformation {
            basic: BasicLimitInformation {
                per_process_user_time_limit: 0,
                per_job_user_time_limit: 0,
                limit_flags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                    | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                    | JOB_OBJECT_LIMIT_PROCESS_MEMORY,
                minimum_working_set_size: 0,
                maximum_working_set_size: 0,
                active_process_limit: 1,
                affinity: 0,
                priority_class: 0,
                scheduling_class: 0,
            },
            io: IoCounters {
                read_operation_count: 0,
                write_operation_count: 0,
                other_operation_count: 0,
                read_transfer_count: 0,
                write_transfer_count: 0,
                other_transfer_count: 0,
            },
            process_memory_limit: AUXILIARY_MEMORY_LIMIT,
            job_memory_limit: AUXILIARY_MEMORY_LIMIT,
            peak_process_memory_used: 0,
            peak_job_memory_used: 0,
        };
        // SAFETY: `job` is a valid job handle and `limits` has the documented
        // JOBOBJECT_EXTENDED_LIMIT_INFORMATION layout for the current target.
        let mut limits = limits;
        let configured = unsafe {
            SetInformationJobObject(
                job.raw(),
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                (&raw mut limits).cast(),
                std::mem::size_of::<ExtendedLimitInformation>() as u32,
            )
        };
        if configured == 0 {
            return Err(format!(
                "SetInformationJobObject failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: both handles are live; the child handle is owned by the caller.
        let assigned = unsafe { AssignProcessToJobObject(job.raw(), process) };
        if assigned == 0 {
            return Err(format!(
                "AssignProcessToJobObject failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(job)
    }

    fn raw(&self) -> Handle {
        self.handle as Handle
    }
}

impl Drop for ChildJob {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateJobObjectW and is closed once.
        // Closing the last handle terminates the auxiliary process.
        unsafe {
            CloseHandle(self.raw());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetTokenInformation(
            token: Handle,
            class: u32,
            data: *mut c_void,
            size: u32,
            used: *mut u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryInformationJobObject(
            job: Handle,
            class: u32,
            info: *mut c_void,
            size: u32,
            used: *mut u32,
        ) -> i32;
    }

    #[test]
    fn restricted_token_residual_file_and_loopback_access() {
        use std::io::Read;
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("local listener");
        let directory = std::env::temp_dir();
        let path = directory.join(format!("rspdf-sandbox-{}.txt", std::process::id()));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("synthetic file");
        use std::io::Write;
        file.write_all(b"synthetic probe")
            .expect("write synthetic content");
        drop(file);
        let source = path.to_string_lossy().replace('\'', "''");
        let script = format!(
            "Write-Output ('file=' + ([IO.File]::ReadAllText('{source}') -eq 'synthetic probe')); $s=[Net.Sockets.TcpClient]::new(); try {{$s.Connect('127.0.0.1',{}); Write-Output 'loopback=True'}} finally {{$s.Dispose()}}",
            listener.local_addr().expect("address").port()
        );
        let system = std::env::var_os("SystemRoot").expect("SystemRoot");
        let exe = std::path::PathBuf::from(system)
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let mut child = spawn_restricted_args(
            exe.as_os_str(),
            &[
                OsStr::new("-NoProfile"),
                OsStr::new("-NonInteractive"),
                OsStr::new("-Command"),
                OsStr::new(&script),
            ],
        )
        .expect("restricted probe");
        let mut output = String::new();
        let read = child.read_to_string(&mut output);
        child.terminate_and_wait();
        std::fs::remove_file(path).expect("clean synthetic file");
        read.expect("probe output");
        assert!(output.contains("file=True"), "{output}");
        assert!(output.contains("loopback=True"), "{output}");
        eprintln!("Residual access: synthetic user file and IPv4 loopback remain accessible");
    }

    #[test]
    fn restricted_token_strips_privileges_and_keeps_pipes() {
        use std::io::Read;
        let mut child = spawn_restricted_args(
            OsStr::new(r"C:\Windows\System32\cmd.exe"),
            &[
                OsStr::new("/c"),
                OsStr::new(r"C:\Windows\System32\whoami.exe"),
                OsStr::new("/priv"),
            ],
        )
        .expect("restricted cmd spawn");
        let mut restricted = 0u32;
        let mut used = 0;
        // SAFETY: the child is live and both outputs are writable DWORDs.
        unsafe {
            let mut token = std::ptr::null_mut();
            assert_ne!(OpenProcessToken(child.raw_process(), 8, &mut token), 0);
            let ok = GetTokenInformation(
                token,
                21,
                (&mut restricted as *mut u32).cast(),
                4,
                &mut used,
            );
            CloseHandle(token);
            assert_ne!(ok, 0);
        }
        assert!((1..=4).contains(&used));
        assert_ne!(restricted, 0);
        let mut bytes = Vec::new();
        child
            .read_to_end(&mut bytes)
            .expect("read restricted output");
        child.terminate_and_wait();
        let output = String::from_utf8_lossy(&bytes);
        assert!(
            output.contains("SeChangeNotifyPrivilege"),
            "unexpected whoami output: {output}"
        );
        assert!(
            !output.contains("SeDebugPrivilege"),
            "privileges were not restricted: {output}"
        );
    }

    #[test]
    fn job_limits_attached_process_and_kills_it_on_drop() {
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("ping available on Windows");
        {
            let job = ChildJob::attach(&child).expect("job object assignment");
            let mut info = std::mem::MaybeUninit::<ExtendedLimitInformation>::zeroed();
            // SAFETY: buffer matches the requested Job Object information class.
            let info = unsafe {
                assert_ne!(
                    QueryInformationJobObject(
                        job.handle as Handle,
                        JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                        info.as_mut_ptr().cast(),
                        std::mem::size_of::<ExtendedLimitInformation>() as u32,
                        std::ptr::null_mut(),
                    ),
                    0
                );
                info.assume_init()
            };
            assert_eq!(info.process_memory_limit, AUXILIARY_MEMORY_LIMIT);
            assert_eq!(info.basic.active_process_limit, 1);
            let limits = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            assert_eq!(info.basic.limit_flags & limits, limits);

            assert!(child.try_wait().expect("status").is_none());
            drop(job);
        }
        let started = std::time::Instant::now();
        let status = child.wait().expect("child exits after job close");
        // `ping -n 30` would run for about 29 seconds; closing the job handle
        // must end it promptly.
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(status.code().is_some());
    }
}
