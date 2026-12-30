//! Transactional "Save as" for edited documents.
//!
//! The destination is written to an exclusive temporary file in the same
//! directory, validated, and then published with a single Win32 move. The
//! original file and every protected path are never opened for writing, never
//! deleted, and never replaced by an alias, hard link, junction or symlink.

use crate::engine::{Cancellation, PdfDocument, PdfError};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_SAVED_BYTES: u64 = 256 * 1024 * 1024;

static NONCE: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
mod file_id {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    type Handle = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) struct FileIdInfo {
        volume_serial: u64,
        file_id: [u8; 16],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            file: Handle,
            info_class: u32,
            info: *mut c_void,
            size: u32,
        ) -> i32;
    }

    fn identity(path: &Path) -> Option<FileIdInfo> {
        identity_file(&File::open(path).ok()?)
    }

    pub(crate) fn identity_file(file: &File) -> Option<FileIdInfo> {
        let mut info = FileIdInfo {
            volume_serial: 0,
            file_id: [0; 16],
        };
        // SAFETY: documented kernel32 call with a live file handle and a
        // correctly sized FileIdInfo buffer.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle() as Handle,
                18, // FileIdInfo
                (&raw mut info).cast(),
                std::mem::size_of::<FileIdInfo>() as u32,
            )
        };
        (ok != 0).then_some(info)
    }

    pub fn matches_path(file: &File, path: &Path) -> bool {
        identity_file(file)
            .zip(identity(path))
            .is_some_and(|(a, b)| a == b)
    }

    pub fn same_existing(first: &Path, second: &Path) -> Option<bool> {
        Some(identity(first)? == identity(second)?)
    }
}

/// Resolves a path for comparison without requiring the leaf to exist.
fn normalized(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let cleaned: PathBuf = absolute
        .components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect();
    let parent = cleaned.parent();
    let resolved = parent
        .and_then(|dir| fs::canonicalize(dir).ok())
        .and_then(|dir| cleaned.file_name().map(|name| dir.join(name)))
        .unwrap_or(cleaned);
    PathBuf::from(resolved.to_string_lossy().to_lowercase())
}

/// True when both paths refer to the same file, including hard links,
/// junctions and symlinks. Works when either path does not exist yet.
pub fn same_file(first: &Path, second: &Path) -> bool {
    #[cfg(windows)]
    if let Some(same) = file_id::same_existing(first, second) {
        return same;
    }
    normalized(first) == normalized(second)
}

struct TempFile {
    path: PathBuf,
    file: File,
    armed: bool,
}

impl TempFile {
    fn new(directory: &Path, name: &str) -> Result<Self, PdfError> {
        let nonce = NONCE.fetch_add(1, Ordering::Relaxed);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = directory.join(format!(
            ".{name}.rspdf-{}-{stamp}-{nonce}.tmp",
            std::process::id()
        ));
        // `create_new` uses CREATE_NEW, so an existing file is never reused.
        use std::os::windows::fs::OpenOptionsExt;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(0xc001_0000) // GENERIC_READ | GENERIC_WRITE | DELETE
            .share_mode(1) // FILE_SHARE_READ
            .open(&path)
            .map_err(|error| PdfError::Access(format!("Cannot create save temporary: {error}")))?;
        Ok(Self {
            path,
            file,
            armed: true,
        })
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = discard_output(&self.file);
        }
    }
}

/// Opens an exclusive same-directory temporary with delete access for publication.
#[cfg(windows)]
pub fn reserve_output(path: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .access_mode(0x4001_0000)
        .share_mode(0)
        .open(path)
}

/// Publishes the verified file object itself, preserving a concurrent destination.
#[cfg(windows)]
fn publish_output(file: &File, to: &Path) -> std::io::Result<()> {
    use std::os::windows::{ffi::OsStrExt, io::AsRawHandle};

    #[repr(C)]
    struct Rename {
        replace: u32,
        directory: *mut std::ffi::c_void,
        name_bytes: u32,
        name: [u16; 1],
    }

    let target = std::path::absolute(to)?;
    let name: Vec<_> = target.as_os_str().encode_wide().collect();
    let name_bytes = name.len() * std::mem::size_of::<u16>();
    let length = (std::mem::offset_of!(Rename, name) + name_bytes + std::mem::size_of::<u16>())
        .max(std::mem::size_of::<Rename>());
    let mut storage = vec![0usize; length.div_ceil(std::mem::size_of::<usize>())];
    let info = storage.as_mut_ptr().cast::<Rename>();
    // SAFETY: the buffer is aligned and includes the full variable-length
    // name and its trailing NUL. The byte count excludes the terminator.
    unsafe {
        (*info).replace = 0;
        (*info).name_bytes = name_bytes as u32;
        std::ptr::copy_nonoverlapping(name.as_ptr(), (&raw mut (*info).name).cast(), name.len());
        set_output_info(file.as_raw_handle(), 3, info.cast(), length as u32)
    }
}

