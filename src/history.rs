//! Local recent-document history with versioned, bounded, transactional persistence.
use std::{
    ffi::{OsString, c_void},
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr::null_mut,
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_ENTRIES: usize = 30;
pub const MAX_FILE_BYTES: u64 = 512 * 1024;
const MAX_PATH_UNITS: usize = 2048;
const HEADER: &str = "rspdf-history-v1";
const LOCK_TIMEOUT_MS: u32 = 2000;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateMutexW(attributes: *mut c_void, owner: i32, name: *const u16) -> isize;
    fn WaitForSingleObject(handle: isize, milliseconds: u32) -> u32;
    fn ReleaseMutex(handle: isize) -> i32;
    fn CloseHandle(handle: isize) -> i32;
}

const WAIT_OBJECT_0: u32 = 0;
const WAIT_ABANDONED: u32 = 0x80;
const WAIT_TIMEOUT: u32 = 0x102;
const WAIT_FAILED: u32 = 0xFFFF_FFFF;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub last_opened: u64,
    pub page: u32,
    pub zoom: i32,
    pub size: u64,
    pub modified: u64,
}

impl Entry {
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy()
            .into_owned()
    }
}

/// Disabled by default so tests and `--no-history` never read or write files.
#[derive(Default)]
pub struct History {
    pub entries: Vec<Entry>,
    path: Option<PathBuf>,
}

impl History {
    /// `%LOCALAPPDATA%\RSPDF\history.conf` only when history is enabled.
    pub fn location(enabled: bool) -> Option<PathBuf> {
        if !enabled {
            return None;
        }
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        base.is_absolute()
            .then(|| base.join("RSPDF").join("history.conf"))
    }

    pub fn open(path: Option<PathBuf>) -> Self {
        let entries = path
            .as_deref()
            .and_then(|path| read_state(path).ok())
            .unwrap_or_default();
        Self { entries, path }
    }

    /// Creates an empty in-memory view without touching disk.
    pub fn lazy(path: Option<PathBuf>) -> Self {
        Self {
            entries: Vec::new(),
            path,
        }
    }

    pub fn enabled(&self) -> bool {
        self.path.is_some()
    }

    pub fn record_open(
        &mut self,
        path: &Path,
        page: u32,
        zoom: i32,
        size: u64,
        modified: u64,
        now: u64,
    ) -> io::Result<()> {
        if self.path.is_none() {
            return Ok(());
        }
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let entry = Entry {
            path,
            last_opened: now,
            page,
            zoom: sanitize_zoom(zoom),
            size,
            modified,
        };
        self.mutate(|entries| {
            entries.retain(|seen| !same_path(&seen.path, &entry.path));
            entries.insert(0, entry);
            entries.sort_by_key(|entry| std::cmp::Reverse(entry.last_opened));
            entries.truncate(MAX_ENTRIES);
            ((), true)
        })
    }

    /// Updates an existing entry without changing its position or timestamp.
    /// A removed entry is not recreated.
    pub fn update_progress(&mut self, path: &Path, page: u32, zoom: i32) -> io::Result<bool> {
        if self.path.is_none() {
            return Ok(false);
        }
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let zoom = sanitize_zoom(zoom);
        self.mutate(|entries| {
            let Some(entry) = entries
                .iter_mut()
                .find(|entry| same_path(&entry.path, &path))
            else {
                return (false, false);
            };
            if entry.page != page || entry.zoom != zoom {
                entry.page = page;
                entry.zoom = zoom;
                (true, true)
            } else {
                (true, false)
            }
        })
    }

    pub fn remove(&mut self, path: &Path) -> io::Result<bool> {
        if self.path.is_none() {
            return Ok(false);
        }
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        self.mutate(|entries| {
            let before = entries.len();
            entries.retain(|entry| !same_path(&entry.path, &path));
            let removed = entries.len() != before;
            (removed, removed)
        })
    }

    pub fn clear(&mut self) -> io::Result<()> {
        if self.path.is_none() {
            return Ok(());
        }
        self.mutate(|entries| {
            let changed = !entries.is_empty();
            entries.clear();
            ((), changed)
        })
    }

