//! Embedded Windows OCR PowerShell helper.
//!
//! The script is compiled into the executable, written once per operation to a
//! fresh random directory with a restricted DACL, verified byte-for-byte, and
//! removed when the helper guard is dropped. No script is searched in PATH,
//! next to the executable, or in the repository.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const SCRIPT: &str = include_str!("../scripts/ocr-winrt.ps1");
static COUNTER: AtomicU64 = AtomicU64::new(0);

#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptGenRandom(
        algorithm: *mut std::ffi::c_void,
        buffer: *mut u8,
        length: u32,
        flags: u32,
    ) -> i32;
}

pub struct Helper {
    dir: PathBuf,
    script: PathBuf,
}

impl Helper {
    pub fn script(&self) -> &Path {
        &self.script
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.script);
        let _ = fs::remove_dir(&self.dir);
    }
}

fn random_hex() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    // SAFETY: buffer is writable for its declared length. Passing a null
    // algorithm handle with BCRYPT_USE_SYSTEM_PREFERRED_RNG (2) selects the
    // system RNG without owning a provider handle.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            0x0000_0002,
        )
    };
    if status != 0 {
        return Err(format!(
            "Cannot generate a temporary helper name (error {status})"
        ));
    }
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn powershell() -> Result<PathBuf, String> {
    let root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .ok_or_else(|| "Windows system directory is unavailable".to_owned())?;
    let path = PathBuf::from(root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    if path.is_file() {
        Ok(path)
    } else {
        Err("Windows PowerShell 5.1 was not found".into())
    }
}

pub fn materialize() -> Result<Helper, String> {
    let base = std::env::temp_dir();
    let mut created = None;
    for _ in 0..8 {
        let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!(
            "rspdf-ocr-{}-{}-{}",
            std::process::id(),
            sequence,
            random_hex()?
        );
        let dir = base.join(name);
        match fs::create_dir(&dir) {
            Ok(()) => {
                created = Some(dir);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(format!("Cannot create temporary OCR folder: {error}"));
            }
        }
    }
    let dir = created.ok_or_else(|| "Cannot allocate a temporary OCR folder".to_owned())?;
    let fail = |dir: &Path, script: Option<&Path>, message: String| {
        if let Some(script) = script {
            let _ = fs::remove_file(script);
        }
        let _ = fs::remove_dir(dir);
        message
    };
    if let Err(error) = crate::win::restrict_directory(&dir) {
        return Err(fail(&dir, None, error));
    }
    let script = dir.join("ocr-winrt.ps1");
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&script)
    {
        Ok(file) => file,
        Err(error) => {
            return Err(fail(
                &dir,
                None,
                format!("Cannot create temporary OCR helper: {error}"),
            ));
        }
    };
    if let Err(error) = file
        .write_all(SCRIPT.as_bytes())
        .and_then(|()| file.sync_all())
    {
        drop(file);
        return Err(fail(
            &dir,
            Some(&script),
            format!("Cannot write temporary OCR helper: {error}"),
        ));
    }
    drop(file);
    // Verify the exact bytes after closing the file, before PowerShell starts.
    let mut written = Vec::new();
    let verified = File::open(&script)
        .and_then(|mut file| file.read_to_end(&mut written))
        .is_ok()
        && written == SCRIPT.as_bytes();
    if !verified {
        return Err(fail(
            &dir,
            Some(&script),
            "Temporary OCR helper failed integrity verification".into(),
        ));
    }
    Ok(Helper { dir, script })
}