#[cfg(windows)]
pub fn discard_output(file: &File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    let mut delete = 1i32;
    // SAFETY: the handle owns the exclusive uncommitted file, and the value is a Win32 BOOL.
    unsafe { set_output_info(file.as_raw_handle(), 4, (&raw mut delete).cast(), 4) }
}

#[cfg(windows)]
unsafe fn set_output_info(
    handle: *mut std::ffi::c_void,
    class: u32,
    data: *mut std::ffi::c_void,
    len: u32,
) -> std::io::Result<()> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetFileInformationByHandle(
            file: *mut std::ffi::c_void,
            class: u32,
            data: *mut std::ffi::c_void,
            length: u32,
        ) -> i32;
    }
    // SAFETY: callers supply the live file handle and the matching information buffer.
    if unsafe { SetFileInformationByHandle(handle, class, data, len) } != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Pins every destination ancestor and rejects reparse points.
pub fn pin_output_directory(destination: &Path) -> Result<Vec<File>, PdfError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    let fail = |reason| PdfError::Access(format!("Cannot secure output directory: {reason}"));
    if destination
        .components()
        .any(|part| matches!(part, Component::ParentDir))
        || destination
            .file_name()
            .is_none_or(|name| name.to_string_lossy().contains(':'))
    {
        return Err(fail("invalid output path".to_owned()));
    }
    let absolute = std::path::absolute(destination).map_err(|error| fail(error.to_string()))?;
    let mut parts = absolute.components();
    if !matches!(parts.next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_)))
        || parts.next() != Some(Component::RootDir)
    {
        return Err(fail("expected a local drive path".to_owned()));
    }
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn GetVolumeInformationByHandleW(
            file: *mut std::ffi::c_void,
            name: *mut u16,
            name_len: u32,
            serial: *mut u32,
            component_len: *mut u32,
            flags: *mut u32,
            filesystem: *mut u16,
            filesystem_len: u32,
        ) -> i32;
    }
    let root: Vec<_> = absolute
        .ancestors()
        .last()
        .unwrap()
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    // SAFETY: the root is a NUL-terminated drive path.
    if !matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 6) {
        return Err(fail("expected a local storage volume".to_owned()));
    }
    let mut parents: Vec<_> = absolute.parent().unwrap().ancestors().collect();
    parents.reverse();
    let mut handles = Vec::with_capacity(parents.len());
    for parent in parents {
        let file = OpenOptions::new()
            .access_mode(0x81) // FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES
            .share_mode(3) // FILE_SHARE_READ | FILE_SHARE_WRITE, never FILE_SHARE_DELETE
            .custom_flags(0x0220_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
            .open(parent)
            .map_err(|error| fail(error.to_string()))?;
        let meta = file.metadata().map_err(|error| fail(error.to_string()))?;
        if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
            return Err(fail("reparse points are not supported".to_owned()));
        }
        handles.push(file);
    }
    use std::os::windows::io::AsRawHandle;
    let directory = handles.last().expect("absolute output has a parent");
    let mut filesystem = [0u16; 32];
    // SAFETY: directory stays open and filesystem is a writable UTF-16 buffer.
    let queried = unsafe {
        GetVolumeInformationByHandleW(
            directory.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            filesystem.as_mut_ptr(),
            filesystem.len() as u32,
        )
    };
    if queried == 0 {
        return Err(fail(std::io::Error::last_os_error().to_string()));
    }
    if filesystem
        .iter()
        .copied()
        .take_while(|&unit| unit != 0)
        .ne("NTFS".encode_utf16())
    {
        return Err(fail(
            "transactional output requires a local NTFS volume".to_owned(),
        ));
    }
    Ok(handles)
}

/// Atomic publication refuses replacement, including destinations created concurrently.
pub fn publish_new_output(file: &File, destination: &Path) -> Result<(), PdfError> {
    publish_output(file, destination).map_err(|error| {
        PdfError::Access(format!(
            "Cannot publish output without replacing another file: {error}"
        ))
    })
}