    /// Reads the current file under the cross-process lock, applies one change,
    /// and writes it atomically. Memory changes only after persistence succeeds.
    fn mutate<T>(&mut self, change: impl FnOnce(&mut Vec<Entry>) -> (T, bool)) -> io::Result<T> {
        let Some(path) = self.path.clone() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "history disabled",
            ));
        };
        let _lock = HistoryLock::acquire(&path)?;
        cleanup_stale_temps(&path);
        let mut entries = match inspect(&path)? {
            Stored::Missing => Vec::new(),
            Stored::Entries(entries) => entries,
            Stored::Oversized(len) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("history file exceeds {MAX_FILE_BYTES} bytes ({len})"),
                ));
            }
            Stored::Invalid(reason) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("history file cannot be recovered: {reason}"),
                ));
            }
        };
        let (value, changed) = change(&mut entries);
        entries.truncate(MAX_ENTRIES);
        if changed {
            write_atomic(&path, encode(&entries).as_bytes())?;
        }
        self.entries = entries;
        Ok(value)
    }
}

pub fn sanitize_zoom(zoom: i32) -> i32 {
    if zoom == -1 || zoom == 0 || (5..=400).contains(&zoom) {
        zoom
    } else {
        0
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Size and modification stamp used to warn about changed recent files.
pub fn stamp(metadata: &fs::Metadata) -> (u64, u64) {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    (metadata.len(), modified)
}

fn same_path(first: &Path, second: &Path) -> bool {
    first == second
        || first
            .to_string_lossy()
            .to_lowercase()
            .eq(&second.to_string_lossy().to_lowercase())
}

fn encode(entries: &[Entry]) -> String {
    let mut content = String::with_capacity(256);
    content.push_str(HEADER);
    content.push('\n');
    for entry in entries.iter().take(MAX_ENTRIES) {
        if let Some(path) = encode_path(&entry.path) {
            content.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{path}\n",
                entry.last_opened, entry.page, entry.zoom, entry.size, entry.modified
            ));
        }
    }
    content
}

fn encode_path(path: &Path) -> Option<String> {
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    if units.is_empty() || units.len() > MAX_PATH_UNITS || units.contains(&0) {
        return None;
    }
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(units.len() * 4);
    for unit in units {
        write!(&mut encoded, "{unit:04X}").ok()?;
    }
    Some(encoded)
}

fn parse_line(line: &str) -> Option<Entry> {
    if line.is_empty() {
        return None;
    }
    let mut parts = line.split('\t');
    let last_opened = parts.next()?.parse().ok()?;
    let page = parts.next()?.parse().ok()?;
    let zoom: i32 = parts.next()?.parse().ok()?;
    let size = parts.next()?.parse().ok()?;
    let modified = parts.next()?.parse().ok()?;
    let encoded = parts.next()?;
    if parts.next().is_some()
        || sanitize_zoom(zoom) != zoom
        || encoded.is_empty()
        || encoded.len() % 4 != 0
        || encoded.len() / 4 > MAX_PATH_UNITS
    {
        return None;
    }
    let mut units = Vec::with_capacity(encoded.len() / 4);
    for chunk in encoded.as_bytes().chunks(4) {
        let digits = std::str::from_utf8(chunk).ok()?;
        units.push(u16::from_str_radix(digits, 16).ok()?);
    }
    if units.contains(&0) {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(&units));
    path.is_absolute().then_some(Entry {
        path,
        last_opened,
        page,
        zoom,
        size,
        modified,
    })
}

fn parse_history(content: &str) -> Option<Vec<Entry>> {
    let mut lines = content.lines();
    if lines.next() != Some(HEADER) {
        return None;
    }
    let mut entries: Vec<Entry> = Vec::new();
    for line in lines {
        let Some(entry) = parse_line(line) else {
            continue;
        };
        if entries
            .iter()
            .any(|seen| same_path(&seen.path, &entry.path))
        {
            continue;
        }
        entries.push(entry);
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.last_opened));
    entries.truncate(MAX_ENTRIES);
    Some(entries)
}

/// Outcome of inspecting the history file without changing it.
enum Stored {
    Missing,
    Entries(Vec<Entry>),
    Invalid(&'static str),
    Oversized(u64),
}

/// Distinguishes missing, valid, invalid and oversized history files.
fn inspect(path: &Path) -> io::Result<Stored> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Stored::Missing),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() {
        return Ok(Stored::Invalid("not a regular file"));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Ok(Stored::Oversized(metadata.len()));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Ok(Stored::Oversized(bytes.len() as u64));
    }
    let Ok(content) = String::from_utf8(bytes) else {
        return Ok(Stored::Invalid("not UTF-8"));
    };
    match parse_history(&content) {
        Some(entries) => Ok(Stored::Entries(entries)),
        None => Ok(Stored::Invalid("invalid header")),
    }
}

