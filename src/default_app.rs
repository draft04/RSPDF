//! Default PDF reader command.
//!
//! The command reports the effective `.pdf` handler through the Windows
//! association API and opens Windows Settings so the user confirms the
//! change. RSPDF never writes `UserChoice` or changes associations silently.

use crate::wide;
use crate::win::*;
use std::{path::Path, path::PathBuf};

/// Command id for File -> Set as default PDF reader.
pub const CMD_SET_DEFAULT: usize = 436;

const ASSOCF_NONE: u32 = 0;
const ASSOCSTR_EXECUTABLE: u32 = 2;
const MB_YESNO: u32 = 0x4;
const MB_ICONINFORMATION: u32 = 0x40;
const IDYES: i32 = 6;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> H;
    fn GetProcAddress(module: *mut std::ffi::c_void, name: *const u8) -> *const std::ffi::c_void;
}

type AssocQueryStringW = unsafe extern "system" fn(
    flags: u32,
    kind: u32,
    association: *const u16,
    extra: *const u16,
    output: *mut u16,
    length: *mut u32,
) -> i32;

/// Resolve `AssocQueryStringW` from the system library at runtime so the
/// GNU toolchain does not need an import library for `shlwapi`.
fn assoc_query_string(
    flags: u32,
    kind: u32,
    association: *const u16,
    extra: *const u16,
    output: *mut u16,
    length: *mut u32,
) -> i32 {
    let library = wide("shlwapi.dll");
    // SAFETY: documented loader calls with fixed names. The function pointer
    // has the documented signature and remains valid while the module is loaded.
    unsafe {
        let module = LoadLibraryW(library.as_ptr());
        if module == 0 {
            return -1;
        }
        let address = GetProcAddress(
            module as *mut std::ffi::c_void,
            c"AssocQueryStringW".as_ptr().cast(),
        );
        if address.is_null() {
            return -1;
        }
        let function: AssocQueryStringW = std::mem::transmute(address);
        function(flags, kind, association, extra, output, length)
    }
}

#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBoxW(owner: H, text: *const u16, caption: *const u16, kind: u32) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        owner: H,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show: i32,
    ) -> H;
}

/// Return the executable Windows resolves for opening a `.pdf` file.
pub fn effective_handler() -> Option<PathBuf> {
    let association = wide(".pdf");
    let extra = wide("open");
    let mut length = 0u32;
    // SAFETY: documented size query with fixed strings and a null buffer.
    let needed = assoc_query_string(
        ASSOCF_NONE,
        ASSOCSTR_EXECUTABLE,
        association.as_ptr(),
        extra.as_ptr(),
        std::ptr::null_mut(),
        &mut length,
    );
    if needed < 0 || length == 0 {
        return None;
    }
    let mut buffer = vec![0u16; length as usize];
    // SAFETY: the buffer holds `length` UTF-16 units as reported above.
    let result = assoc_query_string(
        ASSOCF_NONE,
        ASSOCSTR_EXECUTABLE,
        association.as_ptr(),
        extra.as_ptr(),
        buffer.as_mut_ptr(),
        &mut length,
    );
    if result < 0 {
        return None;
    }
    let end = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    if end == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buffer[..end])))
}

fn normalized(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.strip_prefix("\\\\?\\").unwrap_or(&text).to_lowercase()
}

/// Compare a handler path with the running executable.
pub fn matches_current(handler: &Path) -> bool {
    std::env::current_exe().is_ok_and(|current| normalized(&current) == normalized(handler))
}

/// True when Windows resolves `.pdf` to this executable.
pub fn is_default() -> bool {
    effective_handler().is_some_and(|handler| matches_current(&handler))
}

fn open_settings(owner: H) -> bool {
    let operation = wide("open");
    let target = wide("ms-settings:defaultapps");
    // SAFETY: fixed URI and terminated strings; no shell concatenation.
    let result = unsafe {
        ShellExecuteW(
            owner,
            operation.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    result > 32
}

/// Report the effective association and offer to open Windows Settings.
pub fn open_command(owner: H, english: bool) {
    let already_default = is_default();
    let message = match (already_default, english) {
        (true, false) => {
            "RSPDF ya es el lector PDF predeterminado.\n\n¿Abrir Configuración de Windows?"
        }
        (true, true) => "RSPDF is already the default PDF reader.\n\nOpen Windows Settings?",
        (false, false) => {
            "RSPDF no es el lector PDF predeterminado actual.\n\nWindows pide que el usuario confirme el cambio. ¿Abrir Configuración de Windows para establecer RSPDF como lector predeterminado?"
        }
        (false, true) => {
            "RSPDF is not the current default PDF reader.\n\nWindows requires the user to confirm the change. Open Windows Settings to set RSPDF as the default reader?"
        }
    };
    let text = wide(message);
    let caption = wide(if english {
        "Set as default PDF reader"
    } else {
        "Establecer como lector PDF predeterminado"
    });
    // SAFETY: the owner is the live reader window; strings are terminated.
    let choice = unsafe {
        MessageBoxW(
            owner,
            text.as_ptr(),
            caption.as_ptr(),
            MB_YESNO | MB_ICONINFORMATION,
        )
    };
    if choice == IDYES {
        open_settings(owner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handler_comparison_ignores_case_and_verbatim_prefix() {
        assert_eq!(
            normalized(Path::new("\\\\?\\C:\\Program Files\\RSPDF\\RSPDF.EXE")),
            normalized(Path::new("c:\\program files\\rspdf\\rspdf.exe"))
        );
    }
}