fn validate_pdf(mut file: &File) -> Result<(), PdfError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|error| PdfError::Access(format!("Cannot seek saved temporary: {error}")))?;
    let metadata = file
        .metadata()
        .map_err(|error| PdfError::Access(format!("Cannot inspect saved temporary: {error}")))?;
    if !metadata.is_file() || metadata.len() < 16 || metadata.len() > MAX_SAVED_BYTES {
        return Err(PdfError::InvalidDocument(
            "Saved copy has an unsupported size".into(),
        ));
    }
    let mut header = [0u8; 5];
    file.read_exact(&mut header)
        .map_err(|error| PdfError::Access(format!("Cannot read saved temporary: {error}")))?;
    if &header != b"%PDF-" {
        return Err(PdfError::InvalidDocument(
            "Saved copy is not a PDF document".into(),
        ));
    }
    let tail_len = metadata.len().min(2048) as usize;
    let start = metadata.len() - tail_len as u64;
    file.seek(SeekFrom::Start(start))
        .map_err(|error| PdfError::Access(format!("Cannot seek saved temporary: {error}")))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)
        .map_err(|error| PdfError::Access(format!("Cannot read saved temporary: {error}")))?;
    if !tail.windows(5).any(|window| window == b"%%EOF") {
        return Err(PdfError::InvalidDocument(
            "Saved copy has no PDF end marker".into(),
        ));
    }
    Ok(())
}

/// Saves the document to `destination` as a new PDF copy.
///
/// - `protected` lists open documents; the destination must not be any of them.
/// - Publication requires a new destination name, even if replacement was requested.
/// - The destination is replaced only after the new file is complete and
///   validated; the original file is never modified or deleted first.
pub fn save_copy(
    document: &mut dyn PdfDocument,
    destination: &Path,
    overwrite: bool,
    protected: &[PathBuf],
    cancel: &Cancellation,
) -> Result<(), PdfError> {
    save_copy_validated(document, destination, overwrite, protected, cancel, |_| {
        Ok(())
    })
}

/// Like [`save_copy`], but runs `validate` on the completed temporary file
/// before publishing it. The validator must reopen the file with the engine
/// and check page count, dimensions and rotations. A validation error leaves
/// the destination and any previous contents untouched.
pub fn save_copy_validated(
    document: &mut dyn PdfDocument,
    destination: &Path,
    overwrite: bool,
    protected: &[PathBuf],
    cancel: &Cancellation,
    validate: impl FnOnce(&Path) -> Result<(), PdfError>,
) -> Result<(), PdfError> {
    write_validated(
        destination,
        overwrite,
        protected,
        cancel,
        |path, _| validate(path),
        |writer, cancel| document.save_as_copy(writer, cancel),
    )
}

/// Writes a new PDF with `indices` using the same exclusive temporary,
/// validation and atomic publication rules as [`save_copy`].
pub fn extract_pages_validated(
    document: &mut dyn PdfDocument,
    indices: &[u32],
    destination: &Path,
    overwrite: bool,
    protected: &[PathBuf],
    cancel: &Cancellation,
    validate: impl FnOnce(&Path) -> Result<(), PdfError>,
) -> Result<(), PdfError> {
    write_validated(
        destination,
        overwrite,
        protected,
        cancel,
        |path, _| validate(path),
        |writer, cancel| document.extract_pages(indices, writer, cancel),
    )
}

/// Combines source pages using the same temporary, validation and atomic
/// publication rules as [`save_copy`].
pub fn combine_pages_validated<E: crate::engine::PdfEngine>(
    engine: &E,
    sources: &[(PathBuf, Vec<u32>)],
    destination: &Path,
    overwrite: bool,
    protected: &[PathBuf],
    cancel: &Cancellation,
    validate: impl FnOnce(&Path) -> Result<(), PdfError>,
) -> Result<(), PdfError> {
    write_validated(
        destination,
        overwrite,
        protected,
        cancel,
        |path, _| validate(path),
        |writer, cancel| engine.combine(sources, writer, cancel),
    )
}

/// Publishes generated bytes only after the validator approves the held file.
/// The validator must not resolve the temporary pathname or modify the file.
pub fn publish_pdf_validated(
    bytes: &[u8],
    destination: &Path,
    protected: &[PathBuf],
    cancel: &Cancellation,
    validate: impl FnOnce(&File) -> Result<(), PdfError>,
) -> Result<(), PdfError> {
    write_validated(
        destination,
        false,
        protected,
        cancel,
        |_, file| validate(file),
        |writer, _| {
            writer
                .write_all(bytes)
                .map_err(|error| PdfError::Access(error.to_string()))
        },
    )
}