/// Missing, invalid or oversized files open as empty; access errors also open as empty.
fn read_state(path: &Path) -> io::Result<Vec<Entry>> {
    Ok(match inspect(path)? {
        Stored::Entries(entries) => entries,
        Stored::Missing | Stored::Invalid(_) | Stored::Oversized(_) => Vec::new(),
    })
}

fn cleanup_stale_temps(path: &Path) {
    let Some(directory) = path.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(rest) = name
            .strip_prefix("history.")
            .and_then(|name| name.strip_suffix(".tmp"))
        else {
            continue;
        };
        let Some((pid, stamp)) = rest.split_once('.') else {
            continue;
        };
        let digits =
            |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
        if digits(pid) && digits(stamp) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(directory)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = directory.join(format!("history.{}.{stamp}.tmp", std::process::id()));
    let mut file = File::create_new(&temporary)?;
    let written = file.write_all(data).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn lock_name(path: &Path) -> Vec<u16> {
    let normalized = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let text = normalized.to_string_lossy().to_lowercase();
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for unit in text.encode_utf16() {
        hash ^= u64::from(unit);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("Local\\RSPDF.History.{hash:016x}")
        .encode_utf16()
        .chain([0])
        .collect()
}

/// Named mutex scoped to the current Windows session and history file path.
struct HistoryLock(isize);

impl HistoryLock {
    fn acquire(path: &Path) -> io::Result<Self> {
        let name = lock_name(path);
        // SAFETY: name is NUL-terminated UTF-16 and lives through the call.
        let handle = unsafe { CreateMutexW(null_mut(), 0, name.as_ptr()) };
        if handle == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: handle is a valid mutex handle created above.
        let wait = unsafe { WaitForSingleObject(handle, LOCK_TIMEOUT_MS) };
        if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
            return Ok(Self(handle));
        }
        let error = if wait == WAIT_TIMEOUT {
            io::Error::new(io::ErrorKind::TimedOut, "history lock timed out")
        } else if wait == WAIT_FAILED {
            io::Error::last_os_error()
        } else {
            io::Error::other(format!("WaitForSingleObject: {wait}"))
        };
        // SAFETY: this thread does not own the mutex after a failed wait.
        unsafe {
            CloseHandle(handle);
        }
        Err(error)
    }
}

impl Drop for HistoryLock {
    fn drop(&mut self) {
        // SAFETY: this guard owns the mutex returned by acquire.
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::windows::fs::OpenOptionsExt,
        process::{Child, Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    const CHILD_ENV: &str = "RSPDF_HISTORY_TEST_CHILD";
    const CHILD_PATH: &str = "RSPDF_HISTORY_TEST_PATH";
    const CHILD_PDF: &str = "RSPDF_HISTORY_TEST_PDF";
    const CHILD_READY: &str = "RSPDF_HISTORY_TEST_READY";
    const CHILD_RELEASE: &str = "RSPDF_HISTORY_TEST_RELEASE";

    fn folder(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "rspdf-history-{name}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn sample_pdf(folder: &Path, name: &str) -> PathBuf {
        let path = folder.join(name);
        fs::write(&path, b"%PDF-1.4 synthetic").unwrap();
        path
    }

    fn child_env(name: &str) -> PathBuf {
        std::env::var_os(name)
            .map(PathBuf::from)
            .expect("child environment variable")
    }

    fn spawn_child(op: &str, variables: &[(&str, &str)]) -> Child {
        let exe = std::env::current_exe().unwrap();
        let mut command = Command::new(exe);
        command
            .args(["isolated_child_process", "--nocapture"])
            .env(CHILD_ENV, op)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (name, value) in variables {
            command.env(name, value);
        }
        command.spawn().unwrap()
    }

    fn spawn_waiter(op: &str, path: &Path, pdf: &Path, ready: &Path, release: &Path) -> Child {
        spawn_child(
            op,
            &[
                (CHILD_PATH, path.to_str().unwrap()),
                (CHILD_PDF, pdf.to_str().unwrap()),
                (CHILD_READY, ready.to_str().unwrap()),
                (CHILD_RELEASE, release.to_str().unwrap()),
            ],
        )
    }

    fn wait_ready(path: &Path) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !path.exists() {
            assert!(Instant::now() < deadline, "child did not signal readiness");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_child(child: &mut Child) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("child process timed out");
            }
            thread::sleep(Duration::from_millis(5));
        }
        if !child.try_wait().unwrap().unwrap().success() {
            panic!("child process failed");
        }
    }

    fn temp_files(folder: &Path) -> Vec<String> {
        fs::read_dir(folder)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("history.") && name.ends_with(".tmp"))
            .collect()
    }

    fn lock_file(path: &Path) -> File {
        fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(path)
            .unwrap()
    }

    /// Runs only when spawned by a parent test with explicit environment variables.
    #[test]
    fn isolated_child_process() {
        let Ok(op) = std::env::var(CHILD_ENV) else {
            return;
        };
        let path = History::open(Some(child_env(CHILD_PATH)));
        match op.as_str() {
            "open" => {
                let pdf = child_env(CHILD_PDF);
                let mut history = path;
                history.record_open(&pdf, 1, 125, 10, 20, now()).unwrap();
            }
            "clear" => {
                let mut history = path;
                history.clear().unwrap();
            }
            "remove" => {
                let mut history = path;
                let pdf = child_env(CHILD_PDF);
                assert!(history.remove(&pdf).unwrap());
            }
            "open_wait" => {
                let ready = child_env(CHILD_READY);
                let release = child_env(CHILD_RELEASE);
                fs::write(&ready, b"ready").unwrap();
                while !release.exists() {
                    thread::sleep(Duration::from_millis(5));
                }
                let pdf = child_env(CHILD_PDF);
                let mut history = path;
                history.record_open(&pdf, 1, 125, 10, 20, now()).unwrap();
            }
            "update_wait" => {
                let ready = child_env(CHILD_READY);
                let release = child_env(CHILD_RELEASE);
                fs::write(&ready, b"ready").unwrap();
                while !release.exists() {
                    thread::sleep(Duration::from_millis(5));
                }
                let pdf = child_env(CHILD_PDF);
                let mut history = path;
                let _ = history.update_progress(&pdf, 2, 150).unwrap();
            }
            "hold" => {
                let ready = child_env(CHILD_READY);
                let path = child_env(CHILD_PATH);
                let _lock = HistoryLock::acquire(&path).unwrap();
                fs::write(&ready, b"locked").unwrap();
                loop {
                    thread::sleep(Duration::from_secs(1));
                }
            }
            other => panic!("unexpected child operation: {other}"),
        }
    }

    #[test]
    fn missing_history_and_disabled_location_are_empty() {
        let folder = folder("missing");
        let path = folder.join("history.conf");
        assert_eq!(History::location(false), None);
        assert!(History::location(true).is_some());
        let history = History::open(Some(path));
        assert!(history.entries.is_empty());
        assert!(!history.enabled() || history.entries.is_empty());
        let disabled = History::open(None);
        assert!(!disabled.enabled());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn corrupt_history_recovers_valid_lines_only() {
        let folder = folder("corrupt");
        let path = folder.join("history.conf");
        fs::write(&path, b"rspdf-history-v2\n1\t0\t0\t0\t0\tbad\n").unwrap();
        assert!(History::open(Some(path.clone())).entries.is_empty());
        fs::write(&path, b"\xFF\xFEgarbage").unwrap();
        assert!(History::open(Some(path.clone())).entries.is_empty());
        let pdf = sample_pdf(&folder, "valid.pdf");
        let encoded = encode_path(&pdf).unwrap();
        let content = format!(
            "{HEADER}\nbroken line\n10\t2\t150\t5\t6\t{encoded}\n10\t3\t999\t5\t6\t{encoded}\n"
        );
        fs::write(&path, content).unwrap();
        let recovered = History::open(Some(path));
        assert_eq!(recovered.entries.len(), 1);
        assert_eq!(recovered.entries[0].path, pdf);
        assert_eq!(recovered.entries[0].page, 2);
        assert_eq!(recovered.entries[0].zoom, 150);
        assert!(!History::open(None).enabled());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn oversized_history_is_preserved_and_reported() {
        let folder = folder("oversized");
        let path = folder.join("history.conf");
        let mut content = format!("{HEADER}\n");
        content.push_str(&"x".repeat(MAX_FILE_BYTES as usize));
        fs::write(&path, &content).unwrap();
        let before = fs::read(&path).unwrap();
        let pdf = sample_pdf(&folder, "doc.pdf");
        let mut history = History::open(Some(path.clone()));
        assert!(history.entries.is_empty());
        for error in [
            history.record_open(&pdf, 0, 0, 1, 1, 10).unwrap_err(),
            history.clear().unwrap_err(),
            history.remove(&pdf).unwrap_err(),
        ] {
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(error.to_string().contains("exceeds"));
        }
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(temp_files(&folder).is_empty());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn invalid_history_is_preserved_and_reported() {
        let folder = folder("invalid");
        let path = folder.join("history.conf");
        let pdf = sample_pdf(&folder, "doc.pdf");
        for original in [
            b"rspdf-history-v2\n1\t0\t0\t0\t0\tbad\n".to_vec(),
            b"\xFF\xFEgarbage".to_vec(),
        ] {
            fs::write(&path, &original).unwrap();
            let mut history = History::open(Some(path.clone()));
            assert!(history.entries.is_empty());
            for error in [
                history.record_open(&pdf, 0, 0, 1, 1, 10).unwrap_err(),
                history.clear().unwrap_err(),
            ] {
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert!(error.to_string().contains("cannot be recovered"));
            }
            assert_eq!(fs::read(&path).unwrap(), original);
            assert!(temp_files(&folder).is_empty());
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn persists_entries_order_and_unicode_paths() {
        let folder = folder("roundtrip");
        let path = folder.join("history.conf");
        let first = sample_pdf(&folder, "uno.pdf");
        let unicode = folder.join("señal-日本語-áé.pdf");
        fs::write(&unicode, b"%PDF unicode").unwrap();
        let mut history = History::open(Some(path.clone()));
        history.record_open(&first, 2, 150, 10, 20, 100).unwrap();
        history.record_open(&unicode, 0, -1, 30, 40, 200).unwrap();
        let reopened = History::open(Some(path));
        assert_eq!(reopened.entries.len(), 2);
        assert_eq!(reopened.entries[0].path, unicode);
        assert_eq!(reopened.entries[0].zoom, -1);
        assert_eq!(reopened.entries[0].last_opened, 200);
        assert_eq!(reopened.entries[1].path, first);
        assert_eq!(reopened.entries[1].page, 2);
        assert_eq!(reopened.entries[1].name(), "uno.pdf");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn limits_to_thirty_newest_and_consolidates_duplicates() {
        let folder = folder("limit");
        let path = folder.join("history.conf");
        let mut history = History::open(Some(path.clone()));
        let pdfs: Vec<PathBuf> = (0..35)
            .map(|index| sample_pdf(&folder, &format!("doc-{index}.pdf")))
            .collect();
        for (index, pdf) in pdfs.iter().enumerate() {
            history
                .record_open(pdf, 0, 0, 1, 1, 100 + index as u64)
                .unwrap();
        }
        assert_eq!(history.entries.len(), MAX_ENTRIES);
        assert_eq!(history.entries[0].path, pdfs[34]);
        assert_eq!(history.entries[29].path, pdfs[5]);
        history.record_open(&pdfs[10], 3, 200, 1, 1, 500).unwrap();
        assert_eq!(history.entries.len(), MAX_ENTRIES);
        assert_eq!(
            history
                .entries
                .iter()
                .filter(|entry| entry.path == pdfs[10])
                .count(),
            1
        );
        assert_eq!(history.entries[0].path, pdfs[10]);
        assert_eq!(history.entries[0].page, 3);
        let reopened = History::open(Some(path));
        assert_eq!(reopened.entries.len(), MAX_ENTRIES);
        assert_eq!(reopened.entries[0].path, pdfs[10]);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn removes_single_entry_and_clears_without_touching_pdf() {
        let folder = folder("remove");
        let path = folder.join("history.conf");
        let pdf = sample_pdf(&folder, "keep-me.pdf");
        let original = fs::read(&pdf).unwrap();
        let mut history = History::open(Some(path.clone()));
        history.record_open(&pdf, 1, 125, 10, 20, 100).unwrap();
        assert!(history.remove(&pdf).unwrap());
        assert!(!history.remove(&pdf).unwrap());
        assert!(History::open(Some(path.clone())).entries.is_empty());
        assert_eq!(fs::read(&pdf).unwrap(), original);
        history.record_open(&pdf, 0, 0, 10, 20, 200).unwrap();
        history.clear().unwrap();
        assert!(History::open(Some(path)).entries.is_empty());
        assert_eq!(fs::read(&pdf).unwrap(), original);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn updates_progress_only_for_existing_entries() {
        let folder = folder("progress");
        let path = folder.join("history.conf");
        let pdf = sample_pdf(&folder, "progress.pdf");
        let missing = folder.join("missing.pdf");
        let mut history = History::open(Some(path.clone()));
        history.record_open(&pdf, 0, 0, 10, 20, 100).unwrap();
        assert!(!history.update_progress(&missing, 4, 200).unwrap());
        assert!(history.update_progress(&pdf, 4, 200).unwrap());
        let reopened = History::open(Some(path));
        assert_eq!(reopened.entries.len(), 1);
        assert_eq!(reopened.entries[0].page, 4);
        assert_eq!(reopened.entries[0].zoom, 200);
        assert_eq!(reopened.entries[0].last_opened, 100);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn no_history_never_reads_or_modifies_existing_files() {
        let folder = folder("nohistory");
        let path = folder.join("history.conf");
        fs::write(&path, b"rspdf-history-v1\noriginal\n").unwrap();
        let before = fs::read(&path).unwrap();
        let pdf = sample_pdf(&folder, "private.pdf");
        let mut history = History::open(History::location(false));
        assert!(!history.enabled());
        assert!(history.entries.is_empty());
        history.record_open(&pdf, 2, 150, 10, 20, 100).unwrap();
        assert!(!history.update_progress(&pdf, 3, 200).unwrap());
        assert!(!history.remove(&pdf).unwrap());
        history.clear().unwrap();
        assert_eq!(fs::read(&path).unwrap(), before);
        let untouched = History::open(None);
        assert!(untouched.entries.is_empty());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn validates_pages_zooms_and_missing_recent_paths() {
        for (input, expected) in [
            (0, 0),
            (-1, -1),
            (5, 5),
            (400, 400),
            (4, 0),
            (401, 0),
            (-2, 0),
        ] {
            assert_eq!(sanitize_zoom(input), expected);
        }
        let folder = folder("missingrecent");
        let missing = folder.join("gone.pdf");
        let mut history = History::open(Some(folder.join("history.conf")));
        history.record_open(&missing, 1, 0, 1, 1, 10).unwrap();
        assert_eq!(history.entries.len(), 1);
        assert!(!missing.exists());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn stale_instance_does_not_resurrect_cleared_entry() {
        let folder = folder("stale");
        let saved = folder.join("history.conf");
        let demo = sample_pdf(&folder, "demo.pdf");
        let single = sample_pdf(&folder, "single.pdf");
        History::open(Some(saved.clone()))
            .record_open(&demo, 0, 0, 1, 1, 10)
            .unwrap();
        let ready = folder.join("ready-a");
        let release = folder.join("release-a");
        let mut opener = spawn_waiter("open_wait", &saved, &single, &ready, &release);
        wait_ready(&ready);
        let mut clearer = spawn_child("clear", &[(CHILD_PATH, saved.to_str().unwrap())]);
        wait_child(&mut clearer);
        fs::write(&release, b"go").unwrap();
        wait_child(&mut opener);
        let entries = History::open(Some(saved)).entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, single);
        assert_eq!(fs::read(&demo).unwrap(), b"%PDF-1.4 synthetic");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn progress_update_does_not_resurrect_removed_entry() {
        let folder = folder("progress-removed");
        let saved = folder.join("history.conf");
        let demo = sample_pdf(&folder, "demo.pdf");
        let single = sample_pdf(&folder, "single.pdf");
        let mut seed = History::open(Some(saved.clone()));
        seed.record_open(&demo, 0, 0, 1, 1, 20).unwrap();
        seed.record_open(&single, 0, 0, 1, 1, 10).unwrap();
        let ready = folder.join("ready-b");
        let release = folder.join("release-b");
        let mut updater = spawn_waiter("update_wait", &saved, &demo, &ready, &release);
        wait_ready(&ready);
        let mut remover = spawn_child(
            "remove",
            &[
                (CHILD_PATH, saved.to_str().unwrap()),
                (CHILD_PDF, demo.to_str().unwrap()),
            ],
        );
        wait_child(&mut remover);
        fs::write(&release, b"go").unwrap();
        wait_child(&mut updater);
        let entries = History::open(Some(saved)).entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, single);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn concurrent_process_opens_keep_both_entries() {
        let folder = folder("concurrent-open");
        let saved = folder.join("history.conf");
        let demo = sample_pdf(&folder, "demo.pdf");
        let unicode = folder.join("señal-日本語.pdf");
        fs::write(&unicode, b"%PDF unicode").unwrap();
        let ready_a = folder.join("ready-a");
        let ready_b = folder.join("ready-b");
        let release_a = folder.join("release-a");
        let release_b = folder.join("release-b");
        let mut first = spawn_waiter("open_wait", &saved, &demo, &ready_a, &release_a);
        let mut second = spawn_waiter("open_wait", &saved, &unicode, &ready_b, &release_b);
        wait_ready(&ready_a);
        wait_ready(&ready_b);
        fs::write(&release_a, b"go").unwrap();
        fs::write(&release_b, b"go").unwrap();
        wait_child(&mut first);
        wait_child(&mut second);
        let entries = History::open(Some(saved)).entries;
        let paths: Vec<PathBuf> = entries.into_iter().map(|entry| entry.path).collect();
        assert_eq!(paths.len(), 2);
        assert!(paths.contains(&demo));
        assert!(paths.contains(&unicode));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn locked_history_reports_failure_preserves_state_and_recovers() {
        let folder = folder("locked");
        let saved = folder.join("history.conf");
        let demo = sample_pdf(&folder, "demo.pdf");
        let single = sample_pdf(&folder, "single.pdf");
        let original = fs::read(&demo).unwrap();
        let mut seed = History::open(Some(saved.clone()));
        seed.record_open(&demo, 1, 150, 1, 1, 20).unwrap();
        seed.record_open(&single, 0, 0, 1, 1, 10).unwrap();
        let before = fs::read(&saved).unwrap();

        let lock = lock_file(&saved);
        let mut history = History::open(Some(saved.clone()));
        assert_eq!(history.entries.len(), 2);
        let error = history.clear().unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(history.entries.len(), 2);
        assert_eq!(fs::read(&saved).unwrap(), before);
        assert!(temp_files(&folder).is_empty());

        let error = history.remove(&demo).unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(history.entries.len(), 2);
        assert_eq!(fs::read(&saved).unwrap(), before);
        assert!(temp_files(&folder).is_empty());
        drop(lock);

        assert!(history.remove(&demo).unwrap());
        assert_eq!(history.entries.len(), 1);
        assert_eq!(history.entries[0].path, single);
        assert_eq!(History::open(Some(saved.clone())).entries.len(), 1);
        history.clear().unwrap();
        assert!(History::open(Some(saved)).entries.is_empty());
        assert_eq!(fs::read(&demo).unwrap(), original);
        assert!(temp_files(&folder).is_empty());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn stale_temp_files_are_removed_under_lock() {
        let folder = folder("stale-temp");
        let saved = folder.join("history.conf");
        let pdf = sample_pdf(&folder, "doc.pdf");
        let stale = folder.join("history.999.123.tmp");
        let unrelated = folder.join("notes.tmp");
        fs::write(&stale, b"partial").unwrap();
        fs::write(&unrelated, b"keep").unwrap();
        History::open(Some(saved))
            .record_open(&pdf, 0, 0, 1, 1, 10)
            .unwrap();
        assert!(!stale.exists());
        assert!(unrelated.exists());
        assert!(temp_files(&folder).is_empty());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn lock_timeout_is_bounded_and_recover_after_process_termination() {
        let folder = folder("lock-timeout");
        let saved = folder.join("history.conf");
        let pdf = sample_pdf(&folder, "doc.pdf");
        let ready = folder.join("ready");
        let mut holder = spawn_child(
            "hold",
            &[
                (CHILD_PATH, saved.to_str().unwrap()),
                (CHILD_READY, ready.to_str().unwrap()),
            ],
        );
        wait_ready(&ready);
        let mut history = History::open(Some(saved.clone()));
        let started = Instant::now();
        let error = history.record_open(&pdf, 0, 0, 1, 1, 10).unwrap_err();
        let elapsed = started.elapsed();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(elapsed >= Duration::from_millis(1500));
        assert!(elapsed < Duration::from_secs(5));
        assert!(history.entries.is_empty());
        assert!(!saved.exists());

        holder.kill().unwrap();
        holder.wait().unwrap();
        history.record_open(&pdf, 0, 0, 1, 1, 10).unwrap();
        assert_eq!(History::open(Some(saved)).entries.len(), 1);
        fs::remove_dir_all(folder).unwrap();
    }
}
