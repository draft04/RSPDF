//! Single bounded worker for file checks and history mutations off the UI thread.
use crate::{
    history::{self, Entry, History},
    reader_worker::READY,
    win::{H, PostMessageW},
};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, Sender, SyncSender},
    thread,
    time::Duration,
};

pub const QUEUE_CAPACITY: usize = 64;

pub enum Request {
    CheckRecent {
        request: u64,
        entry: Entry,
    },
    CheckDropped {
        request: u64,
        paths: Vec<PathBuf>,
        english: bool,
    },
    RecordOpen {
        path: PathBuf,
        page: u32,
        zoom: i32,
    },
    UpdateProgress {
        path: PathBuf,
        page: u32,
        zoom: i32,
    },
    Remove {
        request: u64,
        path: PathBuf,
    },
    Clear {
        request: u64,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum RecentOutcome {
    Ready {
        path: PathBuf,
        page: u32,
        zoom: i32,
        changed: bool,
    },
    Missing,
    NotPdf,
    AccessError,
}

pub enum Event {
    HistoryLoaded(Vec<Entry>),
    Entries(Vec<Entry>),
    HistorySaveFailed,
    ProgressDone,
    RecentChecked {
        request: u64,
        name: String,
        outcome: RecentOutcome,
    },
    DroppedChecked {
        request: u64,
        accepted: Vec<PathBuf>,
        errors: Vec<String>,
    },
    HistoryOp {
        request: u64,
        ok: bool,
        entries: Vec<Entry>,
    },
}

pub fn spawn(window: H, history_path: Option<PathBuf>) -> (SyncSender<Request>, Receiver<Event>) {
    let (jobs, requests) = std::sync::mpsc::sync_channel(QUEUE_CAPACITY);
    let (events, replies) = std::sync::mpsc::channel();
    thread::spawn(move || run(window, history_path, requests, events));
    (jobs, replies)
}

fn run(window: H, history_path: Option<PathBuf>, jobs: Receiver<Request>, events: Sender<Event>) {
    let mut history = History::open(history_path);
    let send = |event| {
        let ok = events.send(event).is_ok();
        if ok {
            // SAFETY: sends no borrowed data. The UI thread owns all Win32 state.
            unsafe {
                PostMessageW(window, READY, 0, 0);
            }
        }
        ok
    };
    if !send(Event::HistoryLoaded(history.entries.clone())) {
        return;
    }
    let io_delay = test_delay("RSPDF_TEST_IO_DELAY_MS");
    let history_delay = test_delay("RSPDF_TEST_HISTORY_DELAY_MS");
    while let Ok(request) = jobs.recv() {
        match request {
            Request::CheckRecent { request, entry } => {
                delay(io_delay);
                let name = entry.name();
                let outcome = check_recent(&entry);
                if !send(Event::RecentChecked {
                    request,
                    name,
                    outcome,
                }) {
                    return;
                }
            }
            Request::CheckDropped {
                request,
                paths,
                english,
            } => {
                delay(io_delay);
                let (accepted, errors) = check_dropped(&paths, english);
                if !send(Event::DroppedChecked {
                    request,
                    accepted,
                    errors,
                }) {
                    return;
                }
            }
            Request::RecordOpen { path, page, zoom } => {
                delay(io_delay);
                let (size, modified) = stamp(&path);
                delay(history_delay);
                match history.record_open(&path, page, zoom, size, modified, history::now()) {
                    Ok(()) => {
                        if !send(Event::Entries(history.entries.clone())) {
                            return;
                        }
                    }
                    Err(error) => {
                        eprintln!("RSPDF: Could not save history: {error}");
                        if !send(Event::HistorySaveFailed) {
                            return;
                        }
                    }
                }
            }
            Request::UpdateProgress { path, page, zoom } => {
                delay(history_delay);
                let before: Vec<PathBuf> = history
                    .entries
                    .iter()
                    .map(|entry| entry.path.clone())
                    .collect();
                match history.update_progress(&path, page, zoom) {
                    Ok(_) => {
                        let after: Vec<PathBuf> = history
                            .entries
                            .iter()
                            .map(|entry| entry.path.clone())
                            .collect();
                        if before != after && !send(Event::Entries(history.entries.clone())) {
                            return;
                        }
                    }
                    Err(error) => {
                        eprintln!("RSPDF: Could not save history: {error}");
                        if !send(Event::HistorySaveFailed) {
                            return;
                        }
                    }
                }
                if !send(Event::ProgressDone) {
                    return;
                }
            }
            Request::Remove { request, path } => {
                delay(history_delay);
                let result = history.remove(&path);
                if let Err(error) = &result {
                    eprintln!("RSPDF: Could not save history: {error}");
                }
                if !send(Event::HistoryOp {
                    request,
                    ok: result.is_ok(),
                    entries: history.entries.clone(),
                }) {
                    return;
                }
            }
            Request::Clear { request } => {
                delay(history_delay);
                let result = history.clear();
                if let Err(error) = &result {
                    eprintln!("RSPDF: Could not save history: {error}");
                }
                if !send(Event::HistoryOp {
                    request,
                    ok: result.is_ok(),
                    entries: history.entries.clone(),
                }) {
                    return;
                }
            }
        }
    }
}

fn test_delay(name: &str) -> Duration {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .map(|milliseconds| Duration::from_millis(milliseconds.min(60_000)))
        .unwrap_or_default()
}

fn delay(value: Duration) {
    if !value.is_zero() {
        thread::sleep(value);
    }
}

fn stamp(path: &Path) -> (u64, u64) {
    if !local_path(path) {
        return (0, 0);
    }
    std::fs::metadata(path)
        .map(|metadata| history::stamp(&metadata))
        .unwrap_or((0, 0))
}

/// Applies the reader's local-path policy before any filesystem query.
fn local_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let local = text.strip_prefix(r"\\?\").unwrap_or(&text);
    Path::new(local).is_absolute() && !local.starts_with(r"\\")
}

fn is_pdf(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
}

fn check_recent(entry: &Entry) -> RecentOutcome {
    if !local_path(&entry.path) {
        return RecentOutcome::AccessError;
    }
    let metadata = match std::fs::metadata(&entry.path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return RecentOutcome::Missing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return RecentOutcome::Missing;
        }
        Err(_) => return RecentOutcome::AccessError,
    };
    if !is_pdf(&entry.path) {
        return RecentOutcome::NotPdf;
    }
    let (size, modified) = history::stamp(&metadata);
    let changed = size != entry.size || modified != entry.modified;
    RecentOutcome::Ready {
        path: entry.path.clone(),
        page: if changed { 0 } else { entry.page },
        zoom: if changed { 0 } else { entry.zoom },
        changed,
    }
}

fn check_dropped(paths: &[PathBuf], english: bool) -> (Vec<PathBuf>, Vec<String>) {
    let label = |es: &'static str, en: &'static str| if english { en } else { es };
    let mut accepted = Vec::new();
    let mut errors = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        if !is_pdf(path) {
            errors.push(format!("{}: {name}", label("No es un PDF", "Not a PDF")));
            continue;
        }
        if !local_path(path) {
            errors.push(format!(
                "{}: {name}",
                label("No se pudo acceder al archivo", "Could not access the file")
            ));
            continue;
        }
        match std::fs::metadata(path) {
            Ok(metadata) if metadata.is_file() => accepted.push(path.clone()),
            Ok(_) => errors.push(format!(
                "{}: {name}",
                label("No se encontró el archivo", "File not found")
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => errors.push(format!(
                "{}: {name}",
                label("No se encontró el archivo", "File not found")
            )),
            Err(_) => errors.push(format!(
                "{}: {name}",
                label("No se pudo acceder al archivo", "Could not access the file")
            )),
        }
    }
    (accepted, errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn folder(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let folder =
            std::env::temp_dir().join(format!("rspdf-io-{name}-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn rejects_remote_paths_before_filesystem_queries() {
        let remote = Path::new(r"\\server\share\doc.pdf");
        assert!(!local_path(remote));
        let entry = Entry {
            path: remote.to_path_buf(),
            last_opened: 1,
            page: 2,
            zoom: 150,
            size: 1,
            modified: 2,
        };
        assert_eq!(check_recent(&entry), RecentOutcome::AccessError);
        let (accepted, errors) = check_dropped(&[remote.to_path_buf()], false);
        assert!(accepted.is_empty());
        assert_eq!(errors, ["No se pudo acceder al archivo: doc.pdf"]);
    }

    #[test]
    fn check_recent_classifies_missing_not_pdf_changed_and_ready() {
        let folder = folder("recent");
        let pdf = folder.join("doc.pdf");
        std::fs::write(&pdf, b"%PDF synthetic").unwrap();
        let stat = std::fs::metadata(&pdf).unwrap();
        let (size, modified) = history::stamp(&stat);
        let make = |path: PathBuf, size: u64, modified: u64| Entry {
            path,
            last_opened: 1,
            page: 2,
            zoom: 150,
            size,
            modified,
        };
        assert!(matches!(
            check_recent(&make(pdf.clone(), size, modified)),
            RecentOutcome::Ready {
                page: 2,
                zoom: 150,
                changed: false,
                ..
            }
        ));
        assert!(matches!(
            check_recent(&make(pdf.clone(), 0, 0)),
            RecentOutcome::Ready {
                page: 0,
                zoom: 0,
                changed: true,
                ..
            }
        ));
        let text = folder.join("notes.txt");
        std::fs::write(&text, b"text").unwrap();
        assert_eq!(check_recent(&make(text, 0, 0)), RecentOutcome::NotPdf);
        assert_eq!(
            check_recent(&make(folder.join("missing.pdf"), 0, 0)),
            RecentOutcome::Missing
        );
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn check_dropped_preserves_order_and_reports_errors() {
        let folder = folder("drop");
        let first = folder.join("first.pdf");
        let text = folder.join("notes.txt");
        let missing = folder.join("missing.pdf");
        std::fs::write(&first, b"%PDF synthetic").unwrap();
        std::fs::write(&text, b"text").unwrap();
        let (accepted, errors) = check_dropped(
            &[
                first.clone(),
                text,
                missing,
                Path::new(r"\\server\share\remote.pdf").to_path_buf(),
            ],
            true,
        );
        assert_eq!(accepted, [first]);
        assert_eq!(
            errors,
            [
                "Not a PDF: notes.txt",
                "File not found: missing.pdf",
                "Could not access the file: remote.pdf",
            ]
        );
        std::fs::remove_dir_all(folder).unwrap();
    }
}