pub(crate) use file_id::{FileIdInfo as FileIdentity, identity_file};

pub(crate) fn held_file_matches(file: &File, path: &Path) -> bool {
    file_id::matches_path(file, path)
}

/// Checks that `destination` is a safe, local output path and returns whether
/// it already exists. It does not create or modify any file.
pub fn validate_target(
    destination: &Path,
    overwrite: bool,
    protected: &[PathBuf],
) -> Result<bool, PdfError> {
    let raw = destination.to_string_lossy();
    if raw.is_empty() || raw.contains('\0') {
        return Err(PdfError::Access("Invalid save path".into()));
    }
    if raw.starts_with(r"\\") {
        return Err(PdfError::Access(
            "Saving to network paths is not allowed".into(),
        ));
    }
    for path in protected {
        if same_file(path, destination) {
            return Err(PdfError::Access(
                "The destination is an open document or a protected file".into(),
            ));
        }
    }
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        return Err(PdfError::Access(
            "The destination folder does not exist".into(),
        ));
    }
    destination
        .file_name()
        .ok_or_else(|| PdfError::Access("The destination has no file name".into()))?;
    let exists = destination.exists();
    if exists {
        if fs::metadata(destination).is_ok_and(|meta| meta.is_dir()) {
            return Err(PdfError::Access("The destination is a folder".into()));
        }
        if !overwrite {
            return Err(PdfError::Access(
                "The destination already exists; explicit overwrite is required".into(),
            ));
        }
    }
    Ok(exists)
}

fn write_validated(
    destination: &Path,
    overwrite: bool,
    protected: &[PathBuf],
    cancel: &Cancellation,
    validate: impl FnOnce(&Path, &File) -> Result<(), PdfError>,
    write: impl FnOnce(&mut dyn Write, &Cancellation) -> Result<(), PdfError>,
) -> Result<(), PdfError> {
    cancel.check()?;
    let _directories = pin_output_directory(destination)?;
    let exists = validate_target(destination, overwrite, protected)?;
    cancel.check()?;
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = destination
        .file_name()
        .ok_or_else(|| PdfError::Access("The destination has no file name".into()))?
        .to_string_lossy()
        .into_owned();
    let mut temp = TempFile::new(parent, &name)?;
    {
        let mut writer = std::io::BufWriter::new(&temp.file);
        let mut cancel_check = |bytes: usize| -> Result<(), PdfError> {
            if bytes as u64 > MAX_SAVED_BYTES {
                return Err(PdfError::Access("Saved PDF exceeds supported size".into()));
            }
            cancel.check()
        };
        let limited = LimitedWriter::new(&mut writer, &mut cancel_check);
        // `save_as_copy` receives the limited writer so cancellation and size
        // bounds are enforced while PDFium writes.
        let mut limited = limited;
        write(&mut limited, cancel)?;
        limited.finish()?;
        writer
            .flush()
            .map_err(|error| PdfError::Access(format!("Cannot flush saved copy: {error}")))?;
        writer
            .into_inner()
            .map_err(|error| PdfError::Access(format!("Cannot finish saved copy: {error}")))?
            .sync_all()
            .map_err(|error| PdfError::Access(format!("Cannot sync saved copy: {error}")))?;
    }
    cancel.check()?;
    validate_pdf(&temp.file)?;
    if !file_id::matches_path(&temp.file, &temp.path) {
        return Err(PdfError::Access(
            "Cannot verify the saved temporary identity".into(),
        ));
    }
    validate(&temp.path, &temp.file)?;
    cancel.check()?;
    if exists {
        return Err(PdfError::Access(
            "Cannot safely replace an existing PDF. Choose a new output file name.".into(),
        ));
    }
    publish_new_output(&temp.file, destination)?;
    temp.disarm();
    Ok(())
}

struct LimitedWriter<'a> {
    inner: &'a mut dyn Write,
    written: u64,
    cancel: &'a mut dyn FnMut(usize) -> Result<(), PdfError>,
}

impl<'a> LimitedWriter<'a> {
    fn new(
        inner: &'a mut dyn Write,
        cancel: &'a mut dyn FnMut(usize) -> Result<(), PdfError>,
    ) -> Self {
        Self {
            inner,
            written: 0,
            cancel,
        }
    }

    fn finish(self) -> Result<(), PdfError> {
        (self.cancel)(self.written as usize)
    }
}

