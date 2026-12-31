//! Client for the PDFium auxiliary process.
//!
//! `AuxiliaryEngine` owns the child process and a pipe connection. Documents
//! share the same connection through an `Arc`, so a document never borrows the
//! engine. If the auxiliary stops, read-only requests are retried once in a
//! fresh process and the open document is re-created from its path. Editing
//! requests are not retried because the server may already have applied them.

use crate::auxiliary_protocol::{
    ErrorCode, HEADER_SIZE, MessageType, PayloadReader, PayloadWriter, decode_header,
    encode_header, read_status, read_text_page,
};
use crate::engine::{
    AnnotationColor, AnnotationInfo, AnnotationKind, AnnotationStroke, Cancellation, Capabilities,
    CompressBatch, Frame, MAX_OBJECT_TEXT_CHARS, MAX_PAGE_OBJECTS, PageDimensions, PageObjectInfo,
    PageObjectKind, PdfDocument, PdfEngine, PdfError,
};
use crate::engine::{ObjectLayers, TextStyleEdit};
use crate::sandbox::{
    ChildJob, PortableContainer, RestrictedChild, spawn_appcontainer, spawn_restricted,
};
use crate::text::{TextPage, TextRect};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Condvar, Mutex, MutexGuard,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

/// Maximum time a single auxiliary request may stay unanswered.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
#[link(name = "kernel32")]
unsafe extern "system" {
    fn TerminateProcess(handle: *mut std::ffi::c_void, code: u32) -> i32;
}