impl Write for LimitedWriter<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if self.written.saturating_add(data.len() as u64) > MAX_SAVED_BYTES {
            return Err(std::io::Error::other("Saved PDF exceeds supported size"));
        }
        (self.cancel)(self.written.saturating_add(data.len() as u64) as usize)
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        let written = self.inner.write(data)?;
        self.written = self.written.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Capabilities, Frame, PdfDocument, PdfError};
    use std::sync::atomic::AtomicBool;

    struct FakeDoc {
        payload: Result<Vec<u8>, ()>,
        cancel_on_write: Option<std::sync::Arc<AtomicBool>>,
    }

    impl FakeDoc {
        fn ok() -> Self {
            Self {
                payload: Ok(b"%PDF-1.4\nsynthetic content\n%%EOF\n".to_vec()),
                cancel_on_write: None,
            }
        }
    }

    impl PdfDocument for FakeDoc {
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }

        fn page_count(&self) -> Option<u32> {
            Some(1)
        }

        fn render(&mut self, _page: u32, _cancel: &Cancellation) -> Result<Frame, PdfError> {
            Err(PdfError::Unsupported)
        }

        fn save_as_copy(
            &mut self,
            writer: &mut dyn Write,
            cancel: &Cancellation,
        ) -> Result<(), PdfError> {
            if let Some(flag) = &self.cancel_on_write {
                flag.store(true, Ordering::Relaxed);
                cancel.cancel();
            }
            let bytes = self
                .payload
                .as_ref()
                .map_err(|()| PdfError::Backend("save failed".into()))?;
            writer
                .write_all(bytes)
                .map_err(|error| PdfError::Access(error.to_string()))
        }
    }

    fn folder(name: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("rspdf-tx-{name}-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect()
    }

    #[test]
    fn file_identity_survives_writes_and_distinguishes_equal_length_files() {
        let dir = folder("file-id");
        let first = dir.join("first.pdf");
        let second = dir.join("second.pdf");
        let mut file = File::create_new(&first).unwrap();
        let empty_identity = identity_file(&file).unwrap();
        file.write_all(b"same length").unwrap();
        fs::write(&second, b"same length").unwrap();
        assert!(identity_file(&file).is_some_and(|identity| identity == empty_identity));
        assert!(held_file_matches(&file, &first));
        assert!(!held_file_matches(&file, &second));
        drop(file);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saves_new_copy_without_temporary_leftovers() {
        let dir = folder("new");
        let source = dir.join("source.pdf");
        fs::write(&source, b"%PDF-1.4\noriginal\n%%EOF\n").unwrap();
        let before = fs::read(&source).unwrap();
        let dest = dir.join("copy.pdf");
        let mut doc = FakeDoc::ok();
        let cancel = Cancellation::default();
        save_copy(
            &mut doc,
            &dest,
            false,
            std::slice::from_ref(&source),
            &cancel,
        )
        .unwrap();
        assert_eq!(fs::read(&dest).unwrap(), doc.payload.clone().unwrap());
        assert_eq!(fs::read(&source).unwrap(), before);
        assert!(leftovers(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refuses_existing_destination_and_preserves_it() {
        let dir = folder("exists");
        let dest = dir.join("target.pdf");
        fs::write(&dest, b"keep me").unwrap();
        let mut doc = FakeDoc::ok();
        let cancel = Cancellation::default();
        let error = save_copy(&mut doc, &dest, false, &[], &cancel).unwrap_err();
        assert!(matches!(error, PdfError::Access(_)), "{error}");
        assert_eq!(fs::read(&dest).unwrap(), b"keep me");
        assert!(leftovers(&dir).is_empty());

        let error = save_copy(&mut doc, &dest, true, &[], &cancel).unwrap_err();
        assert!(matches!(error, PdfError::Access(_)), "{error}");
        assert_eq!(fs::read(&dest).unwrap(), b"keep me");
        assert!(leftovers(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn denies_temporary_substitution_and_preserves_concurrent_output() {
        let dir = folder("concurrent");
        let destination = dir.join("target.pdf");
        let mut doc = FakeDoc::ok();
        let cancel = Cancellation::default();
        let err = save_copy_validated(&mut doc, &destination, true, &[], &cancel, |temporary| {
            let candidate = temporary.to_path_buf();
            let target = destination.clone();
            std::thread::spawn(move || {
                assert!(fs::remove_file(&candidate).is_err());
                assert!(fs::rename(&candidate, candidate.with_extension("moved")).is_err());
                assert!(OpenOptions::new().write(true).open(&candidate).is_err());
                fs::write(target, b"concurrent copy").unwrap();
            })
            .join()
            .unwrap();
            Ok(())
        })
        .unwrap_err();
        assert!(matches!(err, PdfError::Access(_)), "{err}");
        assert_eq!(fs::read(&destination).unwrap(), b"concurrent copy");
        assert!(leftovers(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn prevents_renaming_pinned_destination_ancestor() {
        let root = folder("pinned-ancestor");
        let parent = root.join("original");
        fs::create_dir(&parent).unwrap();
        let destination = parent.join("output.pdf");
        let pins = pin_output_directory(&destination).unwrap();
        assert!(fs::rename(&parent, root.join("displaced")).is_err());
        drop(pins);
        fs::rename(&parent, root.join("displaced")).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancellation_after_validation_deletes_only_owned_temporary() {
        let dir = folder("cancel-validated");
        let destination = dir.join("target.pdf");
        let unrelated = dir.join("unrelated.tmp");
        fs::write(&unrelated, b"keep").unwrap();
        let mut doc = FakeDoc::ok();
        let cancel = Cancellation::default();
        assert_eq!(
            save_copy_validated(&mut doc, &destination, false, &[], &cancel, |_| {
                cancel.cancel();
                Ok(())
            }),
            Err(PdfError::Cancelled)
        );
        assert!(!destination.exists());
        assert_eq!(fs::read(&unrelated).unwrap(), b"keep");
        fs::remove_file(unrelated).unwrap();
        assert!(leftovers(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refuses_protected_destination_by_path_and_hard_link() {
        let dir = folder("protect");
        let original = dir.join("original.pdf");
        fs::write(&original, b"%PDF-1.4\noriginal\n%%EOF\n").unwrap();
        let mut doc = FakeDoc::ok();
        let cancel = Cancellation::default();
        for destination in [original.clone(), dir.join("sub/../original.pdf")] {
            let error = save_copy(
                &mut doc,
                &destination,
                true,
                std::slice::from_ref(&original),
                &cancel,
            )
            .unwrap_err();
            assert!(matches!(error, PdfError::Access(_)), "{error}");
        }
        let alias = dir.join("alias.pdf");
        fs::hard_link(&original, &alias).unwrap();
        assert!(same_file(&original, &alias));
        let error = save_copy(
            &mut doc,
            &alias,
            true,
            std::slice::from_ref(&original),
            &cancel,
        )
        .unwrap_err();
        assert!(matches!(error, PdfError::Access(_)), "{error}");
        assert_eq!(fs::read(&original).unwrap(), b"%PDF-1.4\noriginal\n%%EOF\n");
        assert!(leftovers(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_save_keeps_existing_destination_and_cleans_temporary() {
        let dir = folder("failed");
        let dest = dir.join("target.pdf");
        fs::write(&dest, b"old copy").unwrap();
        let mut doc = FakeDoc {
            payload: Err(()),
            cancel_on_write: None,
        };
        let cancel = Cancellation::default();
        let error = save_copy(&mut doc, &dest, true, &[], &cancel).unwrap_err();
        assert!(matches!(error, PdfError::Backend(_)), "{error}");
        assert_eq!(fs::read(&dest).unwrap(), b"old copy");
        assert!(leftovers(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_invalid_pdf_output_and_never_publishes_it() {
        let dir = folder("invalid");
        let dest = dir.join("target.pdf");
        let mut doc = FakeDoc {
            payload: Ok(b"not a pdf at all".to_vec()),
            cancel_on_write: None,
        };
        let cancel = Cancellation::default();
        let error = save_copy(&mut doc, &dest, false, &[], &cancel).unwrap_err();
        assert!(matches!(error, PdfError::InvalidDocument(_)), "{error}");
        assert!(!dest.exists());
        assert!(leftovers(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancelled_save_does_not_create_destination_or_temporary() {
        let dir = folder("cancel");
        let dest = dir.join("target.pdf");
        let cancel = Cancellation::default();
        cancel.cancel();
        let mut doc = FakeDoc {
            payload: Ok(b"%PDF-1.4\nx\n%%EOF\n".to_vec()),
            cancel_on_write: None,
        };
        let error = save_copy(&mut doc, &dest, false, &[], &cancel).unwrap_err();
        assert_eq!(error, PdfError::Cancelled);
        assert!(!dest.exists());
        assert!(leftovers(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