/// Kills the auxiliary process if a request does not finish in time, so a
/// hung PDFium call cannot block the worker forever. Dropping the guard
/// disarms the watchdog and wakes its thread immediately.
struct Watchdog {
    done: Arc<(Mutex<bool>, Condvar)>,
    fired: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Watchdog {
    fn arm(process: usize) -> Self {
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let fired = Arc::new(AtomicBool::new(false));
        let thread_done = Arc::clone(&done);
        let thread_fired = Arc::clone(&fired);
        let handle = std::thread::spawn(move || {
            let (lock, wake) = &*thread_done;
            let guard = lock.lock().unwrap_or_else(|error| error.into_inner());
            let (guard, wait) = wake
                .wait_timeout_while(guard, REQUEST_TIMEOUT, |done| !*done)
                .unwrap_or_else(|error| error.into_inner());
            if *guard || !wait.timed_out() {
                return;
            }
            drop(guard);
            thread_fired.store(true, Ordering::Relaxed);
            // SAFETY: exchange joins this watchdog before releasing the owned process handle.
            unsafe {
                TerminateProcess(process as *mut std::ffi::c_void, 1);
            }
        });
        Self {
            done,
            fired,
            handle: Some(handle),
        }
    }

    fn fired(&self) -> bool {
        self.fired.load(Ordering::Relaxed)
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        let (lock, wake) = &*self.done;
        *lock.lock().unwrap_or_else(|error| error.into_inner()) = true;
        wake.notify_all();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct Running {
    child: RestrictedChild,
    _job: ChildJob,
}

impl Drop for Running {
    fn drop(&mut self) {
        // Both the staged binaries and the profile must outlive the child.
        self.child.terminate_and_wait();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OpenInfo {
    text: bool,
    copy: bool,
    editable: bool,
    page_dimensions: bool,
    annotate: bool,
    print: bool,
    print_high_quality: bool,
    page_count: u32,
}

impl OpenInfo {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            metadata: false,
            page_dimensions: self.page_dimensions,
            text: self.text,
            copy: self.copy,
            edit: self.editable,
            annotate: self.annotate,
            print: self.print,
            print_high_quality: self.print_high_quality,
        }
    }
}

struct Current {
    sequence: u64,
    path: PathBuf,
    info: OpenInfo,
}

struct State {
    sequence: u64,
    running: Option<Running>,
    current: Option<Current>,
}

enum SendError {
    /// The pipe failed; the process was stopped and must be respawned.
    Transport(PdfError),
    /// The watchdog terminated the process after the request timed out.
    Timeout(PdfError),
    /// The request was sent and the server answered with an invalid frame.
    Protocol(PdfError),
}

impl From<SendError> for PdfError {
    fn from(error: SendError) -> Self {
        match error {
            SendError::Transport(error)
            | SendError::Timeout(error)
            | SendError::Protocol(error) => error,
        }
    }
}

fn open_grant(path: &Path) -> Result<std::fs::File, PdfError> {
    if path.as_os_str().to_string_lossy().starts_with(r"\\") {
        return Err(PdfError::Access("Expected a local PDF".into()));
    }
    let file = std::fs::File::open(path)
        .map_err(|error| PdfError::Access(format!("Cannot open document grant: {error}")))?;
    let metadata = file
        .metadata()
        .map_err(|error| PdfError::Access(format!("Cannot inspect document grant: {error}")))?;
    if !metadata.is_file() || !(1..=256 * 1024 * 1024).contains(&metadata.len()) {
        return Err(PdfError::InvalidDocument(
            "Unsupported PDF file size or type".into(),
        ));
    }
    Ok(file)
}

struct Connection {
    profile: Option<std::ffi::OsString>,
    exe: Result<PathBuf, String>,
    dll: PathBuf,
    state: Mutex<State>,
    runtime: Option<Arc<PortableContainer>>,
}

impl Connection {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn spawn(&self) -> Result<Running, PdfError> {
        let exe = self
            .exe
            .as_ref()
            .map_err(|error| PdfError::Backend(error.clone()))?;
        crate::startup_trace::mark("aux_spawn_start");
        let mut child = if let Some(profile) = &self.profile {
            spawn_appcontainer(exe.as_os_str(), self.dll.as_os_str(), profile)
        } else {
            spawn_restricted(exe.as_os_str(), self.dll.as_os_str())
        }
        .map_err(|error| {
            PdfError::Backend(format!(
                "Cannot start the configured auxiliary PDFium process: {error}"
            ))
        })?;
        // SAFETY: the child owns a live process handle until Running is dropped.
        crate::startup_trace::mark("aux_job_start");
        let job = match unsafe { ChildJob::attach_process(child.raw_process()) } {
            Ok(job) => job,
            Err(error) => {
                child.terminate_and_wait();
                return Err(PdfError::Backend(format!(
                    "Cannot constrain the auxiliary PDFium process: {error}"
                )));
            }
        };
        crate::startup_trace::mark("aux_job_end");
        crate::startup_trace::mark("aux_resume_start");
        if let Err(error) = child.resume() {
            child.terminate_and_wait();
            return Err(PdfError::Backend(error));
        }
        crate::startup_trace::mark("aux_resume_end");
        crate::startup_trace::mark("aux_spawn_end");
        Ok(Running { child, _job: job })
    }

    fn ensure_running<'a>(&self, state: &'a mut State) -> Result<&'a mut Running, PdfError> {
        if state.running.is_none() {
            state.running = Some(self.spawn()?);
            state.current = None;
        }
        state
            .running
            .as_mut()
            .ok_or_else(|| PdfError::Backend("Auxiliary process unavailable".into()))
    }

    fn fail(state: &mut State) {
        if let Some(running) = state.running.take() {
            drop(running);
        }
        state.current = None;
    }

    fn exchange(
        &self,
        state: &mut State,
        kind: MessageType,
        payload: &[u8],
    ) -> Result<Vec<u8>, SendError> {
        let running = self.ensure_running(state).map_err(SendError::Protocol)?;
        let header = encode_header(kind, payload.len())
            .map_err(|error| SendError::Protocol(PdfError::Backend(error)))?;
        let marks = match kind {
            MessageType::OpenDocument => Some(("aux_open_ipc_start", "aux_open_ipc_end")),
            MessageType::RenderPage => Some(("aux_render_ipc_start", "aux_render_ipc_end")),
            _ => None,
        };
        if let Some((start, _)) = marks {
            crate::startup_trace::mark(start);
        }
        let watchdog = Watchdog::arm(running.child.raw_process() as usize);
        let write = running
            .child
            .write_all(&header)
            .and_then(|()| running.child.write_all(payload))
            .and_then(|()| running.child.flush());
        if let Err(error) = write {
            let timed_out = watchdog.fired();
            drop(watchdog);
            Self::fail(state);
            let error = PdfError::Backend(format!("Auxiliary process input failed: {error}"));
            return Err(if timed_out {
                SendError::Timeout(error)
            } else {
                SendError::Transport(error)
            });
        }
        let mut response_header = [0u8; HEADER_SIZE];
        if let Err(error) = running.child.read_exact(&mut response_header) {
            let timed_out = watchdog.fired();
            drop(watchdog);
            Self::fail(state);
            return Err(SendError::Timeout(PdfError::Backend(if timed_out {
                "Auxiliary process did not answer in time and was terminated".into()
            } else {
                format!("Auxiliary process stopped before replying: {error}")
            })));
        }
        let (response_kind, length) = match decode_header(&response_header) {
            Ok(header) => header,
            Err(error) => {
                drop(watchdog);
                Self::fail(state);
                return Err(SendError::Transport(PdfError::Backend(format!(
                    "Malformed auxiliary response: {error}"
                ))));
            }
        };
        if response_kind != kind {
            drop(watchdog);
            Self::fail(state);
            return Err(SendError::Protocol(PdfError::Backend(format!(
                "Unexpected auxiliary response type {}",
                response_kind as u16
            ))));
        }
        let mut response = vec![0u8; length];
        if length > 0
            && let Err(error) = running.child.read_exact(&mut response)
        {
            let timed_out = watchdog.fired();
            drop(watchdog);
            Self::fail(state);
            return Err(SendError::Timeout(PdfError::Backend(if timed_out {
                "Auxiliary process did not answer in time and was terminated".into()
            } else {
                format!("Auxiliary response truncated: {error}")
            })));
        }
        drop(watchdog);
        if let Some((_, end)) = marks {
            crate::startup_trace::mark(end);
        }
        Ok(response)
    }

    fn send_open(
        &self,
        state: &mut State,
        path: &Path,
        held: Option<&std::fs::File>,
        password: Option<&std::ffi::CStr>,
    ) -> Result<OpenInfo, SendError> {
        state.current = None;
        let mut payload = PayloadWriter::new();
        state.sequence = state.sequence.checked_add(1).ok_or_else(|| {
            SendError::Protocol(PdfError::Backend(
                "Document grant sequence exhausted".into(),
            ))
        })?;
        if self.profile.is_some() {
            let sequence = state.sequence;
            let opened;
            let file = if let Some(held) = held {
                held
            } else {
                opened = open_grant(path).map_err(SendError::Protocol)?;
                &opened
            };
            let running = self.ensure_running(state).map_err(SendError::Protocol)?;
            crate::startup_trace::mark("aux_grant_start");
            let handle = running.child.grant_read_file(file).map_err(|error| {
                SendError::Protocol(PdfError::Access(format!(
                    "Cannot grant read-only document: {error}"
                )))
            })?;
            crate::startup_trace::mark("aux_grant_end");
            payload.u64(sequence).u64(handle);
        } else {
            payload.string(&path.to_string_lossy());
        }
        if let Some(password) = password {
            payload.bytes(password.to_bytes_with_nul());
        }
        let mut payload = payload.into_vec();
        let response = self.exchange(state, MessageType::OpenDocument, &payload);
        if password.is_some() {
            crate::engine::clear_secret(&mut payload);
        }
        let response = response?;
        let info = parse_open_info(parse_ok(&response).map_err(SendError::Protocol)?)
            .map_err(SendError::Protocol)?;
        state.current = Some(Current {
            sequence: state.sequence,
            path: path.to_path_buf(),
            info: info.clone(),
        });
        Ok(info)
    }

    fn open(
        &self,
        path: &Path,
        password: Option<&std::ffi::CStr>,
        cancel: &Cancellation,
    ) -> Result<(OpenInfo, u64), PdfError> {
        cancel.check()?;
        let mut state = self.lock();
        for attempt in 0..=1 {
            match self.send_open(&mut state, path, None, password) {
                Ok(info) => {
                    cancel.check()?;
                    return Ok((info, state.sequence));
                }
                Err(SendError::Transport(_)) if password.is_none() && attempt == 0 => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(PdfError::Backend("Auxiliary document open failed".into()))
    }

    /// Sends a request against a document. For read-only requests (`retry`),
    /// one transport retry reopens the document in a fresh process.
    fn document_request(
        &self,
        document: &AuxiliaryDocument,
        kind: MessageType,
        payload: &[u8],
        retry: bool,
    ) -> Result<(Vec<u8>, OpenInfo, u64), PdfError> {
        let mut state = self.lock();
        let attempts = if retry && !document.bound { 2 } else { 1 };
        for attempt in 0..attempts {
            let needs_open = state.current.as_ref().is_none_or(|current| {
                current.sequence != document.sequence
                    || current.path != document.path
                    || state.running.is_none()
            });
            if needs_open {
                if document.bound {
                    return Err(PdfError::Backend(
                        "Auxiliary document instance was lost; reopen its committed state".into(),
                    ));
                }
                match self.send_open(&mut state, &document.path, None, None) {
                    Ok(_) => {}
                    Err(SendError::Transport(_) | SendError::Timeout(_))
                        if attempt + 1 < attempts =>
                    {
                        continue;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            match self.exchange(&mut state, kind, payload) {
                Ok(response) => {
                    let info = state
                        .current
                        .as_ref()
                        .map(|current| current.info.clone())
                        .ok_or_else(|| PdfError::Backend("Auxiliary document state lost".into()))?;
                    return Ok((response, info, state.sequence));
                }
                Err(SendError::Transport(_) | SendError::Timeout(_)) if attempt + 1 < attempts => {
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(PdfError::Backend("Auxiliary process request failed".into()))
    }

    fn shutdown(&self) {
        let mut state = self.lock();
        if state.running.is_some() {
            let _ = self.exchange(&mut state, MessageType::Shutdown, &[]);
        }
        Self::fail(&mut state);
    }
}

fn status_error(code: ErrorCode, message: String) -> PdfError {
    match code {
        ErrorCode::Cancelled => PdfError::Cancelled,
        ErrorCode::Unsupported => PdfError::Unsupported,
        ErrorCode::InvalidPage => PdfError::InvalidPage,
        ErrorCode::InvalidDocument => PdfError::InvalidDocument(message),
        ErrorCode::PasswordProtected => PdfError::PasswordProtected,
        ErrorCode::Access => PdfError::Access(message),
        ErrorCode::Render => PdfError::Render(message),
        ErrorCode::Backend | ErrorCode::Ok => PdfError::Backend(message),
    }
}

fn parse_ok(payload: &[u8]) -> Result<PayloadReader<'_>, PdfError> {
    match read_status(payload) {
        Ok(reader) => Ok(reader),
        Err((code, message)) => Err(status_error(code, message)),
    }
}

fn parse_open_info(mut reader: PayloadReader<'_>) -> Result<OpenInfo, PdfError> {
    let protocol = |error: String| PdfError::Backend(format!("Malformed auxiliary reply: {error}"));
    let text = reader.u8().map_err(protocol)? != 0;
    let copy = reader.u8().map_err(protocol)? != 0;
    let editable = reader.u8().map_err(protocol)? != 0;
    let page_dimensions = reader.u8().map_err(protocol)? != 0;
    let annotate = reader.u8().map_err(protocol)? != 0;
    let print = reader.u8().map_err(protocol)? != 0;
    let print_high_quality = reader.u8().map_err(protocol)? != 0;
    let page_count = reader.u32().map_err(protocol)?;
    reader.finish().map_err(protocol)?;
    Ok(OpenInfo {
        text,
        copy,
        editable,
        page_dimensions,
        annotate,
        print,
        print_high_quality,
        page_count,
    })
}

/// Engine that renders and edits PDFs inside a separate RSPDF process.
pub struct AuxiliaryEngine {
    connection: Arc<Connection>,
}

impl AuxiliaryEngine {
    /// The application defaults to a private, capability-free AppContainer.
    pub fn new(dll: impl Into<PathBuf>) -> Self {
        Self::configured(dll.into(), false)
    }

    pub fn configured(dll: PathBuf, diagnostic_lua: bool) -> Self {
        let exe = std::env::current_exe()
            .map_err(|error| format!("Cannot resolve the RSPDF executable: {error}"));
        if diagnostic_lua {
            return Self::make(exe, dll, None, None);
        }
        if let Some(profile) = std::env::var_os("RSPDF_APPCONTAINER_PROFILE") {
            return Self::make(exe, dll, Some(profile), None);
        }
        crate::startup_trace::mark("appcontainer_provision_start");
        let runtime = exe.and_then(|exe| PortableContainer::provision(&exe, &dll));
        crate::startup_trace::mark("appcontainer_provision_end");
        match runtime {
            Ok(runtime) => {
                let runtime = Arc::new(runtime);
                Self::make(
                    Ok(runtime.exe.clone()),
                    runtime.dll.clone(),
                    Some(runtime.profile.clone()),
                    Some(runtime),
                )
            }
            Err(error) => Self::make(Err(error), dll, None, None),
        }
    }

    pub(crate) fn from_private_runtime(runtime: Arc<PortableContainer>) -> Self {
        Self::make(
            Ok(runtime.exe.clone()),
            runtime.dll.clone(),
            Some(runtime.profile.clone()),
            Some(runtime),
        )
    }

    /// Explicit test/diagnostic host; an optionally staged profile overrides LUA.
    pub fn with_executable(dll: impl Into<PathBuf>, executable: Option<PathBuf>) -> Self {
        Self::make(
            executable.ok_or_else(|| "Cannot resolve the RSPDF executable".into()),
            dll.into(),
            std::env::var_os("RSPDF_APPCONTAINER_PROFILE"),
            None,
        )
    }

    fn make(
        exe: Result<PathBuf, String>,
        dll: PathBuf,
        profile: Option<std::ffi::OsString>,
        runtime: Option<Arc<PortableContainer>>,
    ) -> Self {
        Self {
            connection: Arc::new(Connection {
                exe,
                dll,
                profile,
                state: Mutex::new(State {
                    sequence: 0,
                    running: None,
                    current: None,
                }),
                runtime,
            }),
        }
    }

    /// Shares the private staged binaries, keeping IPC and document state separate.
    pub fn fresh(&self) -> Self {
        let connection = &self.connection;
        Self::make(
            connection.exe.clone(),
            connection.dll.clone(),
            connection.profile.clone(),
            connection.runtime.clone(),
        )
    }

    fn open_document(
        &self,
        path: &Path,
        password: Option<&std::ffi::CStr>,
        cancel: &Cancellation,
    ) -> Result<AuxiliaryDocument, PdfError> {
        let (info, sequence) = self.connection.open(path, password, cancel)?;
        Ok(AuxiliaryDocument {
            connection: Arc::clone(&self.connection),
            path: path.to_path_buf(),
            page_count: info.page_count,
            info,
            sequence,
            bound: password.is_some(),
        })
    }

    /// Validates a held file in AppContainer through a read-only duplicate.
    /// The returned document is bound to that grant and cannot reopen by path.
    pub fn open_granted(
        &self,
        mut file: &std::fs::File,
        password: Option<&std::ffi::CStr>,
        cancel: &Cancellation,
    ) -> Result<AuxiliaryDocument, PdfError> {
        cancel.check()?;
        if self.connection.profile.is_none() {
            return Err(PdfError::Unsupported);
        }
        use std::io::{Seek, SeekFrom};
        // DuplicateHandle shares the file position with the writer's handle.
        file.seek(SeekFrom::Start(0)).map_err(|error| {
            PdfError::Access(format!("Cannot rewind the validated file: {error}"))
        })?;
        let mut state = self.connection.lock();
        let path = Path::new("");
        let info = self
            .connection
            .send_open(&mut state, path, Some(file), password)?;
        cancel.check()?;
        Ok(AuxiliaryDocument {
            connection: Arc::clone(&self.connection),
            path: path.to_path_buf(),
            page_count: info.page_count,
            info,
            sequence: state.sequence,
            bound: true,
        })
    }

    /// Returns the auxiliary process id when the process is running.
    pub fn auxiliary_process_id(&self) -> Option<u32> {
        let state = self.connection.lock();
        state.running.as_ref().map(|running| running.child.id())
    }

    /// Confirms that the constrained child started and can serve this protocol.
    pub fn check_ready(&self) -> Result<(), PdfError> {
        let mut state = self.connection.lock();
        let response = self
            .connection
            .exchange(&mut state, MessageType::Handshake, &[])?;
        parse_ok(&response)?.finish().map_err(PdfError::Backend)
    }
}

impl Drop for AuxiliaryEngine {
    fn drop(&mut self) {
        // Only the last owner stops the auxiliary process. Documents hold an
        // Arc to the same connection, so this runs after they are dropped.
        if Arc::strong_count(&self.connection) == 1 {
            self.connection.shutdown();
        }
    }
}

impl PdfEngine for AuxiliaryEngine {
    type Document = AuxiliaryDocument;

    fn validates_snapshots(&self) -> bool {
        self.connection.profile.is_some()
    }

    fn open(&self, path: &Path, cancel: &Cancellation) -> Result<AuxiliaryDocument, PdfError> {
        self.open_document(path, None, cancel)
    }

    fn open_with_password(
        &self,
        path: &Path,
        password: &std::ffi::CStr,
        cancel: &Cancellation,
    ) -> Result<AuxiliaryDocument, PdfError> {
        self.open_document(path, Some(password), cancel)
    }

    fn combine(
        &self,
        sources: &[(PathBuf, Vec<u32>)],
        writer: &mut dyn Write,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        cancel.check()?;
        if !(1..=64).contains(&sources.len())
            || sources
                .iter()
                .map(|(_, indices)| indices.len())
                .sum::<usize>()
                > 100_000
        {
            return Err(PdfError::InvalidPage);
        }
        let mut payload = PayloadWriter::new();
        payload.u32(sources.len() as u32);
        let mut state = self.connection.lock();
        if self.connection.profile.is_some() {
            let files = sources
                .iter()
                .map(|(path, _)| open_grant(path))
                .collect::<Result<Vec<_>, _>>()?;
            for file in files {
                let running = self.connection.ensure_running(&mut state)?;
                match running.child.grant_read_file(&file) {
                    Ok(handle) => {
                        payload.u64(handle);
                    }
                    Err(error) => {
                        Connection::fail(&mut state);
                        return Err(PdfError::Access(format!(
                            "Cannot grant combination source: {error}"
                        )));
                    }
                }
            }
            for (_, indices) in sources {
                payload.indices(indices);
            }
        } else {
            for (path, indices) in sources {
                payload.string(&path.to_string_lossy()).indices(indices);
            }
        }
        let response =
            self.connection
                .exchange(&mut state, MessageType::CombinePages, &payload.into_vec())?;
        let reader = parse_ok(&response)?;
        let bytes = reader.rest();
        if bytes.is_empty() {
            return Err(PdfError::Backend(
                "Auxiliary process returned an empty combined PDF".into(),
            ));
        }
        writer
            .write_all(bytes)
            .map_err(|error| PdfError::Access(format!("Cannot write the combined PDF: {error}")))?;
        cancel.check()
    }
}

/// An open document owned by the auxiliary process.
pub struct AuxiliaryDocument {
    sequence: u64,
    bound: bool,
    connection: Arc<Connection>,
    path: PathBuf,
    info: OpenInfo,
    page_count: u32,
}

impl AuxiliaryDocument {
    fn request(
        &mut self,
        kind: MessageType,
        payload: &[u8],
        retry: bool,
        cancel: &Cancellation,
    ) -> Result<Vec<u8>, PdfError> {
        cancel.check()?;
        self.bound |= !retry && kind != MessageType::ListPageObjects;
        let (response, info, sequence) = self
            .connection
            .document_request(self, kind, payload, retry)?;
        self.sequence = sequence;
        // The cached open info keeps its capability flags but its page count
        // can be stale after a structural edit; never reset a newer count.
        self.info = info;
        cancel.check()?;
        Ok(response)
    }

    /// Applies a structural edit. The server returns the new page count.
    fn mutate(
        &mut self,
        kind: MessageType,
        payload: &[u8],
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let response = self.request(kind, payload, false, cancel)?;
        self.apply_mutation_reply(&response)
    }

    fn apply_mutation_reply(&mut self, response: &[u8]) -> Result<(), PdfError> {
        let mut reader = parse_ok(response)?;
        let count = reader
            .u32()
            .map_err(|error| PdfError::Backend(format!("Malformed auxiliary reply: {error}")))?;
        reader
            .finish()
            .map_err(|error| PdfError::Backend(format!("Malformed auxiliary reply: {error}")))?;
        self.page_count = count;
        Ok(())
    }
}

fn protocol_error(error: String) -> PdfError {
    PdfError::Backend(format!("Malformed auxiliary reply: {error}"))
}

impl PdfDocument for AuxiliaryDocument {
    fn capabilities(&self) -> Capabilities {
        self.info.capabilities()
    }

    fn page_count(&self) -> Option<u32> {
        Some(self.page_count)
    }

    fn page_dimensions(
        &mut self,
        page: u32,
        cancel: &Cancellation,
    ) -> Result<PageDimensions, PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page);
            writer.into_vec()
        };
        let response = self.request(MessageType::GetPageDimensions, &payload, true, cancel)?;
        let mut reader = parse_ok(&response)?;
        let width_points = reader.f64().map_err(protocol_error)?;
        let height_points = reader.f64().map_err(protocol_error)?;
        reader.finish().map_err(protocol_error)?;
        if !(width_points.is_finite()
            && height_points.is_finite()
            && width_points > 0.0
            && height_points > 0.0)
        {
            return Err(PdfError::Backend(
                "Auxiliary process returned invalid page dimensions".into(),
            ));
        }
        Ok(PageDimensions {
            width_points,
            height_points,
        })
    }

    fn render(&mut self, page: u32, cancel: &Cancellation) -> Result<Frame, PdfError> {
        self.render_at_width(page, 1400, cancel)
    }

    fn render_at_width(
        &mut self,
        page: u32,
        width: u32,
        cancel: &Cancellation,
    ) -> Result<Frame, PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page).u32(width);
            writer.into_vec()
        };
        let response = self.request(MessageType::RenderPage, &payload, true, cancel)?;
        let mut reader = parse_ok(&response)?;
        let frame_page = reader.u32().map_err(protocol_error)?;
        let count = reader.u32().map_err(protocol_error)?;
        let frame_width = reader.i32().map_err(protocol_error)?;
        let frame_height = reader.i32().map_err(protocol_error)?;
        if !(1..=crate::engine::raster::MAX_PDFIUM_WIDTH as i32).contains(&frame_width)
            || !(1..=crate::engine::raster::MAX_HEIGHT as i32).contains(&frame_height)
            || u64::from(frame_width as u32) * u64::from(frame_height as u32)
                > crate::engine::raster::MAX_PIXELS
        {
            return Err(PdfError::Render(
                "Auxiliary process returned invalid bitmap dimensions".into(),
            ));
        }
        let expected = (frame_width as usize)
            .checked_mul(frame_height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| PdfError::Render("Auxiliary bitmap size overflow".into()))?;
        let pixels = reader.rest();
        if pixels.len() != expected {
            return Err(PdfError::Render(
                "Auxiliary bitmap size does not match its dimensions".into(),
            ));
        }
        let frame = Frame {
            page: frame_page,
            count,
            width: frame_width,
            height: frame_height,
            pixels: pixels.to_vec(),
        };
        self.page_count = count;
        Ok(frame)
    }

    fn render_for_export(
        &mut self,
        page: u32,
        dpi: u32,
        cancel: &Cancellation,
    ) -> Result<Frame, PdfError> {
        if !(72..=600).contains(&dpi) {
            return Err(PdfError::InvalidPage);
        }
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page).u32(dpi);
            writer.into_vec()
        };
        let response = self.request(MessageType::RenderForExport, &payload, true, cancel)?;
        let mut reader = parse_ok(&response)?;
        let frame_page = reader.u32().map_err(protocol_error)?;
        let count = reader.u32().map_err(protocol_error)?;
        let frame_width = reader.i32().map_err(protocol_error)?;
        let frame_height = reader.i32().map_err(protocol_error)?;
        let max_side = crate::encode::MAX_EXPORT_SIDE as i32;
        if !(1..=max_side).contains(&frame_width)
            || !(1..=max_side).contains(&frame_height)
            || u64::from(frame_width as u32) * u64::from(frame_height as u32)
                > crate::encode::MAX_EXPORT_PIXELS
        {
            return Err(PdfError::Render(
                "Auxiliary process returned invalid export dimensions".into(),
            ));
        }
        let expected = (frame_width as usize)
            .checked_mul(frame_height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| PdfError::Render("Auxiliary export size overflow".into()))?;
        let pixels = reader.rest();
        if pixels.len() != expected {
            return Err(PdfError::Render(
                "Auxiliary export size does not match its dimensions".into(),
            ));
        }
        self.page_count = count;
        Ok(Frame {
            page: frame_page,
            count,
            width: frame_width,
            height: frame_height,
            pixels: pixels.to_vec(),
        })
    }

    fn extract_text(&mut self, page: u32, cancel: &Cancellation) -> Result<String, PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page);
            writer.into_vec()
        };
        let response = self.request(MessageType::ExtractText, &payload, true, cancel)?;
        let mut reader = parse_ok(&response)?;
        let text = reader.string().map_err(protocol_error)?;
        reader.finish().map_err(protocol_error)?;
        Ok(text)
    }

    fn text_page(&mut self, page: u32, cancel: &Cancellation) -> Result<TextPage, PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page);
            writer.into_vec()
        };
        let response = self.request(MessageType::GetTextPage, &payload, true, cancel)?;
        let mut reader = parse_ok(&response)?;
        let text = read_text_page(&mut reader).map_err(protocol_error)?;
        reader.finish().map_err(protocol_error)?;
        Ok(text)
    }

    fn editable(&self) -> bool {
        self.info.editable
    }

    fn move_pages(
        &mut self,
        page_indices: &[u32],
        dest_page_index: u32,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.indices(page_indices).u32(dest_page_index);
            writer.into_vec()
        };
        self.mutate(MessageType::MovePages, &payload, cancel)
    }

    fn delete_pages(
        &mut self,
        page_indices: &[u32],
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.indices(page_indices);
            writer.into_vec()
        };
        self.mutate(MessageType::DeletePages, &payload, cancel)
    }

    fn page_rotation(&mut self, page: u32, cancel: &Cancellation) -> Result<u8, PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page);
            writer.into_vec()
        };
        let response = self.request(MessageType::GetPageRotation, &payload, true, cancel)?;
        let mut reader = parse_ok(&response)?;
        let rotation = reader.u8().map_err(protocol_error)?;
        reader.finish().map_err(protocol_error)?;
        if rotation > 3 {
            return Err(PdfError::Backend(
                "Auxiliary process returned an invalid page rotation".into(),
            ));
        }
        Ok(rotation)
    }

    fn annotate(&self) -> bool {
        self.info.annotate
    }

    #[allow(clippy::too_many_arguments)]
    fn add_annotation(
        &mut self,
        page: u32,
        kind: AnnotationKind,
        color: AnnotationColor,
        rects: &[TextRect],
        contents: Option<&str>,
        stroke: Option<&AnnotationStroke>,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        if rects.len() > 512 || rects.iter().any(|rect| !rect.is_valid()) {
            return Err(PdfError::InvalidPage);
        }
        if !AnnotationStroke::valid_for(kind, stroke) {
            return Err(PdfError::InvalidPage);
        }
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page);
            writer.u8(kind as u8);
            writer.u8(color.red);
            writer.u8(color.green);
            writer.u8(color.blue);
            writer.u8(color.alpha);
            writer.u32(rects.len() as u32);
            for rect in rects {
                writer.f64(rect.left);
                writer.f64(rect.top);
                writer.f64(rect.right);
                writer.f64(rect.bottom);
            }
            match contents {
                Some(text) => {
                    writer.u8(1);
                    writer.string(text);
                }
                None => {
                    writer.u8(0);
                }
            }
            match stroke {
                Some(stroke) => {
                    writer.u8(1).f64(f64::from(stroke.width));
                    writer.u32(stroke.paths.len() as u32);
                    for path in &stroke.paths {
                        writer.u32(path.len() as u32);
                        for &(x, y) in path {
                            writer.f64(x).f64(y);
                        }
                    }
                }
                None => {
                    writer.u8(0);
                }
            }
            writer.into_vec()
        };
        self.mutate(MessageType::AddAnnotation, &payload, cancel)
    }

    fn list_annotations(&mut self, cancel: &Cancellation) -> Result<Vec<AnnotationInfo>, PdfError> {
        let response = self.request(MessageType::ListAnnotations, &[], true, cancel)?;
        let mut reader = parse_ok(&response)?;
        let protocol =
            |error: String| PdfError::Backend(format!("Malformed IPC annotation list: {error}"));
        let count = reader.u32().map_err(protocol)?;
        if count > 10_000 {
            return Err(PdfError::Backend("Annotation list is too large".into()));
        }
        let mut items = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let page = reader.u32().map_err(protocol)?;
            let index = reader.u32().map_err(protocol)?;
            let kind = reader.u8().map_err(protocol)?;
            let kind = AnnotationKind::from_u8(kind)
                .ok_or_else(|| PdfError::Backend("Unknown annotation type in IPC reply".into()))?;
            let red = reader.u8().map_err(protocol)?;
            let green = reader.u8().map_err(protocol)?;
            let blue = reader.u8().map_err(protocol)?;
            let alpha = reader.u8().map_err(protocol)?;
            let left = reader.f64().map_err(protocol)?;
            let top = reader.f64().map_err(protocol)?;
            let right = reader.f64().map_err(protocol)?;
            let bottom = reader.f64().map_err(protocol)?;
            let width = reader.f64().map_err(protocol)?;
            let contents = reader.string().map_err(protocol)?;
            let width = (width > 0.0 && width.is_finite()).then_some(width as f32);
            items.push(AnnotationInfo {
                page,
                index,
                kind,
                color: AnnotationColor {
                    red,
                    green,
                    blue,
                    alpha,
                },
                rect: TextRect {
                    left,
                    top,
                    right,
                    bottom,
                },
                contents,
                width,
            });
        }
        reader.finish().map_err(protocol)?;
        Ok(items)
    }

    fn update_annotation(
        &mut self,
        page: u32,
        index: u32,
        color: Option<AnnotationColor>,
        contents: Option<&str>,
        width: Option<f32>,
        bounds: Option<TextRect>,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        if width.is_some_and(|value| !value.is_finite() || !(0.25..=32.0).contains(&value)) {
            return Err(PdfError::InvalidPage);
        }
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page).u32(index);
            match color {
                Some(color) => {
                    writer
                        .u8(1)
                        .u8(color.red)
                        .u8(color.green)
                        .u8(color.blue)
                        .u8(color.alpha);
                }
                None => {
                    writer.u8(0).u8(0).u8(0).u8(0).u8(0);
                }
            }
            match contents {
                Some(text) => {
                    writer.u8(1).string(text);
                }
                None => {
                    writer.u8(0);
                }
            }
            match width {
                Some(width) => {
                    writer.u8(1).f64(f64::from(width));
                }
                None => {
                    writer.u8(0).f64(0.0);
                }
            }
            if let Some(bounds) = bounds {
                writer
                    .f64(bounds.left)
                    .f64(bounds.top)
                    .f64(bounds.right)
                    .f64(bounds.bottom);
            }
            writer.into_vec()
        };
        self.mutate(MessageType::UpdateAnnotation, &payload, cancel)
    }

    fn remove_annotation(
        &mut self,
        page: u32,
        index: u32,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page).u32(index);
            writer.into_vec()
        };
        self.mutate(MessageType::RemoveAnnotation, &payload, cancel)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_text_with_font(
        &mut self,
        page: u32,
        text: &str,
        x: f64,
        y: f64,
        size: f32,
        font: crate::engine::TextFont,
        color: AnnotationColor,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let text: String = text
            .chars()
            .filter(|ch| *ch != '\0' && *ch != '\r' && *ch != '\n')
            .take(512)
            .collect();
        if text.trim().is_empty()
            || !x.is_finite()
            || !y.is_finite()
            || !(0.0..=1.0).contains(&x)
            || !(0.0..=1.0).contains(&y)
            || !size.is_finite()
            || !(4.0..=144.0).contains(&size)
        {
            return Err(PdfError::InvalidPage);
        }
        let payload = {
            let mut writer = PayloadWriter::new();
            writer
                .u32(page)
                .f64(x)
                .f64(y)
                .f64(f64::from(size))
                .u8(color.red)
                .u8(color.green)
                .u8(color.blue)
                .u8(color.alpha)
                .string(&text);
            if font != crate::engine::TextFont::Helvetica {
                writer.u8(font as u8);
            }
            writer.into_vec()
        };
        self.mutate(MessageType::InsertText, &payload, cancel)
    }

    fn add_text_overlays(
        &mut self,
        page: u32,
        overlays: &[crate::engine::TextOverlay],
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        if overlays.is_empty()
            || overlays.len() > 32
            || !overlays.iter().all(crate::engine::TextOverlay::validate)
        {
            return Err(PdfError::InvalidPage);
        }
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page).u8(overlays.len() as u8);
            for overlay in overlays {
                writer
                    .string(&overlay.text)
                    .f64(overlay.x)
                    .f64(overlay.y)
                    .f64(f64::from(overlay.size))
                    .u8(overlay.font as u8)
                    .u8(overlay.color.red)
                    .u8(overlay.color.green)
                    .u8(overlay.color.blue)
                    .u8(overlay.color.alpha)
                    .f64(f64::from(overlay.rotation))
                    .u8(overlay.align.to_u8());
            }
            writer.into_vec()
        };
        self.mutate(MessageType::AddTextOverlays, &payload, cancel)
    }

    fn list_form_fields(
        &mut self,
        page: u32,
        cancel: &Cancellation,
    ) -> Result<Vec<crate::engine::FormField>, PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page);
            writer.into_vec()
        };
        let response = self.request(MessageType::ListFormFields, &payload, true, cancel)?;
        let mut reader = parse_ok(&response)?;
        let count = reader.u32().map_err(protocol_error)?;
        if count > 2048 {
            return Err(protocol_error("too many form fields".into()));
        }
        let mut fields = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let index = reader.u32().map_err(protocol_error)?;
            let kind = match reader.u8().map_err(protocol_error)? {
                0 => crate::engine::FormFieldKind::Text,
                1 => crate::engine::FormFieldKind::Checkbox,
                2 => crate::engine::FormFieldKind::Radio,
                3 => crate::engine::FormFieldKind::Combo,
                4 => crate::engine::FormFieldKind::List,
                5 => crate::engine::FormFieldKind::Other,
                _ => return Err(protocol_error("invalid form field kind".into())),
            };
            let name = reader.string().map_err(protocol_error)?;
            let value = reader.string().map_err(protocol_error)?;
            let checked = reader.u8().map_err(protocol_error)? != 0;
            let read_only = reader.u8().map_err(protocol_error)? != 0;
            let left = reader.f64().map_err(protocol_error)?;
            let top = reader.f64().map_err(protocol_error)?;
            let right = reader.f64().map_err(protocol_error)?;
            let bottom = reader.f64().map_err(protocol_error)?;
            let option_count = reader.u8().map_err(protocol_error)? as usize;
            let mut options = Vec::with_capacity(option_count);
            for _ in 0..option_count {
                options.push(reader.string().map_err(protocol_error)?);
            }
            let selected_count = reader.u8().map_err(protocol_error)? as usize;
            let mut selected_options = Vec::with_capacity(selected_count);
            for _ in 0..selected_count {
                selected_options.push(reader.u32().map_err(protocol_error)?);
            }
            let valid = [left, top, right, bottom]
                .iter()
                .all(|value| value.is_finite() && (0.0..=1.0).contains(value))
                && left <= right
                && top <= bottom;
            if !valid {
                return Err(protocol_error("invalid form field rectangle".into()));
            }
            fields.push(crate::engine::FormField {
                index,
                kind,
                name,
                value,
                checked,
                read_only,
                options,
                selected_options,
                rect: crate::text::TextRect {
                    left,
                    top,
                    right,
                    bottom,
                },
            });
        }
        reader.finish().map_err(protocol_error)?;
        Ok(fields)
    }

    fn set_form_text(
        &mut self,
        page: u32,
        field: u32,
        text: &str,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        if text.chars().count() > 1024 || field > 4095 {
            return Err(PdfError::InvalidPage);
        }
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page).u32(field).string(text);
            writer.into_vec()
        };
        self.mutate(MessageType::SetFormText, &payload, cancel)
    }

    fn add_ocr_text_layer(
        &mut self,
        page: u32,
        words: &[crate::engine::OcrWord],
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        if words.is_empty() || words.len() > 3_000 {
            return Err(PdfError::InvalidPage);
        }
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page).u32(words.len() as u32);
            for word in words {
                writer
                    .string(&word.text)
                    .f64(word.x0)
                    .f64(word.y0)
                    .f64(word.x1)
                    .f64(word.y1);
            }
            writer.into_vec()
        };
        self.mutate(MessageType::AddOcrTextLayer, &payload, cancel)
    }

    fn compress_images(
        &mut self,
        max_dpi: u32,
        quality: u8,
        cancel: &Cancellation,
    ) -> Result<u32, PdfError> {
        if !(72..=600).contains(&max_dpi) || !(40..=95).contains(&quality) {
            return Err(PdfError::InvalidPage);
        }
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(max_dpi).u8(quality);
            writer.into_vec()
        };
        let response = self.request(MessageType::CompressImages, &payload, false, cancel)?;
        let mut reader = parse_ok(&response)?;
        let count = reader.u32().map_err(protocol_error)?;
        let images = reader.u32().map_err(protocol_error)?;
        reader.finish().map_err(protocol_error)?;
        self.page_count = count;
        Ok(images)
    }

    fn compress_objects(
        &mut self,
        page: u32,
        max_dpi: u32,
        quality: u8,
        start: u32,
        limit: u32,
        cancel: &Cancellation,
    ) -> Result<CompressBatch, PdfError> {
        if !(72..=600).contains(&max_dpi) || !(40..=95).contains(&quality) || limit == 0 {
            return Err(PdfError::InvalidPage);
        }
        let payload = {
            let mut writer = PayloadWriter::new();
            writer
                .u32(page)
                .u32(max_dpi)
                .u8(quality)
                .u32(start)
                .u32(limit);
            writer.into_vec()
        };
        let response = self.request(MessageType::CompressObjects, &payload, false, cancel)?;
        let mut reader = parse_ok(&response)?;
        let count = reader.u32().map_err(protocol_error)?;
        let next = reader.u32().map_err(protocol_error)?;
        let total = reader.u32().map_err(protocol_error)?;
        let replaced = reader.u32().map_err(protocol_error)?;
        reader.finish().map_err(protocol_error)?;
        self.page_count = count;
        Ok(CompressBatch {
            next,
            total,
            replaced,
        })
    }

    fn toggle_form_field(
        &mut self,
        page: u32,
        field: u32,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page).u32(field);
            writer.into_vec()
        };
        self.mutate(MessageType::ToggleFormField, &payload, cancel)
    }

    fn select_form_option(
        &mut self,
        page: u32,
        field: u32,
        option: u32,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        if option > 255 {
            return Err(PdfError::InvalidPage);
        }
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page).u32(field).u32(option);
            writer.into_vec()
        };
        self.mutate(MessageType::SelectFormOption, &payload, cancel)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_image_watermark(
        &mut self,
        image: &mut crate::engine::WatermarkImage,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let mut writer = PayloadWriter::new();
        writer
            .u32(image.width)
            .u32(image.height)
            .bytes(&image.pixels);
        self.mutate(
            MessageType::PrepareImageWatermark,
            &writer.into_vec(),
            cancel,
        )
    }

    fn place_image_watermark(
        &mut self,
        page: u32,
        placement: crate::engine::WatermarkPlacement,
        scale: f64,
        last: bool,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let mut writer = PayloadWriter::new();
        writer
            .u32(page)
            .u8(placement.position)
            .f64(placement.margin)
            .f64(placement.rotation)
            .f64(scale)
            .u8(u8::from(last));
        self.mutate(MessageType::PlaceImageWatermark, &writer.into_vec(), cancel)
    }

    fn place_image_watermark_batch(
        &mut self,
        pages: &[u32],
        placement: crate::engine::WatermarkPlacement,
        scale: f64,
        last: bool,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        if pages.is_empty() || pages.len() > crate::engine::WATERMARK_BATCH_PAGES {
            return Err(PdfError::InvalidPage);
        }
        let mut writer = PayloadWriter::new();
        writer.u32(pages.len() as u32);
        for &page in pages {
            writer.u32(page);
        }
        writer
            .u8(placement.position)
            .f64(placement.margin)
            .f64(placement.rotation)
            .f64(scale)
            .u8(u8::from(last));
        self.mutate(
            MessageType::PlaceImageWatermarkBatch,
            &writer.into_vec(),
            cancel,
        )
    }

    fn insert_image(
        &mut self,
        page: u32,
        data: &[u8],
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        if data.is_empty()
            || data.len() > crate::engine::MAX_IMAGE_BYTES
            || crate::engine::image_dimensions(data).is_none()
            || !x.is_finite()
            || !y.is_finite()
            || !width.is_finite()
            || !height.is_finite()
            || !(0.0..=1.0).contains(&x)
            || !(0.0..=1.0).contains(&y)
            || width <= 0.0
            || height <= 0.0
            || x + width > 1.0001
            || y + height > 1.0001
        {
            return Err(PdfError::InvalidPage);
        }
        let payload = {
            let mut writer = PayloadWriter::new();
            writer
                .u32(page)
                .f64(x)
                .f64(y)
                .f64(width)
                .f64(height)
                .u32(data.len() as u32)
                .bytes(data);
            writer.into_vec()
        };
        self.mutate(MessageType::InsertImage, &payload, cancel)
    }

    fn list_page_objects(
        &mut self,
        page: u32,
        cancel: &Cancellation,
    ) -> Result<Vec<PageObjectInfo>, PdfError> {
        cancel.check()?;
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page);
            writer.into_vec()
        };
        let response = self.request(MessageType::ListPageObjects, &payload, false, cancel)?;
        cancel.check()?;
        let mut reader = parse_ok(&response)?;
        let protocol =
            |error: String| PdfError::Backend(format!("Malformed IPC object list: {error}"));
        let count = reader.u32().map_err(protocol)? as usize;
        if count > MAX_PAGE_OBJECTS {
            return Err(PdfError::Backend("Page object list is too large".into()));
        }
        let mut objects = Vec::with_capacity(count);
        for _ in 0..count {
            let page = reader.u32().map_err(protocol)?;
            let generation = reader.u64().map_err(protocol)?;
            let index = reader.u32().map_err(protocol)?;
            let kind = PageObjectKind::from_u8(reader.u8().map_err(protocol)?)
                .ok_or_else(|| PdfError::Backend("Unknown page object kind in IPC reply".into()))?;
            let bounds = TextRect {
                left: reader.f64().map_err(protocol)?,
                top: reader.f64().map_err(protocol)?,
                right: reader.f64().map_err(protocol)?,
                bottom: reader.f64().map_err(protocol)?,
            };
            if !bounds.is_valid() {
                return Err(PdfError::Backend(
                    "Invalid object bounds in IPC reply".into(),
                ));
            }
            let mut matrix = [0.0f32; 6];
            for value in &mut matrix {
                let raw = reader.f64().map_err(protocol)?;
                if !raw.is_finite() || raw.abs() > 1e9 {
                    return Err(PdfError::Backend(
                        "Invalid object matrix in IPC reply".into(),
                    ));
                }
                *value = raw as f32;
            }
            let has_color = reader.u8().map_err(protocol)? != 0;
            let red = reader.u8().map_err(protocol)?;
            let green = reader.u8().map_err(protocol)?;
            let blue = reader.u8().map_err(protocol)?;
            let alpha = reader.u8().map_err(protocol)?;
            let color = has_color.then_some(AnnotationColor {
                red,
                green,
                blue,
                alpha,
            });
            let has_text = reader.u8().map_err(protocol)? != 0;
            let text = reader.string().map_err(protocol)?;
            if text.chars().count() > MAX_OBJECT_TEXT_CHARS {
                return Err(PdfError::Backend("Object text exceeds limit".into()));
            }
            let text = has_text.then_some(text);
            let has_font = reader.u8().map_err(protocol)? != 0;
            let font = reader.string().map_err(protocol)?;
            if font.len() > 256 {
                return Err(PdfError::Backend("Object font name exceeds limit".into()));
            }
            let font = has_font.then_some(font);
            let has_font_size = reader.u8().map_err(protocol)? != 0;
            let raw_size = reader.f64().map_err(protocol)?;
            let font_size = if has_font_size {
                if !raw_size.is_finite() || !(0.0..=10_000.0).contains(&raw_size) {
                    return Err(PdfError::Backend("Invalid font size in IPC reply".into()));
                }
                Some(raw_size as f32)
            } else {
                None
            };
            let has_pixels = reader.u8().map_err(protocol)? != 0;
            let pixel_width = reader.u32().map_err(protocol)?;
            let pixel_height = reader.u32().map_err(protocol)?;
            if has_pixels
                && (pixel_width == 0
                    || pixel_height == 0
                    || pixel_width > 64_000
                    || pixel_height > 64_000)
            {
                return Err(PdfError::Backend(
                    "Invalid image pixel size in IPC reply".into(),
                ));
            }
            let pixel_size = has_pixels.then_some((pixel_width, pixel_height));
            let transparent = reader.u8().map_err(protocol)? != 0;
            let movable = reader.u8().map_err(protocol)? != 0;
            let resizable = reader.u8().map_err(protocol)? != 0;
            let text_editable = reader.u8().map_err(protocol)? != 0;
            let style_edits = reader.u8().map_err(protocol)?;
            if style_edits & !7 != 0 {
                return Err(PdfError::Backend("Invalid text style capabilities".into()));
            }
            objects.push(PageObjectInfo {
                page,
                generation,
                index,
                kind,
                bounds,
                matrix,
                text,
                font,
                font_size,
                color,
                pixel_size,
                transparent,
                movable,
                resizable,
                text_editable,
                style_edits,
            });
        }
        reader.finish().map_err(protocol)?;
        Ok(objects)
    }

    fn move_object(
        &mut self,
        page: u32,
        index: u32,
        generation: u64,
        dx: f64,
        dy: f64,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        self.move_object_rotated(page, index, generation, dx, dy, 0.0, cancel)
    }

    fn move_object_rotated(
        &mut self,
        page: u32,
        index: u32,
        generation: u64,
        dx: f64,
        dy: f64,
        rotation: f64,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        if !dx.is_finite()
            || !dy.is_finite()
            || dx.abs() > 1.0
            || dy.abs() > 1.0
            || !(-180.0..=180.0).contains(&rotation)
        {
            return Err(PdfError::InvalidPage);
        }
        let mut writer = PayloadWriter::new();
        writer.u32(page).u32(index).u64(generation).f64(dx).f64(dy);
        if rotation != 0.0 {
            writer.f64(rotation);
        }
        self.mutate(MessageType::MoveObject, &writer.into_vec(), cancel)
    }

    fn scale_object(
        &mut self,
        page: u32,
        index: u32,
        generation: u64,
        sx: f64,
        sy: f64,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        if !sx.is_finite()
            || !sy.is_finite()
            || !(0.05..=20.0).contains(&sx)
            || !(0.05..=20.0).contains(&sy)
        {
            return Err(PdfError::InvalidPage);
        }
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page).u32(index).u64(generation).f64(sx).f64(sy);
            writer.into_vec()
        };
        self.mutate(MessageType::ScaleObject, &payload, cancel)
    }

    fn remove_object(
        &mut self,
        page: u32,
        index: u32,
        generation: u64,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page).u32(index).u64(generation);
            writer.into_vec()
        };
        self.mutate(MessageType::RemoveObject, &payload, cancel)
    }

    fn edit_text_style(
        &mut self,
        page: u32,
        index: u32,
        generation: u64,
        edit: TextStyleEdit,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let mut writer = PayloadWriter::new();
        writer.u32(page).u32(index).u64(generation).u8(edit.flag());
        match edit {
            TextStyleEdit::Font(font) => {
                writer.u8(font as u8);
            }
            TextStyleEdit::Size(size) => {
                writer.f64(f64::from(size));
            }
            TextStyleEdit::Color(color) => {
                writer
                    .u8(color.red)
                    .u8(color.green)
                    .u8(color.blue)
                    .u8(color.alpha);
            }
        }
        self.mutate(MessageType::EditTextStyle, &writer.into_vec(), cancel)
    }

    fn object_layers(
        &mut self,
        page: u32,
        index: u32,
        generation: u64,
        [width, height]: [i32; 2],
        cancel: &Cancellation,
    ) -> Result<ObjectLayers, PdfError> {
        let mut writer = PayloadWriter::new();
        writer
            .u32(page)
            .u32(index)
            .u64(generation)
            .i32(width)
            .i32(height);
        let response = self.request(MessageType::ObjectLayers, &writer.into_vec(), true, cancel)?;
        let mut reader = parse_ok(&response)?;
        let width = reader.i32().map_err(protocol_error)?;
        let height = reader.i32().map_err(protocol_error)?;
        let length = ObjectLayers::byte_len(width, height).ok_or(PdfError::InvalidPage)?;
        let pixels = reader.rest();
        if pixels.len() != length * 2 {
            return Err(PdfError::Render("Malformed object layers".into()));
        }
        let (background, foreground) = pixels.split_at(length);
        Ok(ObjectLayers {
            width,
            height,
            background: background.to_vec(),
            foreground: foreground.to_vec(),
        })
    }

    fn set_object_text(
        &mut self,
        page: u32,
        index: u32,
        generation: u64,
        text: &str,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let text: String = text
            .chars()
            .filter(|ch| *ch != '\0')
            .take(MAX_OBJECT_TEXT_CHARS)
            .collect();
        if text.trim().is_empty() || text.contains(['\r', '\n']) {
            return Err(PdfError::InvalidPage);
        }
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page).u32(index).u64(generation).string(&text);
            writer.into_vec()
        };
        self.mutate(MessageType::SetObjectText, &payload, cancel)
    }

    fn set_page_rotation(
        &mut self,
        page: u32,
        quarter_turns: u8,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page).u8(quarter_turns);
            writer.into_vec()
        };
        self.mutate(MessageType::SetPageRotation, &payload, cancel)
    }

    fn insert_blank_page(&mut self, index: u32, cancel: &Cancellation) -> Result<(), PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(index);
            writer.into_vec()
        };
        self.mutate(MessageType::InsertBlankPage, &payload, cancel)
    }

    fn duplicate_page(
        &mut self,
        page: u32,
        dest_index: u32,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.u32(page).u32(dest_index);
            writer.into_vec()
        };
        self.mutate(MessageType::DuplicatePage, &payload, cancel)
    }

    fn import_pages(
        &mut self,
        source: &Path,
        range: Option<&str>,
        indices: Option<&[u32]>,
        dest_index: u32,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        if (range.is_some() && indices.is_some())
            || range.is_some_and(|range| range.len() > 64)
            || indices.is_some_and(|indices| indices.len() > 100_000)
        {
            return Err(PdfError::InvalidPage);
        }
        cancel.check()?;
        let mut writer = PayloadWriter::new();
        let response = if self.connection.profile.is_some() {
            let file = open_grant(source)?;
            let connection = Arc::clone(&self.connection);
            let mut state = connection.lock();
            if !state
                .current
                .as_ref()
                .is_some_and(|current| current.sequence == self.sequence)
            {
                return Err(PdfError::Backend(
                    "Auxiliary document instance was lost".into(),
                ));
            }
            let Some(running) = &state.running else {
                return Err(PdfError::Backend("Auxiliary process unavailable".into()));
            };
            let handle = running.child.grant_read_file(&file).map_err(|error| {
                PdfError::Access(format!("Cannot grant import source: {error}"))
            })?;
            writer.u64(self.sequence).u64(handle);
            write_import(&mut writer, range, indices, dest_index);
            self.bound = true;
            connection.exchange(&mut state, MessageType::ImportPages, &writer.into_vec())?
        } else {
            writer.string(&source.to_string_lossy());
            write_import(&mut writer, range, indices, dest_index);
            self.request(MessageType::ImportPages, &writer.into_vec(), false, cancel)?
        };
        cancel.check()?;
        self.apply_mutation_reply(&response)
    }

    fn extract_pages(
        &mut self,
        page_indices: &[u32],
        writer: &mut dyn Write,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let payload = {
            let mut writer = PayloadWriter::new();
            writer.indices(page_indices);
            writer.into_vec()
        };
        let response = self.request(MessageType::ExtractPages, &payload, true, cancel)?;
        let reader = parse_ok(&response)?;
        let bytes = reader.rest();
        if bytes.is_empty() {
            return Err(PdfError::Backend(
                "Auxiliary process returned an empty extracted PDF".into(),
            ));
        }
        writer.write_all(bytes).map_err(|error| {
            PdfError::Access(format!("Cannot write the extracted PDF: {error}"))
        })?;
        cancel.check()?;
        Ok(())
    }

    fn save_as_copy(
        &mut self,
        writer: &mut dyn Write,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        let response = self.request(MessageType::SaveAs, &[], false, cancel)?;
        let reader = parse_ok(&response)?;
        let bytes = reader.rest();
        if bytes.is_empty() {
            return Err(PdfError::Backend(
                "Auxiliary process returned an empty PDF copy".into(),
            ));
        }
        writer
            .write_all(bytes)
            .map_err(|error| PdfError::Access(format!("Cannot write the PDF copy: {error}")))?;
        cancel.check()?;
        Ok(())
    }
}

fn write_import(
    writer: &mut PayloadWriter,
    range: Option<&str>,
    indices: Option<&[u32]>,
    dest: u32,
) {
    match (range, indices) {
        (Some(text), _) => {
            writer.u8(2).string(text);
        }
        (None, Some(list)) => {
            writer.u8(1).indices(list);
        }
        (None, None) => {
            writer.u8(0);
        }
    }
    writer.u32(dest);
}
