use crate::{
    ocr_helper, pdf,
    tabs::{DocId, Ticket},
    win::{H, PostMessageW},
};
use rspdf::engine::{ObjectLayers, TextStyleEdit};
use rspdf::{
    auxiliary_client::AuxiliaryEngine,
    encode::{ImageFormat, encode_frame},
    engine::{
        AnnotationColor, AnnotationInfo, AnnotationKind, Cancellation, Capabilities, Frame,
        OcrWord, PageDimensions, PageObjectInfo, PdfDocument, PdfEngine, PdfError, TextAlign,
        TextFont, TextOverlay,
    },
    startup_trace::mark,
    text::{MAX_EXPORT_BYTES, MAX_MATCHES, SearchQuery, TextMatch, TextPage, TextRect},
    transaction,
};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

pub const READY: u32 = 0x8001;
const THUMBNAIL_WIDTH: usize = 108;
const THUMBNAIL_HEIGHT: usize = 192;

pub enum Backend {
    System,
    Auxiliary { dll: PathBuf, diagnostic_lua: bool },
}

#[allow(dead_code)]
pub enum Request {
    Unlock {
        id: Ticket,
        path: PathBuf,
        password: rspdf::engine::Password,
        cancel: Cancellation,
    },
    Render {
        id: Ticket,
        path: PathBuf,
        page: u32,
        viewport: Option<[i32; 3]>,
        cancel: Cancellation,
    },
    Search {
        id: Ticket,
        path: PathBuf,
        query: SearchQuery,
        cancel: Cancellation,
    },
    Export {
        id: Ticket,
        path: PathBuf,
        output: PathBuf,
        overwrite: bool,
        page: Option<u32>,
        cancel: Cancellation,
    },
    MovePages {
        id: Ticket,
        path: PathBuf,
        page_indices: Vec<u32>,
        dest_page_index: u32,
        cancel: Cancellation,
    },
    DeletePages {
        id: Ticket,
        path: PathBuf,
        page_indices: Vec<u32>,
        cancel: Cancellation,
    },
    SetPageRotation {
        id: Ticket,
        path: PathBuf,
        page: u32,
        quarter_turns: u8,
        cancel: Cancellation,
    },
    InsertBlankPage {
        id: Ticket,
        path: PathBuf,
        index: u32,
        cancel: Cancellation,
    },
    DuplicatePage {
        id: Ticket,
        path: PathBuf,
        page: u32,
        dest_index: u32,
        cancel: Cancellation,
    },
    ImportPages {
        id: Ticket,
        path: PathBuf,
        source: PathBuf,
        page_range: Option<String>,
        page_indices: Option<Vec<u32>>,
        dest_index: u32,
        cancel: Cancellation,
    },
    AddWatermark {
        id: Ticket,
        path: PathBuf,
        pages: Vec<u32>,
        placement: rspdf::engine::WatermarkPlacement,
        content: WatermarkContent,
        cancel: Cancellation,
    },
    WatermarkCopy {
        id: Ticket,
        path: PathBuf,
        destination: PathBuf,
        protected: Vec<PathBuf>,
        settings: Arc<crate::watermark_dialog::Settings>,
        cancel: Cancellation,
    },
    RunOcr {
        id: Ticket,
        path: PathBuf,
        pages: Vec<u32>,
        language: String,
        cancel: Cancellation,
    },
    ApplyOcrLayer {
        id: Ticket,
        path: PathBuf,
        pages: Vec<OcrPage>,
        cancel: Cancellation,
    },
    AddHeaderFooter {
        id: Ticket,
        path: PathBuf,
        pages: Vec<u32>,
        template: String,
        footer: bool,
        size: f32,
        cancel: Cancellation,
    },
    AddPageFurniture {
        id: Ticket,
        path: PathBuf,
        pages: Vec<u32>,
        entries: Vec<(u8, String)>,
        font: TextFont,
        size: f32,
        color: AnnotationColor,
        margin: f64,
        start: u32,
        relative: bool,
        cancel: Cancellation,
    },
    AddNumbering {
        id: Ticket,
        path: PathBuf,
        pages: Vec<u32>,
        format: NumberFormat,
        start: u32,
        position: MarkPosition,
        size: f32,
        font: TextFont,
        color: AnnotationColor,
        spanish: bool,
        cancel: Cancellation,
    },
    PrintPreview {
        id: Ticket,
        path: PathBuf,
        page: u32,
        dpi: u32,
        grayscale: bool,
        cancel: Cancellation,
    },
    PrintDocument {
        id: Ticket,
        path: PathBuf,
        plan: crate::print::PrintPlan,
        cancel: Cancellation,
    },
    CompressPdf {
        id: Ticket,
        path: PathBuf,
        destination: PathBuf,
        overwrite: bool,
        protected: Vec<PathBuf>,
        max_dpi: u32,
        quality: u8,
        cancel: Cancellation,
    },
    SaveAsCopy {
        id: Ticket,
        path: PathBuf,
        destination: PathBuf,
        overwrite: bool,
        protected: Vec<PathBuf>,
        cancel: Cancellation,
    },
    /// Adds a real PDF annotation on one page and records a history state.
    AddAnnotation {
        id: Ticket,
        path: PathBuf,
        page: u32,
        kind: AnnotationKind,
        color: AnnotationColor,
        rects: Vec<rspdf::text::TextRect>,
        contents: Option<String>,
        stroke: Option<rspdf::engine::AnnotationStroke>,
        cancel: Cancellation,
    },
    ListAnnotations {
        id: Ticket,
        path: PathBuf,
        cancel: Cancellation,
    },
    UpdateAnnotation {
        id: Ticket,
        path: PathBuf,
        page: u32,
        index: u32,
        color: Option<AnnotationColor>,
        contents: Option<String>,
        width: Option<f32>,
        bounds: Option<TextRect>,
        cancel: Cancellation,
    },
    RemoveAnnotation {
        id: Ticket,
        path: PathBuf,
        page: u32,
        index: u32,
        cancel: Cancellation,
    },
    InsertText {
        id: Ticket,
        path: PathBuf,
        page: u32,
        text: String,
        x: f64,
        y: f64,
        size: f32,
        font: rspdf::engine::TextFont,
        color: AnnotationColor,
        cancel: Cancellation,
    },
    InsertImage {
        id: Ticket,
        path: PathBuf,
        page: u32,
        data: Vec<u8>,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        cancel: Cancellation,
    },
    ListPageObjects {
        id: Ticket,
        path: PathBuf,
        page: u32,
        cancel: Cancellation,
    },
    ListFormFields {
        id: Ticket,
        path: PathBuf,
        page: u32,
        cancel: Cancellation,
    },
    SetFormText {
        id: Ticket,
        path: PathBuf,
        page: u32,
        field: u32,
        text: String,
        cancel: Cancellation,
    },
    ToggleFormField {
        id: Ticket,
        path: PathBuf,
        page: u32,
        field: u32,
        cancel: Cancellation,
    },
    SelectFormOption {
        id: Ticket,
        path: PathBuf,
        page: u32,
        field: u32,
        option: u32,
        cancel: Cancellation,
    },
    MoveObject {
        id: Ticket,
        path: PathBuf,
        page: u32,
        index: u32,
        generation: u64,
        dx: f64,
        dy: f64,
        rotation: f64,
        cancel: Cancellation,
    },
    ScaleObject {
        id: Ticket,
        path: PathBuf,
        page: u32,
        index: u32,
        generation: u64,
        sx: f64,
        sy: f64,
        cancel: Cancellation,
    },
    RemoveObject {
        id: Ticket,
        path: PathBuf,
        page: u32,
        index: u32,
        generation: u64,
        cancel: Cancellation,
    },
    EditTextStyle {
        id: Ticket,
        path: PathBuf,
        page: u32,
        index: u32,
        generation: u64,
        edit: TextStyleEdit,
        cancel: Cancellation,
    },
    ObjectLayers {
        id: Ticket,
        path: PathBuf,
        page: u32,
        index: u32,
        generation: u64,
        size: [i32; 2],
        cancel: Cancellation,
    },
    SetObjectText {
        id: Ticket,
        path: PathBuf,
        page: u32,
        index: u32,
        generation: u64,
        text: String,
        cancel: Cancellation,
    },
    ExportImages {
        id: Ticket,
        path: PathBuf,
        output: PathBuf,
        pages: Vec<u32>,
        batch: bool,
        dpi: u32,
        format: ImageFormat,
        quality: u8,
        overwrite: bool,
        cancel: Cancellation,
    },
    ExtractPages {
        id: Ticket,
        path: PathBuf,
        indices: Vec<u32>,
        destination: PathBuf,
        overwrite: bool,
        protected: Vec<PathBuf>,
        cancel: Cancellation,
    },
    InspectPdf {
        id: Ticket,
        path: PathBuf,
        cancel: Cancellation,
    },
    CombineDocuments {
        id: Ticket,
        sources: Vec<(PathBuf, Vec<u32>)>,
        destination: PathBuf,
        overwrite: bool,
        protected: Vec<PathBuf>,
        cancel: Cancellation,
    },
    DivideDocument {
        id: Ticket,
        path: PathBuf,
        groups: Vec<Vec<u32>>,
        outputs: Vec<PathBuf>,
        protected: Vec<PathBuf>,
        cancel: Cancellation,
    },
    Undo {
        id: Ticket,
        path: PathBuf,
        cancel: Cancellation,
    },
    Redo {
        id: Ticket,
        path: PathBuf,
        cancel: Cancellation,
    },
    DiscardEdits {
        id: Ticket,
        path: PathBuf,
        cancel: Cancellation,
    },
    /// Extracts text for the presented page after the visible rail has advanced.
    VisibleText {
        id: Ticket,
        path: PathBuf,
        page: u32,
        cancel: Cancellation,
    },
    /// Makes a thumbnail from an available raster or renders it at thumbnail size.
    Thumbnail {
        id: Ticket,
        path: PathBuf,
        page: u32,
        source: Option<Arc<Frame>>,
        cancel: Cancellation,
    },
    /// Reads dimensions and rotation of every page.
    PageInfo {
        id: Ticket,
        path: PathBuf,
        cancel: Cancellation,
    },
    /// Reads page count, dirty flag and undo/redo availability.
    DocumentState {
        id: Ticket,
        path: PathBuf,
        cancel: Cancellation,
    },
    /// Releases the editing history of a document that the UI closed.
    ForgetDocument { document: DocId },
    /// Closes the open engine document but keeps its editing history.
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumberFormat {
    Number,
    PageNumber,
    NumberOfTotal,
    PageOfTotal,
}

#[derive(Clone)]
pub enum WatermarkContent {
    Text {
        text: String,
        font: TextFont,
        size: f32,
        color: AnnotationColor,
    },
    Image {
        image: rspdf::engine::WatermarkImage,
        effect: rspdf::engine::WatermarkEffect,
        scale: f64,
    },
}

pub fn watermark_text_overlay(
    text: &str,
    font: TextFont,
    size: f32,
    color: AnnotationColor,
    placement: rspdf::engine::WatermarkPlacement,
    page @ [width, height]: [f64; 2],
) -> TextOverlay {
    let estimate = match font {
        TextFont::HelveticaBold => 0.56,
        TextFont::Helvetica | TextFont::HelveticaOblique => 0.52,
        TextFont::Times | TextFont::TimesBold | TextFont::TimesItalic => 0.48,
        _ => 0.60,
    };
    let ([cx, cy], fit) = placement.layout(
        page,
        [
            text.chars().count() as f64 * f64::from(size) * estimate,
            f64::from(size),
        ],
    );
    let angle = placement.rotation.to_radians();
    let baseline = f64::from(size) * fit * 0.3;
    TextOverlay {
        text: text.to_owned(),
        x: (cx - angle.sin() * baseline) / width,
        y: (cy + angle.cos() * baseline) / height,
        size: (f64::from(size) * fit) as f32,
        font,
        color,
        rotation: placement.rotation as f32,
        align: TextAlign::Center,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkPosition {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct EditState {
    pub page_count: u32,
    pub dirty: bool,
    pub can_undo: bool,
    pub can_redo: bool,
    pub capabilities: Capabilities,
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct PageInfoEntry {
    pub width_points: f64,
    pub height_points: f64,
    pub rotation: u8,
}

#[derive(Clone, Debug)]
pub struct OcrLine {
    pub text: String,
    pub words: Vec<OcrWord>,
}

#[derive(Clone, Debug)]
pub struct OcrPage {
    pub page: u32,
    pub text: String,
    pub lines: Vec<OcrLine>,
}

#[derive(Clone, Debug)]
pub struct OcrOmission {
    pub page: u32,
    /// 0 = page already has native/invisible text, 1 = no recognized words,
    /// 2 = only words with characters outside WinAnsi.
    pub reason: u8,
}

#[derive(Clone, Debug)]
pub struct OcrLayerStats {
    pub added: u32,
    pub skipped: u32,
    pub omitted: Vec<OcrOmission>,
    pub unrepresentable_words: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct CompressionResult {
    pub original_bytes: u64,
    pub output_bytes: u64,
    pub images: u32,
}

pub enum ResultMessage {
    Unlocked(Ticket, Result<(), PdfError>),
    RasterGeometry(Ticket, u32, PageDimensions),
    BackendSelected {
        pdfium: bool,
        fallback: Option<String>,
    },
    Page(Ticket, u32, Result<Arc<Frame>, PdfError>),
    Text(Ticket, u32, Result<Arc<TextPage>, PdfError>),
    Thumbnail(Ticket, u32, Frame),
    Capabilities(DocId, u64, Capabilities),
    Search {
        id: Ticket,
        page: u32,
        matches: Vec<TextMatch>,
        complete: bool,
        truncated: bool,
    },
    SearchFailed {
        id: Ticket,
        error: PdfError,
    },
    WatermarkProgress {
        id: Ticket,
        done: usize,
        total: usize,
    },
    ExportProgress {
        id: Ticket,
        done: u32,
        total: u32,
    },
    ExportDone {
        id: Ticket,
        result: Result<PathBuf, PdfError>,
    },
    /// Result of a structural edit, history step or transactional save.
    /// The caller must request fresh pages after a successful edit.
    Edited {
        id: Ticket,
        result: Result<(), PdfError>,
        state: EditState,
    },
    Annotations {
        id: Ticket,
        result: Result<Vec<AnnotationInfo>, PdfError>,
    },
    ObjectLayers {
        id: Ticket,
        result: Result<ObjectLayers, PdfError>,
    },
    PageObjects {
        id: Ticket,
        result: Result<Vec<PageObjectInfo>, PdfError>,
    },
    FormFields {
        id: Ticket,
        page: u32,
        result: Result<Vec<rspdf::engine::FormField>, PdfError>,
    },
    PrintProgress {
        id: Ticket,
        done: u32,
        total: u32,
    },
    PrintPreview {
        id: Ticket,
        page: u32,
        result: Result<Frame, PdfError>,
    },
    /// `sent` counts pages accepted by the spooler for this job.
    PrintDone {
        id: Ticket,
        sent: u32,
        result: Result<(), PdfError>,
    },
    CompressProgress {
        id: Ticket,
        phase: u8,
        done: u32,
        total: u32,
    },
    Compressed {
        id: Ticket,
        result: Result<CompressionResult, PdfError>,
    },
    OcrProgress {
        id: Ticket,
        completed: u32,
        total: u32,
    },
    Ocr {
        id: Ticket,
        result: Result<Vec<OcrPage>, PdfError>,
    },
    OcrLayer {
        id: Ticket,
        result: Result<OcrLayerStats, PdfError>,
    },
    PageInfo {
        id: Ticket,
        result: Result<Vec<PageInfoEntry>, PdfError>,
    },
    ThumbnailFailed {
        id: Ticket,
        page: u32,
        error: PdfError,
    },
    PdfInfo {
        id: Ticket,
        path: PathBuf,
        result: Result<u32, PdfError>,
    },
    DivideProgress {
        id: Ticket,
        done: u32,
        total: u32,
    },
    DivideDone {
        id: Ticket,
        outcome: Result<DivideOutcome, PdfError>,
    },
}

#[derive(Default, Debug)]
pub struct DivideOutcome {
    pub published: Vec<PathBuf>,
    pub failures: Vec<(PathBuf, String)>,
}

type Key = (DocId, u64);
type RasterKey = (u32, Option<u32>);

struct ActiveSearch {
    id: Ticket,
    key: Key,
    path: PathBuf,
    query: SearchQuery,
    next_page: u32,
    total: usize,
    cancel: Cancellation,
}

struct ImageExportJob {
    keep_completed: bool,
    pages: Vec<u32>,
    dpi: u32,
    format: ImageFormat,
    quality: u8,
    written: Vec<File>,
}

struct ActiveExport {
    id: Ticket,
    key: Key,
    path: PathBuf,
    output: PathBuf,
    overwrite: bool,
    next_page: u32,
    total_pages: u32,
    single_page: Option<u32>,
    writer: Option<BufWriter<File>>,
    temp: PathBuf,
    directory_pins: Vec<File>,
    bytes: usize,
    first_page: bool,
    cancel: Cancellation,
    image: Option<ImageExportJob>,
}

impl ActiveExport {
    fn batch_images(&self) -> bool {
        self.image.as_ref().is_some_and(|job| job.keep_completed)
    }

    fn cancel_and_report(mut self, send: &impl Fn(ResultMessage) -> bool) {
        self.cancel.cancel();
        self.abort();
        if self.batch_images() {
            let _ = send(ResultMessage::ExportDone {
                id: self.id,
                result: Err(PdfError::Cancelled),
            });
        }
    }

    fn abort(&mut self) {
        if let Some(writer) = self.writer.take() {
            let _ = transaction::discard_output(writer.get_ref());
        }
        if let Some(job) = self.image.as_mut().filter(|job| !job.keep_completed) {
            for file in job.written.drain(..) {
                let _ = transaction::discard_output(&file);
            }
        }
    }
}

pub fn run(
    window: H,
    backend: Backend,
    jobs: mpsc::Receiver<Request>,
    results: mpsc::Sender<ResultMessage>,
) {
    mark("worker_started");
    let send = |message| {
        if results.send(message).is_err() {
            return false;
        }
        // SAFETY: sends no borrowed data. If the window closed, posting fails.
        unsafe {
            PostMessageW(window, READY, 0, 0);
        }
        true
    };
    // Decide before creating the worker session and its editing history.
    // Inicio launches no renderer. The first request wakes this worker.
    let Ok(first) = jobs.recv() else {
        return;
    };
    let auxiliary = match backend {
        Backend::System => None,
        Backend::Auxiliary {
            dll,
            diagnostic_lua,
        } => Some(AuxiliaryEngine::configured(dll, diagnostic_lua)),
    };
    mark("backend_configured");
    if !send(ResultMessage::BackendSelected {
        pdfium: auxiliary.is_some(),
        fallback: None,
    }) {
        return;
    }
    if let Some(engine) = auxiliary {
        let template = Arc::new(engine.fresh());
        render_jobs_from(
            move || template.fresh(),
            jobs,
            send,
            |document, page, cancel| {
                let size = document.page_dimensions(page, cancel)?;
                let width = (THUMBNAIL_HEIGHT as f64 * size.width_points / size.height_points)
                    .floor()
                    .clamp(1.0, THUMBNAIL_WIDTH as f64) as u32;
                document.render_at_width(page, width, cancel)
            },
            Some((first, engine)),
        );
    } else {
        render_jobs_from(
            || pdf::SystemEngine,
            jobs,
            send,
            |_, _, _| Err(PdfError::Unsupported),
            Some((first, pdf::SystemEngine)),
        );
    }
}

const MAX_HISTORY_STATES: usize = 10;
const MAX_HISTORY_BYTES: u64 = 64 * 1024 * 1024;

/// Bounded editing history for one document. State 0 is the original file;
/// later states are PDF snapshots written to a private temporary folder.
#[derive(Default)]
struct DocHistory {
    states: Vec<Option<(PathBuf, u64)>>,
    current: usize,
    saved: usize,
    bytes: u64,
    next: u64,
}

impl DocHistory {
    fn initialized(&mut self) {
        if self.states.is_empty() {
            self.states.push(None);
            self.next = 1;
        }
    }

    fn current_state(&self) -> Option<&Path> {
        self.states
            .get(self.current)
            .and_then(|state| state.as_ref())
            .map(|(path, _)| path.as_path())
    }

    fn dirty(&self) -> bool {
        self.current != self.saved
    }

    fn can_undo(&self) -> bool {
        self.current > 0
    }

    fn can_redo(&self) -> bool {
        self.current + 1 < self.states.len()
    }
}

struct Session<E: PdfEngine, F: Fn() -> E + Clone> {
    make_engine: F,
    engine: Option<E>,
    opened: Option<(Key, E::Document, Capabilities)>,
    cache: VecDeque<(RasterKey, Arc<Frame>, Option<PageDimensions>)>,
    histories: HashMap<DocId, DocHistory>,
    snapshot_dir: Option<PathBuf>,
}

/// Creates a private snapshot folder for this process.
///
/// A preexisting path is never reused or removed.
fn create_snapshot_directory() -> Result<PathBuf, PdfError> {
    let temp = std::env::temp_dir();
    let pid = std::process::id();
    let mut candidates = vec![temp.join(format!("rspdf-edits-{pid}"))];
    for attempt in 1..=16 {
        candidates.push(temp.join(format!("rspdf-edits-{pid}-{attempt}")));
    }
    for directory in candidates {
        match fs::create_dir(&directory) {
            Ok(()) => {
                if let Err(error) = crate::win::restrict_directory(&directory) {
                    let _ = fs::remove_dir(&directory);
                    return Err(PdfError::Access(error));
                }
                return Ok(directory);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(PdfError::Access(format!(
                    "Cannot create editing snapshot folder: {error}"
                )));
            }
        }
    }
    Err(PdfError::Access(
        "Cannot create editing snapshot folder: no free name".into(),
    ))
}

impl<E: PdfEngine, F: Fn() -> E + Clone> Session<E, F> {
    fn new(make_engine: F) -> Self {
        Self {
            make_engine,
            engine: None,
            opened: None,
            cache: VecDeque::new(),
            histories: HashMap::new(),
            snapshot_dir: None,
        }
    }

    fn close(&mut self) {
        self.opened = None;
        self.cache.clear();
    }

    /// Path used to open `document`: its current snapshot when it has unsaved
    /// or saved edits, otherwise the original path from the request.
    fn effective_path(&self, document: DocId, original: &Path) -> PathBuf {
        self.histories
            .get(&document)
            .and_then(DocHistory::current_state)
            .map_or_else(|| original.to_path_buf(), Path::to_path_buf)
    }

    fn history(&mut self, document: DocId) -> &mut DocHistory {
        let history = self.histories.entry(document).or_default();
        history.initialized();
        history
    }

    /// Writes the open document state to a new exclusive snapshot file.
    fn snapshot_open(
        &mut self,
        document: DocId,
        cancel: &Cancellation,
    ) -> Result<(PathBuf, u64), PdfError> {
        let Self {
            make_engine,
            opened,
            histories,
            snapshot_dir,
            ..
        } = self;
        let doc = &mut opened
            .as_mut()
            .ok_or_else(|| PdfError::Backend("No open document to snapshot".into()))?
            .1;
        let directory = if let Some(directory) = snapshot_dir.as_ref() {
            directory.clone()
        } else {
            let directory = create_snapshot_directory()?;
            *snapshot_dir = Some(directory.clone());
            directory
        };
        let history = histories.entry(document).or_default();
        history.initialized();
        let sequence = history.next;
        let path = directory.join(format!("doc-{document}-{sequence}.pdf"));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| {
                PdfError::Access(format!("Cannot create editing snapshot: {error}"))
            })?;
        let result = (|| {
            let mut writer = BufWriter::new(file);
            mark("snapshot_serialization_ipc_start");
            doc.save_as_copy(&mut writer, cancel)?;
            mark("snapshot_serialization_ipc_end");
            writer
                .flush()
                .map_err(|error| PdfError::Access(format!("Cannot flush snapshot: {error}")))?;
            let file = writer
                .into_inner()
                .map_err(|error| PdfError::Access(format!("Cannot finish snapshot: {error}")))?;
            file.sync_all()
                .map_err(|error| PdfError::Access(format!("Cannot sync snapshot: {error}")))?;
            mark("snapshot_sync_end");
            let size = file
                .metadata()
                .map_err(|error| PdfError::Access(format!("Cannot inspect snapshot: {error}")))?
                .len();
            if !(1..=MAX_HISTORY_BYTES).contains(&size) {
                return Err(PdfError::Access(
                    "Editing snapshot exceeds storage limit".into(),
                ));
            }
            let validator = make_engine();
            if validator.validates_snapshots() {
                mark("snapshot_reopen_start");
                let validated = validator.open(&path, cancel)?;
                mark("snapshot_reopen_end");
                if validated.page_count() != doc.page_count() {
                    return Err(PdfError::InvalidDocument(
                        "Snapshot page count mismatch".into(),
                    ));
                }
            }
            cancel.check()?;
            Ok(size)
        })();
        match result {
            Ok(size) => {
                let history = histories.entry(document).or_default();
                history.initialized();
                history.next += 1;
                Ok((path, size))
            }
            Err(error) => {
                let _ = fs::remove_file(&path);
                Err(error)
            }
        }
    }

    /// Records a post-edit snapshot as the newest state and drops redo states.
    fn push_state(&mut self, document: DocId, path: PathBuf, size: u64) {
        let history = self.history(document);
        for state in history.states.iter().skip(history.current + 1).flatten() {
            let _ = fs::remove_file(&state.0);
        }
        history.states.truncate(history.current + 1);
        history.states.push(Some((path, size)));
        history.current = history.states.len() - 1;
        history.bytes = history.bytes.saturating_add(size);
        while history.states.len() > MAX_HISTORY_STATES
            || (history.bytes > MAX_HISTORY_BYTES && history.current > 0)
        {
            let removed = history.states.remove(0);
            if let Some((old, bytes)) = removed {
                let _ = fs::remove_file(&old);
                history.bytes = history.bytes.saturating_sub(bytes);
            }
            history.current = history.current.saturating_sub(1);
            history.saved = history.saved.saturating_sub(1);
        }
    }

    fn mark_saved(&mut self, document: DocId) {
        let history = self.history(document);
        history.saved = history.current;
    }

    /// Removes one document's snapshots. Keeps explicit close from leaving
    /// temporary copies behind.
    fn discard_history(&mut self, document: DocId) {
        if let Some(history) = self.histories.remove(&document) {
            for state in history.states.into_iter().flatten() {
                let _ = fs::remove_file(state.0);
            }
        }
    }

    fn cleanup(&mut self) {
        let documents: Vec<DocId> = self.histories.keys().copied().collect();
        for document in documents {
            self.discard_history(document);
        }
        if let Some(directory) = self.snapshot_dir.take() {
            let _ = fs::remove_dir(&directory);
        }
    }

    fn document<G: Fn(ResultMessage) -> bool>(
        &mut self,
        key: Key,
        path: &Path,
        cancel: &Cancellation,
        send: &G,
    ) -> Result<&mut E::Document, PdfError> {
        if self
            .opened
            .as_ref()
            .is_some_and(|(current, _, _)| *current != key)
        {
            self.close();
        }
        if self.opened.is_none() {
            let open_path = self.effective_path(key.0, path);
            let factory = self.make_engine.clone();
            let engine = self.engine.get_or_insert_with(factory);
            let document = engine.open(&open_path, cancel)?;
            let capabilities = document.capabilities();
            self.opened = Some((key, document, capabilities));
            let _ = send(ResultMessage::Capabilities(key.0, key.1, capabilities));
        }
        cancel.check()?;
        Ok(&mut self.opened.as_mut().expect("document opened above").1)
    }
}

fn same_path(first: &Path, second: &Path) -> bool {
    // First try real Windows file identity (volume serial + file index).
    // This identifies hard links, junctions and symlinks as the same file.
    if crate::win::same_file_identity(first, second) {
        return true;
    }
    // Fall back to canonical path comparison for case differences and
    // relative paths when file identity cannot be determined.
    let canonical = |path: &Path| {
        std::fs::canonicalize(path)
            .unwrap_or_else(|_| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
            .as_os_str()
            .to_string_lossy()
            .to_lowercase()
    };
    canonical(first) == canonical(second)
}

#[cfg(test)]
fn render_jobs<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    make_engine: F,
    jobs: mpsc::Receiver<Request>,
    send: G,
    thumbnail: impl Fn(&mut E::Document, u32, &Cancellation) -> Result<Frame, PdfError>,
) {
    render_jobs_from(make_engine, jobs, send, thumbnail, None);
}

fn render_jobs_from<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    make_engine: F,
    jobs: mpsc::Receiver<Request>,
    send: G,
    thumbnail: impl Fn(&mut E::Document, u32, &Cancellation) -> Result<Frame, PdfError>,
    initial: Option<(Request, E)>,
) {
    let mut session = Session::new(make_engine);
    let mut queued: VecDeque<Request> = VecDeque::new();
    if let Some((request, engine)) = initial {
        session.engine = Some(engine);
        queued.push_back(request);
    }
    let mut search: Option<ActiveSearch> = None;
    let mut export: Option<ActiveExport> = None;
    let mut batch_session = None;
    loop {
        if export.is_none() {
            batch_session = None;
        }
        let request = queued.pop_front().or_else(|| {
            if search.is_none() && export.is_none() {
                jobs.recv().ok()
            } else {
                jobs.try_recv().ok()
            }
        });
        let Some(mut request) = request else {
            if let Some(active) = search.take() {
                search = step_search(&mut session, active, &send);
            } else if let Some(active) = export.take() {
                export = step_export(
                    batch_session.as_mut().unwrap_or(&mut session),
                    active,
                    &send,
                );
            } else {
                break;
            }
            continue;
        };
        if matches!(request, Request::Render { .. } | Request::Thumbnail { .. }) {
            let mut latest_render = if matches!(request, Request::Render { .. }) {
                Some(request)
            } else {
                queued.push_front(request);
                None
            };
            // Prefer the latest visible render within a run of visual requests.
            // Document operations retain their order relative to that run.
            if queued
                .back()
                .is_none_or(|next| matches!(next, Request::Thumbnail { .. }))
            {
                while let Ok(next) = jobs.try_recv() {
                    match next {
                        Request::Render { .. } => latest_render = Some(next),
                        Request::Thumbnail { .. } => queued.push_back(next),
                        other => {
                            queued.push_back(other);
                            break;
                        }
                    }
                }
            }
            queued.retain(|next| {
                !matches!(next, Request::Thumbnail { cancel, .. } if cancel.check().is_err())
            });
            let Some(next) = latest_render.or_else(|| queued.pop_front()) else {
                continue;
            };
            request = next;
        }
        match request {
            Request::Close => {
                // Releases the engine handle only. Editing history stays until
                // the UI explicitly forgets the document or the worker ends.
                cancel_background(&mut search, &mut export);
                session.close();
            }
            Request::ForgetDocument { document } => {
                cancel_background(&mut search, &mut export);
                if session
                    .opened
                    .as_ref()
                    .is_some_and(|(key, _, _)| key.0 == document)
                {
                    session.close();
                }
                session.discard_history(document);
            }
            Request::VisibleText {
                id,
                path,
                page,
                cancel,
            } => {
                let result = (|| {
                    cancel.check()?;
                    let document =
                        session.document((id.document, id.generation), &path, &cancel, &send)?;
                    let capabilities = document.capabilities();
                    if !capabilities.text || !capabilities.copy {
                        return Err(PdfError::Unsupported);
                    }
                    document.text_page(page, &cancel).map(Arc::new)
                })();
                if cancel.check().is_ok() {
                    let _ = send(ResultMessage::Text(id, page, result));
                }
            }
            Request::Thumbnail {
                id,
                path,
                page,
                source,
                cancel,
            } => {
                let key = (id.document, id.generation);
                let result = (|| {
                    cancel.check()?;
                    let raster = source
                        .as_deref()
                        .filter(|frame| frame.page == page)
                        .or_else(|| {
                            session
                                .opened
                                .as_ref()
                                .filter(|(current, _, _)| *current == key)?;
                            session.cache.iter().rev().find_map(|(_, frame, _)| {
                                (frame.page == page).then_some(frame.as_ref())
                            })
                        });
                    if let Some(frame) = raster.and_then(thumbnail_from_raster) {
                        cancel.check()?;
                        return Ok(frame);
                    }
                    let document = session.document(key, &path, &cancel, &send)?;
                    thumbnail(document, page, &cancel)
                })();
                match result {
                    Ok(frame) => {
                        let _ = send(ResultMessage::Thumbnail(id, page, frame));
                    }
                    Err(error) => {
                        let _ = send(ResultMessage::ThumbnailFailed { id, page, error });
                    }
                }
            }
            Request::PageInfo { id, path, cancel } => {
                let key = (id.document, id.generation);
                let result = (|| {
                    let document = session.document(key, &path, &cancel, &send)?;
                    let count = document.page_count().unwrap_or(0);
                    if count > 10_000 {
                        return Err(PdfError::InvalidDocument(
                            "Document has too many pages".into(),
                        ));
                    }
                    let mut pages = Vec::with_capacity(count as usize);
                    for page in 0..count {
                        cancel.check()?;
                        let dimensions = document.page_dimensions(page, &cancel)?;
                        let rotation = document.page_rotation(page, &cancel)?;
                        pages.push(PageInfoEntry {
                            width_points: dimensions.width_points,
                            height_points: dimensions.height_points,
                            rotation,
                        });
                    }
                    Ok(pages)
                })();
                let _ = send(ResultMessage::PageInfo { id, result });
            }
            Request::DocumentState { id, path, cancel } => {
                let key = (id.document, id.generation);
                let result = (|| -> Result<(), PdfError> {
                    session.document(key, &path, &cancel, &send)?;
                    Ok(())
                })();
                let state = current_state(&session, id.document);
                let _ = send(ResultMessage::Edited { id, result, state });
            }
            Request::Search {
                id,
                path,
                query,
                cancel,
            } => {
                if let Some(active) = &search {
                    active.cancel.cancel();
                }
                search = Some(ActiveSearch {
                    id,
                    key: (id.document, id.generation),
                    path,
                    query,
                    next_page: 0,
                    total: 0,
                    cancel,
                });
            }
            Request::Export {
                id,
                path,
                output,
                overwrite,
                page,
                cancel,
            } => {
                batch_session = None;
                if let Some(active) = export.take() {
                    active.cancel_and_report(&send);
                }
                let file_name = output.file_name().map_or_else(
                    || "export.txt".into(),
                    |name| name.to_string_lossy().into_owned(),
                );
                let parent = output
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                let temp = parent.join(format!(
                    ".{file_name}.rspdf-{}-{}.tmp",
                    std::process::id(),
                    id.request
                ));
                export = Some(ActiveExport {
                    id,
                    key: (id.document, id.generation),
                    path,
                    output,
                    overwrite,
                    next_page: 0,
                    total_pages: 0,
                    single_page: page,
                    writer: None,
                    temp,
                    directory_pins: Vec::new(),
                    bytes: 0,
                    first_page: true,
                    cancel,
                    image: None,
                });
            }
            Request::ExportImages {
                id,
                path,
                output,
                mut pages,
                batch,
                dpi,
                format,
                quality,
                overwrite,
                cancel,
            } => {
                if let Some(active) = export.take() {
                    active.cancel_and_report(&send);
                }
                batch_session = None;
                if batch {
                    let mut isolated = Session::new(session.make_engine.clone());
                    let selected = isolated
                        .document((id.document, id.generation), &path, &cancel, &send)
                        .and_then(|doc| {
                            if !doc.capabilities().copy {
                                return Err(PdfError::Access(
                                    "Document does not permit image export".into(),
                                ));
                            }
                            let count = doc.page_count().unwrap_or(0);
                            if !(1..=10_000).contains(&count) {
                                return Err(PdfError::InvalidPage);
                            }
                            Ok((0..count).collect())
                        });
                    match selected {
                        Ok(all) => {
                            pages = all;
                            batch_session = Some(isolated);
                        }
                        Err(error) => {
                            let _ = send(ResultMessage::ExportDone {
                                id,
                                result: Err(error),
                            });
                            continue;
                        }
                    }
                }
                let valid = !pages.is_empty()
                    && pages.len() <= 10_000
                    && (72..=600).contains(&dpi)
                    && (1..=100).contains(&quality)
                    && !output.as_os_str().is_empty();
                if !valid {
                    let _ = send(ResultMessage::ExportDone {
                        id,
                        result: Err(PdfError::InvalidPage),
                    });
                } else {
                    export = Some(ActiveExport {
                        id,
                        key: (id.document, id.generation),
                        path,
                        output,
                        overwrite,
                        next_page: 0,
                        total_pages: pages.len() as u32,
                        single_page: None,
                        writer: None,
                        temp: PathBuf::new(),
                        directory_pins: Vec::new(),
                        bytes: 0,
                        first_page: true,
                        cancel,
                        image: Some(ImageExportJob {
                            pages,
                            keep_completed: batch,
                            dpi,
                            format,
                            quality,
                            written: Vec::new(),
                        }),
                    });
                }
            }
            Request::Unlock {
                id,
                path,
                password,
                cancel,
            } => {
                session.close();
                let factory = session.make_engine.clone();
                let engine = session.engine.get_or_insert_with(factory);
                let result = engine
                    .open_with_password(&path, password.as_c_str(), &cancel)
                    .map(|document| {
                        let caps = document.capabilities();
                        session.opened = Some(((id.document, id.generation), document, caps));
                        let _ = send(ResultMessage::Capabilities(
                            id.document,
                            id.generation,
                            caps,
                        ));
                    });
                drop(password);
                let _ = send(ResultMessage::Unlocked(id, result));
            }
            Request::Render {
                id,
                path,
                page,
                viewport,
                cancel,
            } => {
                let key = (id.document, id.generation);
                if let Some(active) = &search
                    && active.key != key
                {
                    active.cancel.cancel();
                    search = None;
                }
                if export
                    .as_ref()
                    .is_some_and(|a| a.key != key && !a.batch_images())
                    && let Some(mut active) = export.take()
                {
                    active.cancel.cancel();
                    active.abort();
                }
                render_one(&mut session, &send, id, &path, page, viewport, &cancel);
            }
            Request::MovePages {
                id,
                path,
                page_indices,
                dest_page_index,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.move_pages(&page_indices, dest_page_index, &cancel)
                });
            }
            Request::DeletePages {
                id,
                path,
                page_indices,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.delete_pages(&page_indices, &cancel)
                });
            }
            Request::SetPageRotation {
                id,
                path,
                page,
                quarter_turns,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.set_page_rotation(page, quarter_turns, &cancel)
                });
            }
            Request::AddAnnotation {
                id,
                path,
                page,
                kind,
                color,
                rects,
                contents,
                stroke,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.add_annotation(
                        page,
                        kind,
                        color,
                        &rects,
                        contents.as_deref(),
                        stroke.as_ref(),
                        &cancel,
                    )
                });
            }
            Request::ListAnnotations { id, path, cancel } => {
                let key = (id.document, id.generation);
                let result = (|| {
                    let document = session.document(key, &path, &cancel, &send)?;
                    document.list_annotations(&cancel)
                })();
                let _ = send(ResultMessage::Annotations { id, result });
            }
            Request::UpdateAnnotation {
                id,
                path,
                page,
                index,
                color,
                contents,
                width,
                bounds,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.update_annotation(
                        page,
                        index,
                        color,
                        contents.as_deref(),
                        width,
                        bounds,
                        &cancel,
                    )
                });
            }
            Request::RemoveAnnotation {
                id,
                path,
                page,
                index,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.remove_annotation(page, index, &cancel)
                });
            }
            Request::InsertText {
                id,
                path,
                page,
                text,
                x,
                y,
                size,
                font,
                color,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.insert_text_with_font(page, &text, x, y, size, font, color, &cancel)
                });
            }
            Request::InsertImage {
                id,
                path,
                page,
                data,
                x,
                y,
                width,
                height,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.insert_image(page, &data, x, y, width, height, &cancel)
                });
            }
            Request::ListPageObjects {
                id,
                path,
                page,
                cancel,
            } => {
                let key = (id.document, id.generation);
                let result = (|| {
                    let document = session.document(key, &path, &cancel, &send)?;
                    document.list_page_objects(page, &cancel)
                })();
                let _ = send(ResultMessage::PageObjects { id, result });
            }
            Request::ListFormFields {
                id,
                path,
                page,
                cancel,
            } => {
                let key = (id.document, id.generation);
                let result = (|| {
                    let document = session.document(key, &path, &cancel, &send)?;
                    document.list_form_fields(page, &cancel)
                })();
                let _ = send(ResultMessage::FormFields { id, page, result });
            }
            Request::SetFormText {
                id,
                path,
                page,
                field,
                text,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.set_form_text(page, field, &text, &cancel)
                });
            }
            Request::ToggleFormField {
                id,
                path,
                page,
                field,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.toggle_form_field(page, field, &cancel)
                });
            }
            Request::SelectFormOption {
                id,
                path,
                page,
                field,
                option,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.select_form_option(page, field, option, &cancel)
                });
            }
            Request::MoveObject {
                id,
                path,
                page,
                index,
                generation,
                dx,
                dy,
                rotation,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.move_object_rotated(page, index, generation, dx, dy, rotation, &cancel)
                });
            }
            Request::ScaleObject {
                id,
                path,
                page,
                index,
                generation,
                sx,
                sy,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.scale_object(page, index, generation, sx, sy, &cancel)
                });
            }
            Request::RemoveObject {
                id,
                path,
                page,
                index,
                generation,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.remove_object(page, index, generation, &cancel)
                });
            }
            Request::EditTextStyle {
                id,
                path,
                page,
                index,
                generation,
                edit,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.edit_text_style(page, index, generation, edit, &cancel)
                });
            }
            Request::ObjectLayers {
                id,
                path,
                page,
                index,
                generation,
                size,
                cancel,
            } => {
                let result = session
                    .document((id.document, id.generation), &path, &cancel, &send)
                    .and_then(|document| {
                        document.object_layers(page, index, generation, size, &cancel)
                    });
                let _ = send(ResultMessage::ObjectLayers { id, result });
            }
            Request::SetObjectText {
                id,
                path,
                page,
                index,
                generation,
                text,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.set_object_text(page, index, generation, &text, &cancel)
                });
            }
            Request::InsertBlankPage {
                id,
                path,
                index,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.insert_blank_page(index, &cancel)
                });
            }
            Request::DuplicatePage {
                id,
                path,
                page,
                dest_index,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.duplicate_page(page, dest_index, &cancel)
                });
            }
            Request::ImportPages {
                id,
                path,
                source,
                page_range,
                page_indices,
                dest_index,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    document.import_pages(
                        &source,
                        page_range.as_deref(),
                        page_indices.as_deref(),
                        dest_index,
                        &cancel,
                    )
                });
            }
            Request::AddWatermark {
                id,
                path,
                pages,
                placement,
                content,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document_inner(&mut session, &send, id, &path, &cancel, true, |document| {
                    apply_watermark(document, id, pages, placement, content, &cancel, &send)
                });
            }
            Request::WatermarkCopy {
                id,
                path,
                destination,
                protected,
                settings,
                cancel,
            } => {
                let result = (|| {
                    let mut document = (session.make_engine)().open(&path, &cancel)?;
                    if !document.editable() {
                        return Err(PdfError::Access("Document does not permit editing".into()));
                    }
                    let (count, expected) = expected_pages(&mut document, &cancel)?;
                    let pages = if settings.pages.is_empty() {
                        (0..count).collect()
                    } else {
                        settings.pages.clone()
                    };
                    apply_watermark(
                        &mut document,
                        id,
                        pages,
                        settings.placement,
                        settings.content.clone(),
                        &cancel,
                        &send,
                    )?;
                    transaction::save_copy_validated(
                        &mut document,
                        &destination,
                        false,
                        &protected,
                        &cancel,
                        |candidate| {
                            let mut output = (session.make_engine)().open(candidate, &cancel)?;
                            validate_saved(&mut output, count, &expected, &cancel)
                        },
                    )?;
                    Ok(destination)
                })();
                let _ = send(ResultMessage::ExportDone { id, result });
            }
            Request::RunOcr {
                id,
                path,
                pages,
                language,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                let result = run_ocr(&mut session, &send, id, &path, pages, &language, &cancel);
                let _ = send(ResultMessage::Ocr { id, result });
            }
            Request::ApplyOcrLayer {
                id,
                path,
                pages,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                let result = apply_ocr_layer(&mut session, &send, id, &path, &pages, &cancel);
                let _ = send(ResultMessage::OcrLayer { id, result });
            }
            Request::AddNumbering {
                id,
                path,
                pages,
                format,
                start,
                position,
                size,
                font,
                color,
                spanish,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    let total_pages = document.page_count().unwrap_or(0);
                    if pages.is_empty()
                        || pages.len() > 10_000
                        || pages.iter().any(|page| *page >= total_pages)
                        || !size.is_finite()
                        || !(4.0..=144.0).contains(&size)
                    {
                        return Err(PdfError::InvalidPage);
                    }
                    let word = if spanish { "Página" } else { "Page" };
                    let (x, align, top) = match position {
                        MarkPosition::TopLeft => (0.045, TextAlign::Left, true),
                        MarkPosition::TopCenter => (0.5, TextAlign::Center, true),
                        MarkPosition::TopRight => (0.955, TextAlign::Right, true),
                        MarkPosition::MiddleLeft => (0.045, TextAlign::Left, false),
                        MarkPosition::Center => (0.5, TextAlign::Center, false),
                        MarkPosition::MiddleRight => (0.955, TextAlign::Right, false),
                        MarkPosition::BottomLeft => (0.045, TextAlign::Left, false),
                        MarkPosition::BottomCenter => (0.5, TextAlign::Center, false),
                        MarkPosition::BottomRight => (0.955, TextAlign::Right, false),
                    };
                    let y = if top { 0.055 } else { 0.955 };
                    let mut sorted = pages.clone();
                    sorted.sort_unstable();
                    sorted.dedup();
                    for page in sorted {
                        cancel.check()?;
                        let number = u64::from(page) + u64::from(start);
                        let total = u64::from(total_pages) + u64::from(start.saturating_sub(1));
                        let label = match format {
                            NumberFormat::Number => format!("{number}"),
                            NumberFormat::PageNumber => format!("{word} {number}"),
                            NumberFormat::NumberOfTotal => format!("{number} / {total}"),
                            NumberFormat::PageOfTotal => {
                                if spanish {
                                    format!("Página {number} de {total}")
                                } else {
                                    format!("Page {number} of {total}")
                                }
                            }
                        };
                        let overlay = TextOverlay {
                            text: label,
                            x,
                            y,
                            size,
                            font,
                            color,
                            rotation: 0.0,
                            align,
                        };
                        if !overlay.validate() {
                            return Err(PdfError::InvalidPage);
                        }
                        document.add_text_overlays(
                            page,
                            std::slice::from_ref(&overlay),
                            &cancel,
                        )?;
                    }
                    Ok(())
                });
            }
            Request::AddHeaderFooter {
                id,
                path,
                pages,
                template,
                footer,
                size,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    let total = document.page_count().unwrap_or(0);
                    if pages.is_empty()
                        || pages.len() > 10_000
                        || pages.iter().any(|page| *page >= total)
                        || template.is_empty()
                        || template.chars().count() > 256
                        || template
                            .chars()
                            .any(|ch| ch == '\0' || ch == '\r' || ch == '\n')
                        || !size.is_finite()
                        || !(4.0..=72.0).contains(&size)
                    {
                        return Err(PdfError::InvalidPage);
                    }
                    let mut sorted = pages.clone();
                    sorted.sort_unstable();
                    sorted.dedup();
                    for page in sorted {
                        cancel.check()?;
                        let label = template
                            .replace("{page}", &(u64::from(page) + 1).to_string())
                            .replace("{total}", &total.to_string());
                        let overlay = TextOverlay {
                            text: label,
                            x: 0.045,
                            y: if footer { 0.965 } else { 0.035 },
                            size,
                            font: TextFont::Helvetica,
                            color: AnnotationColor {
                                red: 70,
                                green: 70,
                                blue: 70,
                                alpha: 255,
                            },
                            rotation: 0.0,
                            align: TextAlign::Left,
                        };
                        if !overlay.validate() {
                            return Err(PdfError::InvalidPage);
                        }
                        document.add_text_overlays(
                            page,
                            std::slice::from_ref(&overlay),
                            &cancel,
                        )?;
                    }
                    Ok(())
                });
            }
            Request::AddPageFurniture {
                id,
                path,
                pages,
                entries,
                font,
                size,
                color,
                margin,
                start,
                relative,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                rspdf::startup_trace::mark("furniture_start");
                edit_document(&mut session, &send, id, &path, &cancel, |document| {
                    let total_pages = document.page_count().unwrap_or(0);
                    if pages.is_empty()
                        || pages.len() > 10_000
                        || pages.iter().any(|page| *page >= total_pages)
                        || entries.is_empty()
                        || entries.len() > 6
                        || entries.iter().any(|(slot, text)| {
                            *slot > 5
                                || text.trim().is_empty()
                                || text.chars().count() > 512
                                || text
                                    .chars()
                                    .any(|ch| ch == '\0' || ch == '\r' || ch == '\n')
                        })
                        || !size.is_finite()
                        || !(4.0..=144.0).contains(&size)
                        || !margin.is_finite()
                        || !(0.0..=150.0).contains(&margin)
                        || !(1..=1_000_000).contains(&start)
                    {
                        return Err(PdfError::InvalidPage);
                    }
                    let mut sorted = pages.clone();
                    sorted.sort_unstable();
                    sorted.dedup();
                    let total_display = if relative {
                        (sorted.len() as u64) + u64::from(start) - 1
                    } else {
                        u64::from(total_pages) + u64::from(start) - 1
                    };
                    for (rank, page) in sorted.iter().copied().enumerate() {
                        cancel.check()?;
                        let dimensions = document.page_dimensions(page, &cancel)?;
                        let width = dimensions.width_points;
                        let height = dimensions.height_points;
                        if width <= 0.0 || height <= 0.0 {
                            return Err(PdfError::InvalidPage);
                        }
                        let displayed = if relative {
                            rank as u64 + u64::from(start)
                        } else {
                            u64::from(page) + u64::from(start)
                        };
                        let margin_x = (margin / width).clamp(0.01, 0.4);
                        let margin_y = (margin / height).clamp(0.01, 0.4);
                        let mut overlays = Vec::with_capacity(entries.len());
                        for (slot, template) in entries.iter() {
                            let label = template
                                .trim()
                                .replace("{page}", &displayed.to_string())
                                .replace("{total}", &total_display.to_string());
                            let (column, header) = (*slot % 3, *slot < 3);
                            let (x, align) = match column {
                                0 => (margin_x, TextAlign::Left),
                                1 => (0.5, TextAlign::Center),
                                _ => (1.0 - margin_x, TextAlign::Right),
                            };
                            let y = if header { margin_y } else { 1.0 - margin_y };
                            let overlay = TextOverlay {
                                text: label,
                                x,
                                y,
                                size,
                                font,
                                color,
                                rotation: 0.0,
                                align,
                            };
                            if !overlay.validate() {
                                return Err(PdfError::InvalidPage);
                            }
                            overlays.push(overlay);
                        }
                        document.add_text_overlays(page, &overlays, &cancel)?;
                    }
                    Ok(())
                });
                rspdf::startup_trace::mark("furniture_end");
            }
            Request::CompressPdf {
                id,
                path,
                destination,
                overwrite,
                protected,
                max_dpi,
                quality,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                let factory = session.make_engine.clone();
                let result = (|| {
                    let engine = factory();
                    let mut document = engine.open(&path, &cancel)?;
                    if !document.capabilities().edit {
                        return Err(PdfError::Access("Document does not permit editing".into()));
                    }
                    let count = document.page_count().unwrap_or(0);
                    if count == 0 || count > 10_000 {
                        return Err(PdfError::InvalidDocument(
                            "Invalid page count for compression".into(),
                        ));
                    }
                    let mut expected = Vec::with_capacity(count as usize);
                    for page in 0..count {
                        expected.push((
                            document.page_dimensions(page, &cancel)?,
                            document.page_rotation(page, &cancel)?,
                        ));
                    }
                    let original_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    let _ = send(ResultMessage::CompressProgress {
                        id,
                        phase: 0,
                        done: 0,
                        total: count,
                    });
                    let mut images = 0u32;
                    for page in 0..count {
                        let mut start = 0u32;
                        loop {
                            cancel.check()?;
                            let batch = document
                                .compress_objects(page, max_dpi, quality, start, 1, &cancel)?;
                            images = images.saturating_add(batch.replaced);
                            if batch.next >= batch.total || batch.next <= start {
                                break;
                            }
                            start = batch.next;
                        }
                        cancel.check()?;
                        let _ = send(ResultMessage::CompressProgress {
                            id,
                            phase: 0,
                            done: page + 1,
                            total: count,
                        });
                        rspdf::startup_trace::mark("compress_page");
                    }
                    cancel.check()?;
                    let _ = send(ResultMessage::CompressProgress {
                        id,
                        phase: 1,
                        done: count,
                        total: count,
                    });
                    let validate = |temporary: &Path| -> Result<(), PdfError> {
                        let saved_engine = factory();
                        let mut saved = saved_engine.open(temporary, &cancel)?;
                        validate_saved(&mut saved, count, &expected, &cancel)
                    };
                    transaction::save_copy_validated(
                        &mut document,
                        &destination,
                        overwrite,
                        &protected,
                        &cancel,
                        validate,
                    )?;
                    let output_bytes = std::fs::metadata(&destination)
                        .map(|m| m.len())
                        .unwrap_or(0);
                    let _ = send(ResultMessage::CompressProgress {
                        id,
                        phase: 2,
                        done: count,
                        total: count,
                    });
                    Ok(CompressionResult {
                        original_bytes,
                        output_bytes,
                        images,
                    })
                })();
                let _ = send(ResultMessage::Compressed { id, result });
            }
            Request::PrintPreview {
                id,
                path,
                page,
                dpi,
                grayscale,
                cancel,
            } => {
                let valid = (72..=150).contains(&dpi);
                let key = (id.document, id.generation);
                let result = if !valid {
                    Err(PdfError::InvalidPage)
                } else {
                    (|| {
                        let document = session.document(key, &path, &cancel, &send)?;
                        if !document.capabilities().print {
                            return Err(PdfError::Access(
                                "The document permissions do not allow printing".into(),
                            ));
                        }
                        let count = document.page_count().unwrap_or(0);
                        if page >= count {
                            return Err(PdfError::InvalidPage);
                        }
                        let mut frame = document.render_for_export(page, dpi, &cancel)?;
                        if grayscale {
                            crate::print::grayscale(&mut frame);
                        }
                        Ok(frame)
                    })()
                };
                let _ = send(ResultMessage::PrintPreview { id, page, result });
            }
            Request::PrintDocument {
                id,
                path,
                plan,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                let key = (id.document, id.generation);
                let total = plan.pages.len() as u32;
                let mut sent = 0u32;
                let result = (|| -> Result<(), PdfError> {
                    plan.validate().map_err(PdfError::Access)?;
                    let document = session.document(key, &path, &cancel, &send)?;
                    let capabilities = document.capabilities();
                    if !capabilities.print {
                        return Err(PdfError::Access(
                            "The document permissions do not allow printing".into(),
                        ));
                    }
                    if plan.dpi > crate::print::PrintPlan::RESTRICTED_DPI
                        && !capabilities.print_high_quality
                    {
                        return Err(PdfError::Access(
                            "The document permissions restrict print quality".into(),
                        ));
                    }
                    let count = document.page_count().unwrap_or(0);
                    if plan.pages.iter().any(|&page| page >= count) {
                        return Err(PdfError::InvalidPage);
                    }
                    let metrics = crate::print::probe_device(&plan.printer, &plan.devmode)
                        .map_err(PdfError::Render)?;
                    let mut job = crate::print::Job::start(
                        &plan.printer,
                        &plan.devmode,
                        "RSPDF document",
                        metrics,
                    )
                    .map_err(PdfError::Render)?;
                    let _ = send(ResultMessage::PrintProgress { id, done: 0, total });
                    for (index, &page) in plan.pages.iter().enumerate() {
                        cancel.check()?;
                        let mut frame = document.render_for_export(page, plan.dpi, &cancel)?;
                        if plan.grayscale {
                            crate::print::grayscale(&mut frame);
                        }
                        cancel.check()?;
                        job.print_page(&frame, &plan).map_err(PdfError::Render)?;
                        sent = index as u32 + 1;
                        if !send(ResultMessage::PrintProgress {
                            id,
                            done: sent,
                            total,
                        }) {
                            return Err(PdfError::Cancelled);
                        }
                    }
                    cancel.check()?;
                    job.finish().map_err(PdfError::Render)?;
                    Ok(())
                })();
                let _ = send(ResultMessage::PrintDone { id, sent, result });
            }
            Request::SaveAsCopy {
                id,
                path,
                destination,
                overwrite,
                protected,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                save_document(
                    &mut session,
                    &send,
                    id,
                    &path,
                    &destination,
                    overwrite,
                    &protected,
                    &cancel,
                );
            }
            Request::InspectPdf { id, path, cancel } => {
                let result = (|| {
                    let engine = (session.make_engine)();
                    let document = engine.open(&path, &cancel)?;
                    document
                        .page_count()
                        .ok_or_else(|| PdfError::InvalidDocument("No page count".into()))
                })();
                let _ = send(ResultMessage::PdfInfo { id, path, result });
            }
            Request::CombineDocuments {
                id,
                sources,
                destination,
                overwrite,
                protected,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                combine_documents(
                    &mut session,
                    &send,
                    id,
                    &sources,
                    &destination,
                    overwrite,
                    &protected,
                    &cancel,
                );
            }
            Request::DivideDocument {
                id,
                path,
                groups,
                outputs,
                protected,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                divide_document(
                    &mut session,
                    &send,
                    id,
                    &path,
                    &groups,
                    &outputs,
                    &protected,
                    &cancel,
                );
            }
            Request::ExtractPages {
                id,
                path,
                indices,
                destination,
                overwrite,
                protected,
                cancel,
            } => {
                cancel_background(&mut search, &mut export);
                extract_document(
                    &mut session,
                    &send,
                    id,
                    &path,
                    &indices,
                    &destination,
                    overwrite,
                    &protected,
                    &cancel,
                );
            }
            Request::Undo { id, path, cancel } => {
                cancel_background(&mut search, &mut export);
                history_step(&mut session, &send, id, &path, &cancel, false);
            }
            Request::Redo { id, path, cancel } => {
                cancel_background(&mut search, &mut export);
                history_step(&mut session, &send, id, &path, &cancel, true);
            }
            Request::DiscardEdits { id, path, cancel } => {
                cancel_background(&mut search, &mut export);
                discard_edits(&mut session, &send, id, &path, &cancel);
            }
        }
    }
    cancel_background(&mut search, &mut export);
    session.cleanup();
}

fn cancel_background(search: &mut Option<ActiveSearch>, export: &mut Option<ActiveExport>) {
    if let Some(active) = search.take() {
        active.cancel.cancel();
    }
    if let Some(active) = export.as_ref().filter(|active| active.batch_images()) {
        // The batch step owns its terminal notification.
        active.cancel.cancel();
    } else if let Some(mut active) = export.take() {
        active.cancel.cancel();
        active.abort();
    }
}

fn edit_document<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    session: &mut Session<E, F>,
    send: &G,
    id: Ticket,
    path: &Path,
    cancel: &Cancellation,
    operation: impl FnOnce(&mut E::Document) -> Result<(), PdfError>,
) {
    edit_document_inner(session, send, id, path, cancel, false, operation);
}

fn edit_document_inner<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    session: &mut Session<E, F>,
    send: &G,
    id: Ticket,
    path: &Path,
    cancel: &Cancellation,
    rollback_on_error: bool,
    operation: impl FnOnce(&mut E::Document) -> Result<(), PdfError>,
) {
    let key = (id.document, id.generation);
    let mut mutation_started = false;
    let result = (|| {
        {
            let document = session.document(key, path, cancel, send)?;
            mutation_started = true;
            operation(document)?;
            cancel.check()?;
        }
        mark("edit_snapshot_start");
        let snapshot = session.snapshot_open(id.document, cancel);
        mark("edit_snapshot_end");
        let (snapshot, size) = match snapshot {
            Ok(snapshot) => snapshot,
            Err(error) => {
                // The edit could not be recorded in the history. Drop the open
                // document so memory cannot diverge from the recorded states.
                session.close();
                return Err(error);
            }
        };
        session.push_state(id.document, snapshot, size);
        debug_assert!(session.history(id.document).dirty());
        Ok(())
    })();
    if result.is_ok() {
        // Structural changes invalidate every cached render and thumbnail.
        // The caller requests fresh frames with a new generation.
        session.cache.clear();
    }
    if (mutation_started || rollback_on_error) && result.is_err() {
        session.close();
    }
    let state = current_state(session, id.document);
    let _ = send(ResultMessage::Edited { id, result, state });
}

fn current_state<E: PdfEngine, F: Fn() -> E + Clone>(
    session: &Session<E, F>,
    document: DocId,
) -> EditState {
    let (dirty, can_undo, can_redo) = session
        .histories
        .get(&document)
        .map_or((false, false, false), |history| {
            (history.dirty(), history.can_undo(), history.can_redo())
        });
    let (page_count, capabilities) = session
        .opened
        .as_ref()
        .filter(|(key, _, _)| key.0 == document)
        .map_or(
            (0, Capabilities::default()),
            |(_, document, capabilities)| (document.page_count().unwrap_or(0), *capabilities),
        );
    EditState {
        page_count,
        dirty,
        can_undo,
        can_redo,
        capabilities,
    }
}

fn apply_watermark(
    document: &mut impl PdfDocument,
    id: Ticket,
    mut pages: Vec<u32>,
    placement: rspdf::engine::WatermarkPlacement,
    mut content: WatermarkContent,
    cancel: &Cancellation,
    send: &impl Fn(ResultMessage) -> bool,
) -> Result<(), PdfError> {
    pages.sort_unstable();
    pages.dedup();
    let count = document.page_count().unwrap_or(0);
    if pages.is_empty() || pages.len() > 10_000 || pages.iter().any(|page| *page >= count) {
        return Err(PdfError::InvalidPage);
    }
    let total = pages.len();
    let _ = send(ResultMessage::WatermarkProgress { id, done: 0, total });
    match &mut content {
        WatermarkContent::Image {
            image,
            effect,
            scale,
        } => {
            effect.apply(&mut image.pixels);
            document.prepare_image_watermark(image, cancel)?;
            let mut done = 0;
            for batch in pages.chunks(rspdf::engine::WATERMARK_BATCH_PAGES) {
                cancel.check()?;
                done += batch.len();
                document.place_image_watermark_batch(
                    batch,
                    placement,
                    *scale,
                    done == total,
                    cancel,
                )?;
                let _ = send(ResultMessage::WatermarkProgress { id, done, total });
            }
        }
        WatermarkContent::Text {
            text,
            font,
            size,
            color,
        } => {
            for (index, page) in pages.into_iter().enumerate() {
                cancel.check()?;
                let dim = document.page_dimensions(page, cancel)?;
                let overlay = watermark_text_overlay(
                    text,
                    *font,
                    *size,
                    *color,
                    placement,
                    [dim.width_points, dim.height_points],
                );
                document.add_text_overlays(page, &[overlay], cancel)?;
                if index + 1 == total || index % (total / 100).max(1) == 0 {
                    let _ = send(ResultMessage::WatermarkProgress {
                        id,
                        done: index + 1,
                        total,
                    });
                }
            }
        }
    }
    Ok(())
}

fn expected_pages(
    document: &mut impl PdfDocument,
    cancel: &Cancellation,
) -> Result<(u32, Vec<(PageDimensions, u8)>), PdfError> {
    let count = document
        .page_count()
        .ok_or_else(|| PdfError::InvalidDocument("Document has no readable page count".into()))?;
    if count == 0 || count > 10_000 {
        return Err(PdfError::InvalidDocument(
            "Unsupported page count for save validation".into(),
        ));
    }
    let mut pages = Vec::with_capacity(count as usize);
    for page in 0..count {
        cancel.check()?;
        let dimensions = document.page_dimensions(page, cancel)?;
        let rotation = document.page_rotation(page, cancel)?;
        pages.push((dimensions, rotation));
    }
    Ok((count, pages))
}

fn validate_saved(
    document: &mut impl PdfDocument,
    count: u32,
    expected: &[(PageDimensions, u8)],
    cancel: &Cancellation,
) -> Result<(), PdfError> {
    let actual = document
        .page_count()
        .ok_or_else(|| PdfError::InvalidDocument("Saved copy has no readable page count".into()))?;
    if actual != count {
        return Err(PdfError::InvalidDocument(format!(
            "Saved copy has {actual} pages; expected {count}"
        )));
    }
    for (index, entry) in expected.iter().enumerate() {
        cancel.check()?;
        let page = index as u32;
        let dimensions = document.page_dimensions(page, cancel)?;
        if (dimensions.width_points - entry.0.width_points).abs() > 0.01
            || (dimensions.height_points - entry.0.height_points).abs() > 0.01
        {
            return Err(PdfError::InvalidDocument(format!(
                "Saved copy page {} has unexpected dimensions",
                index + 1
            )));
        }
        let rotation = document.page_rotation(page, cancel)?;
        if rotation != entry.1 {
            return Err(PdfError::InvalidDocument(format!(
                "Saved copy page {} has unexpected rotation",
                index + 1
            )));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn winansi_supported(ch: char) -> bool {
    let code = ch as u32;
    ch.is_ascii()
        || (0xA0..=0xFF).contains(&code)
        || matches!(
            code,
            0x20AC
                | 0x201A
                | 0x0192
                | 0x201E
                | 0x2026
                | 0x2020
                | 0x2021
                | 0x02C6
                | 0x2030
                | 0x0160
                | 0x2039
                | 0x0152
                | 0x017D
                | 0x2018
                | 0x2019
                | 0x201C
                | 0x201D
                | 0x2022
                | 0x2013
                | 0x2014
                | 0x02DC
                | 0x2122
                | 0x0161
                | 0x203A
                | 0x0153
                | 0x017E
                | 0x0178
        )
}

fn apply_ocr_layer<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    session: &mut Session<E, F>,
    send: &G,
    id: Ticket,
    path: &Path,
    pages: &[OcrPage],
    cancel: &Cancellation,
) -> Result<OcrLayerStats, PdfError> {
    cancel.check()?;
    if pages.is_empty() || pages.len() > 1_000 {
        return Err(PdfError::InvalidPage);
    }
    let key = (id.document, id.generation);
    let mut skipped = 0u32;
    let mut omitted: Vec<OcrOmission> = Vec::new();
    let mut unrepresentable_words = 0u32;
    let mut work: Vec<(u32, Vec<OcrWord>)> = Vec::new();
    {
        let document = session.document(key, path, cancel, send)?;
        let page_count = document.page_count().unwrap_or(0);
        for ocr in pages {
            cancel.check()?;
            if ocr.page >= page_count {
                return Err(PdfError::InvalidPage);
            }
            if !document.text_page(ocr.page, cancel)?.is_empty() {
                skipped += 1;
                omitted.push(OcrOmission {
                    page: ocr.page + 1,
                    reason: 0,
                });
                continue;
            }
            let all_words: Vec<OcrWord> = ocr
                .lines
                .iter()
                .flat_map(|line| line.words.iter().cloned())
                .filter(|word| !word.text.trim().is_empty())
                .collect();
            if all_words.is_empty() {
                skipped += 1;
                omitted.push(OcrOmission {
                    page: ocr.page + 1,
                    reason: 1,
                });
                continue;
            }
            let mut words = Vec::with_capacity(all_words.len());
            let mut page_unrepresentable = 0u32;
            for word in all_words {
                if word.text.chars().all(winansi_supported) {
                    words.push(word);
                } else {
                    page_unrepresentable += 1;
                }
            }
            unrepresentable_words = unrepresentable_words.saturating_add(page_unrepresentable);
            if words.is_empty() {
                skipped += 1;
                omitted.push(OcrOmission {
                    page: ocr.page + 1,
                    reason: 2,
                });
                continue;
            }
            work.push((ocr.page, words));
        }
    }
    if work.is_empty() {
        return Err(PdfError::Backend(
            "No scanned pages with recognized words need an OCR layer".into(),
        ));
    }
    let added = std::cell::Cell::new(0u32);
    let mut failure: Option<bool> = None;
    rspdf::startup_trace::mark("ocr_layer_start");
    edit_document(session, send, id, path, cancel, |document| {
        let outcome = (|| -> Result<(), PdfError> {
            for (page, words) in work {
                cancel.check()?;
                document.add_ocr_text_layer(page, &words, cancel)?;
                added.set(added.get() + 1);
            }
            Ok(())
        })();
        if let Err(error) = outcome {
            failure = Some(matches!(error, PdfError::Cancelled));
            return Err(error);
        }
        Ok(())
    });
    rspdf::startup_trace::mark("ocr_layer_end");
    if added.get() == 0 || failure.is_some() {
        // Drop the open document so unrecorded partial edits cannot persist.
        session.close();
        return Err(if failure == Some(true) {
            PdfError::Cancelled
        } else {
            PdfError::Backend("OCR layer could not be added".into())
        });
    }
    cancel.check()?;
    Ok(OcrLayerStats {
        added: added.get(),
        skipped,
        omitted,
        unrepresentable_words,
    })
}

fn decode_base64(input: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(input.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in input.bytes() {
        if byte == b'=' {
            break;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    String::from_utf8(bytes).ok()
}

fn run_ocr_image(
    powershell: &Path,
    script: &Path,
    image: &Path,
    language: &str,
    page: u32,
    cancel: &Cancellation,
) -> Result<OcrPage, PdfError> {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut child = Command::new(powershell)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(script)
        .arg("-ImagePath")
        .arg(image)
        .arg("-Language")
        .arg(language)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(0x0800_0000)
        .spawn()
        .map_err(|error| PdfError::Backend(format!("Windows OCR could not start: {error}")))?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PdfError::Backend(format!(
                    "Windows OCR wait failed: {error}"
                )));
            }
        }
        if cancel.check().is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PdfError::Cancelled);
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    };
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    if let Some(pipe) = stdout_pipe.as_mut() {
        let _ = pipe.read_to_end(&mut stdout);
    }
    if let Some(pipe) = stderr_pipe.as_mut() {
        let _ = pipe.read_to_end(&mut stderr);
    }
    if !status.success() {
        let message = String::from_utf8_lossy(&stderr).trim().to_string();
        return Err(PdfError::Backend(if message.is_empty() {
            "Windows OCR failed".into()
        } else {
            format!("Windows OCR failed: {message}")
        }));
    }
    let output = String::from_utf8_lossy(&stdout);
    let mut lines = output.lines();
    let header = lines.next().unwrap_or_default().trim();
    let mut parts = header.split_whitespace();
    if parts.next() != Some("RSPDFOCR") || parts.next() != Some("2") {
        return Err(PdfError::Backend(
            "Windows OCR returned an invalid response".into(),
        ));
    }
    let width = parts
        .next()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| (1..=16_384).contains(value))
        .ok_or_else(|| PdfError::Backend("Windows OCR returned invalid dimensions".into()))?;
    let height = parts
        .next()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| (1..=16_384).contains(value))
        .ok_or_else(|| PdfError::Backend("Windows OCR returned invalid dimensions".into()))?;
    let expected_lines = parts
        .next()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value <= 2_000)
        .ok_or_else(|| PdfError::Backend("Windows OCR returned invalid line count".into()))?;
    let expected_words = parts
        .next()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value <= 3_000)
        .ok_or_else(|| PdfError::Backend("Windows OCR returned invalid word count".into()))?;
    let mut parsed_lines: Vec<OcrLine> = Vec::new();
    let mut word_count = 0usize;
    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.first() == Some(&"L") {
            if fields.len() != 2 {
                return Err(PdfError::Backend(
                    "Windows OCR returned an invalid line".into(),
                ));
            }
            let text = decode_base64(fields[1])
                .filter(|text| text.chars().count() <= 4_096)
                .ok_or_else(|| PdfError::Backend("Windows OCR returned invalid text".into()))?;
            parsed_lines.push(OcrLine {
                text,
                words: Vec::new(),
            });
        } else if fields.first() == Some(&"W") {
            if fields.len() != 6 {
                return Err(PdfError::Backend(
                    "Windows OCR returned an invalid word".into(),
                ));
            }
            let text = decode_base64(fields[1])
                .filter(|text| text.chars().count() <= 256)
                .ok_or_else(|| PdfError::Backend("Windows OCR returned invalid text".into()))?;
            let x = fields[2].parse::<f64>().map_err(|_| {
                PdfError::Backend("Windows OCR returned invalid coordinates".into())
            })?;
            let y = fields[3].parse::<f64>().map_err(|_| {
                PdfError::Backend("Windows OCR returned invalid coordinates".into())
            })?;
            let w = fields[4].parse::<f64>().map_err(|_| {
                PdfError::Backend("Windows OCR returned invalid coordinates".into())
            })?;
            let h = fields[5].parse::<f64>().map_err(|_| {
                PdfError::Backend("Windows OCR returned invalid coordinates".into())
            })?;
            if !(x.is_finite()
                && y.is_finite()
                && w.is_finite()
                && h.is_finite()
                && w > 0.0
                && h > 0.0
                && x >= -8.0
                && y >= -8.0
                && x + w <= f64::from(width) + 8.0
                && y + h <= f64::from(height) + 8.0)
            {
                return Err(PdfError::Backend(
                    "Windows OCR returned out-of-range coordinates".into(),
                ));
            }
            let Some(current) = parsed_lines.last_mut() else {
                return Err(PdfError::Backend(
                    "Windows OCR returned a word without a line".into(),
                ));
            };
            current.words.push(OcrWord {
                text,
                x0: (x / f64::from(width)).clamp(0.0, 1.0),
                y0: (y / f64::from(height)).clamp(0.0, 1.0),
                x1: ((x + w) / f64::from(width)).clamp(0.0, 1.0),
                y1: ((y + h) / f64::from(height)).clamp(0.0, 1.0),
            });
            word_count += 1;
        } else {
            return Err(PdfError::Backend(
                "Windows OCR returned an unknown record".into(),
            ));
        }
    }
    if parsed_lines.len() != expected_lines || word_count != expected_words {
        return Err(PdfError::Backend(
            "Windows OCR response count mismatch".into(),
        ));
    }
    let text = parsed_lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(OcrPage {
        page,
        text,
        lines: parsed_lines,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_ocr<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    session: &mut Session<E, F>,
    send: &G,
    id: Ticket,
    path: &Path,
    pages: Vec<u32>,
    language: &str,
    cancel: &Cancellation,
) -> Result<Vec<OcrPage>, PdfError> {
    cancel.check()?;
    if pages.is_empty()
        || pages.len() > 1_000
        || !matches!(language, "es-ES" | "en-US")
        || pages.iter().any(|page| *page >= 100_000)
    {
        return Err(PdfError::InvalidPage);
    }
    let powershell = ocr_helper::powershell().map_err(PdfError::Backend)?;
    let helper = ocr_helper::materialize().map_err(PdfError::Backend)?;
    let script = helper.script().to_path_buf();
    let key = (id.document, id.generation);
    let mut sorted = pages;
    sorted.sort_unstable();
    sorted.dedup();
    let total = sorted.len() as u32;
    let mut results = Vec::with_capacity(sorted.len());
    for (index, page) in sorted.iter().enumerate() {
        cancel.check()?;
        rspdf::startup_trace::mark("ocr_raster_start");
        let frame = {
            let document = session.document(key, path, cancel, send)?;
            document.render_for_export(*page, 200, cancel)?
        };
        rspdf::startup_trace::mark("ocr_raster_end");
        let temp = helper.dir().join(format!("ocr-page-{index}.png"));
        let encoded = encode_frame(
            &temp,
            frame.width,
            frame.height,
            &frame.pixels,
            ImageFormat::Png,
            90,
        );
        if let Err(reason) = encoded {
            let _ = fs::remove_file(&temp);
            return Err(PdfError::Render(format!(
                "Cannot encode the OCR page: {reason}"
            )));
        }
        rspdf::startup_trace::mark("ocr_recognize_start");
        let result = run_ocr_image(&powershell, &script, &temp, language, *page, cancel);
        rspdf::startup_trace::mark("ocr_recognize_end");
        let _ = fs::remove_file(&temp);
        results.push(result?);
        let _ = send(ResultMessage::OcrProgress {
            id,
            completed: index as u32 + 1,
            total,
        });
    }
    Ok(results)
}

#[allow(clippy::too_many_arguments)]
fn save_document<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    session: &mut Session<E, F>,
    send: &G,
    id: Ticket,
    path: &Path,
    destination: &Path,
    overwrite: bool,
    protected: &[PathBuf],
    cancel: &Cancellation,
) {
    let key = (id.document, id.generation);
    let factory = session.make_engine.clone();
    let result = (|| {
        let (count, expected) = {
            let document = session.document(key, path, cancel, send)?;
            expected_pages(document, cancel)?
        };
        let document = session.document(key, path, cancel, send)?;
        let validate = |temporary: &Path| -> Result<(), PdfError> {
            let saved_engine = factory();
            let mut saved = saved_engine.open(temporary, cancel)?;
            validate_saved(&mut saved, count, &expected, cancel)
        };
        mark("validated_copy_start");
        let saved = transaction::save_copy_validated(
            document,
            destination,
            overwrite,
            protected,
            cancel,
            validate,
        );
        mark("validated_copy_end");
        saved?;
        Ok(())
    })();
    if result.is_ok() {
        session.mark_saved(id.document);
    } else if matches!(result, Err(PdfError::Backend(_))) {
        session.close();
    }
    let state = current_state(session, id.document);
    let _ = send(ResultMessage::Edited { id, result, state });
}

#[allow(clippy::too_many_arguments)]
fn extract_document<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    session: &mut Session<E, F>,
    send: &G,
    id: Ticket,
    path: &Path,
    indices: &[u32],
    destination: &Path,
    overwrite: bool,
    protected: &[PathBuf],
    cancel: &Cancellation,
) {
    let key = (id.document, id.generation);
    let factory = session.make_engine.clone();
    let result = (|| {
        if indices.is_empty() || indices.len() > 10_000 {
            return Err(PdfError::InvalidPage);
        }
        let mut expected = Vec::with_capacity(indices.len());
        {
            let document = session.document(key, path, cancel, send)?;
            for &page in indices {
                expected.push((
                    document.page_dimensions(page, cancel)?,
                    document.page_rotation(page, cancel)?,
                ));
            }
        }
        let document = session.document(key, path, cancel, send)?;
        let validate = |temporary: &Path| -> Result<(), PdfError> {
            let saved_engine = factory();
            let mut saved = saved_engine.open(temporary, cancel)?;
            validate_saved(&mut saved, indices.len() as u32, &expected, cancel)
        };
        transaction::extract_pages_validated(
            document,
            indices,
            destination,
            overwrite,
            protected,
            cancel,
            validate,
        )
    })();
    let state = current_state(session, id.document);
    let _ = send(ResultMessage::Edited { id, result, state });
}

fn inspect_indices(count: u32, indices: &[u32]) -> Result<(), PdfError> {
    if indices.is_empty() || indices.len() > 100_000 {
        return Err(PdfError::InvalidPage);
    }
    let mut seen = std::collections::BTreeSet::new();
    for &index in indices {
        if index >= count || !seen.insert(index) {
            return Err(PdfError::InvalidPage);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn combine_documents<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    session: &mut Session<E, F>,
    send: &G,
    id: Ticket,
    sources: &[(PathBuf, Vec<u32>)],
    destination: &Path,
    overwrite: bool,
    protected: &[PathBuf],
    cancel: &Cancellation,
) {
    let factory = session.make_engine.clone();
    let result = (|| {
        if sources.is_empty() || sources.len() > 64 {
            return Err(PdfError::InvalidPage);
        }
        let mut expected = Vec::new();
        for (source, indices) in sources {
            let engine = factory();
            let mut document = engine.open(source, cancel)?;
            let count = document
                .page_count()
                .ok_or_else(|| PdfError::InvalidDocument("No page count".into()))?;
            inspect_indices(count, indices)?;
            for &index in indices {
                expected.push((
                    document.page_dimensions(index, cancel)?,
                    document.page_rotation(index, cancel)?,
                ));
            }
        }
        let engine = factory();
        let validate = |temporary: &Path| -> Result<(), PdfError> {
            let saved_engine = factory();
            let mut saved = saved_engine.open(temporary, cancel)?;
            validate_saved(&mut saved, expected.len() as u32, &expected, cancel)
        };
        transaction::combine_pages_validated(
            &engine,
            sources,
            destination,
            overwrite,
            protected,
            cancel,
            validate,
        )
    })();
    let state = current_state(session, id.document);
    let _ = send(ResultMessage::Edited { id, result, state });
}

#[allow(clippy::too_many_arguments)]
fn divide_document<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    session: &mut Session<E, F>,
    send: &G,
    id: Ticket,
    path: &Path,
    groups: &[Vec<u32>],
    outputs: &[PathBuf],
    protected: &[PathBuf],
    cancel: &Cancellation,
) {
    let result = (|| {
        if groups.is_empty() || groups.len() != outputs.len() || groups.len() > 1_000 {
            return Err(PdfError::InvalidPage);
        }
        for (index, output) in outputs.iter().enumerate() {
            cancel.check()?;
            transaction::validate_target(output, false, protected)?;
            for previous in &outputs[..index] {
                if transaction::same_file(previous, output) {
                    return Err(PdfError::Access("Duplicate divide destination".into()));
                }
            }
        }
        let factory = session.make_engine.clone();
        let key = (id.document, id.generation);
        let total = groups.len() as u32;
        let mut outcome = DivideOutcome::default();
        for (index, (group, output)) in groups.iter().zip(outputs.iter()).enumerate() {
            if cancel.check().is_err() {
                outcome.failures.push((output.clone(), "Cancelled".into()));
                continue;
            }
            let one = (|| {
                let mut expected = Vec::with_capacity(group.len());
                {
                    let document = session.document(key, path, cancel, send)?;
                    let count = document
                        .page_count()
                        .ok_or_else(|| PdfError::InvalidDocument("No page count".into()))?;
                    inspect_indices(count, group)?;
                    for &page in group {
                        expected.push((
                            document.page_dimensions(page, cancel)?,
                            document.page_rotation(page, cancel)?,
                        ));
                    }
                }
                let document = session.document(key, path, cancel, send)?;
                let validate = |temporary: &Path| -> Result<(), PdfError> {
                    let saved_engine = factory();
                    let mut saved = saved_engine.open(temporary, cancel)?;
                    validate_saved(&mut saved, expected.len() as u32, &expected, cancel)
                };
                transaction::extract_pages_validated(
                    document, group, output, false, protected, cancel, validate,
                )
            })();
            match one {
                Ok(()) => {
                    outcome.published.push(output.clone());
                    let _ = send(ResultMessage::DivideProgress {
                        id,
                        done: index as u32 + 1,
                        total,
                    });
                }
                Err(error) => outcome.failures.push((output.clone(), format!("{error}"))),
            }
        }
        Ok(outcome)
    })();
    let _ = send(ResultMessage::DivideDone {
        id,
        outcome: result,
    });
}

fn history_step<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    session: &mut Session<E, F>,
    send: &G,
    id: Ticket,
    path: &Path,
    cancel: &Cancellation,
    forward: bool,
) {
    let key = (id.document, id.generation);
    let result = (|| {
        let previous = {
            let history = session.history(id.document);
            let previous = history.current;
            if forward {
                if !history.can_redo() {
                    return Err(PdfError::InvalidDocument("Nothing to redo".into()));
                }
                history.current += 1;
            } else {
                if !history.can_undo() {
                    return Err(PdfError::InvalidDocument("Nothing to undo".into()));
                }
                history.current -= 1;
            }
            previous
        };
        session.close();
        let reopened = (|| {
            let document = session.document(key, path, cancel, send)?;
            if document.page_count().unwrap_or(0) == 0 {
                return Err(PdfError::InvalidDocument(
                    "History state has no readable pages".into(),
                ));
            }
            Ok(())
        })();
        if reopened.is_err() {
            session.history(id.document).current = previous;
            session.close();
        }
        reopened
    })();
    if result.is_ok() {
        session.cache.clear();
    }
    let state = current_state(session, id.document);
    let _ = send(ResultMessage::Edited { id, result, state });
}

fn discard_edits<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    session: &mut Session<E, F>,
    send: &G,
    id: Ticket,
    path: &Path,
    cancel: &Cancellation,
) {
    let key = (id.document, id.generation);
    let result = (|| {
        session.close();
        session.discard_history(id.document);
        let _ = session.document(key, path, cancel, send)?;
        Ok(())
    })();
    if result.is_ok() {
        session.cache.clear();
    }
    let state = current_state(session, id.document);
    let _ = send(ResultMessage::Edited { id, result, state });
}

pub(crate) fn thumbnail_from_raster(frame: &Frame) -> Option<Frame> {
    let source_w = usize::try_from(frame.width).ok()?;
    let source_h = usize::try_from(frame.height).ok()?;
    if source_w == 0
        || source_h == 0
        || source_w.checked_mul(source_h)?.checked_mul(4)? != frame.pixels.len()
    {
        return None;
    }
    let width = source_w
        .min(THUMBNAIL_WIDTH)
        .min((source_w * THUMBNAIL_HEIGHT / source_h).max(1));
    let height = source_h
        .min(THUMBNAIL_HEIGHT)
        .min((source_h * THUMBNAIL_WIDTH / source_w).max(1));
    let mut pixels = Vec::with_capacity(width * height * 4);
    let sample = |index, target, source, quarter| (4 * index + quarter) * source / (4 * target);
    // Four samples per output pixel keep the work bounded even for a large viewport.
    for y in 0..height {
        let top = sample(y, height, source_h, 1) * source_w;
        let bottom = sample(y, height, source_h, 3) * source_w;
        for x in 0..width {
            let left = sample(x, width, source_w, 1);
            let right = sample(x, width, source_w, 3);
            for channel in 0..4 {
                let total = [(top, left), (top, right), (bottom, left), (bottom, right)]
                    .into_iter()
                    .map(|(row, col)| u16::from(frame.pixels[4 * (row + col) + channel]))
                    .sum::<u16>();
                pixels.push(((total + 2) / 4) as u8);
            }
        }
    }
    Some(Frame {
        page: frame.page,
        count: frame.count,
        width: width as i32,
        height: height as i32,
        pixels,
    })
}

fn render_one<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    session: &mut Session<E, F>,
    send: &G,
    id: Ticket,
    path: &Path,
    page: u32,
    viewport: Option<[i32; 3]>,
    cancel: &Cancellation,
) {
    if cancel.check().is_err() {
        return;
    }
    let key = (id.document, id.generation);
    let same = session
        .opened
        .as_ref()
        .is_some_and(|(current, _, _)| *current == key);
    if !same {
        session.close();
    }
    let mut cache_key = (page, None);
    let mut geometry = None;
    let result = (|| {
        let document = match &mut session.opened {
            Some((_, document, _)) if same => document,
            _ => {
                let open_path = session.effective_path(key.0, path);
                let factory = session.make_engine.clone();
                let engine = session.engine.get_or_insert_with(factory);
                let document = engine.open(&open_path, cancel)?;
                let capabilities = document.capabilities();
                session.opened = Some((key, document, capabilities));
                let _ = send(ResultMessage::Capabilities(key.0, key.1, capabilities));
                &mut session.opened.as_mut().expect("opened above").1
            }
        };
        let target = match document.page_count() {
            Some(count) if count > 0 && page >= count => count - 1,
            _ => page,
        };
        let width = if let Some([available_w, available_h, zoom]) = viewport
            && document.capabilities().page_dimensions
        {
            let size =
                match session.cache.iter().find_map(
                    |((page, _), _, size)| {
                        if *page == target { *size } else { None }
                    },
                ) {
                    Some(size) => size,
                    None => document.page_dimensions(target, cancel)?,
                };
            geometry = Some(size);
            let requested = crate::display_raster(
                size.width_points,
                size.height_points,
                available_w,
                available_h,
                zoom,
            );
            Some(
                rspdf::engine::raster::dimensions(requested, size.width_points, size.height_points)
                    .ok_or_else(|| PdfError::Render("PDF page exceeds output bounds".into()))?
                    .0,
            )
        } else {
            None
        };
        cache_key = (target, width);
        if same
            && let Some(index) = session
                .cache
                .iter()
                .position(|(seen, _, _)| *seen == cache_key)
            && let Some(entry) = session.cache.remove(index)
        {
            let frame = Arc::clone(&entry.1);
            session.cache.push_back(entry);
            return Ok(frame);
        }
        match width {
            Some(width) => document.render_at_width(target, width, cancel),
            None => document.render(target, cancel),
        }
        .map(Arc::new)
    })();
    mark(if result.is_ok() {
        "render_completed"
    } else {
        "render_failed"
    });
    if cancel.check().is_err() {
        mark("render_stale");
        return;
    }
    if matches!(result, Err(PdfError::Backend(_))) {
        session.close();
    }
    if let Ok(frame) = &result {
        let key = (frame.page, cache_key.1);
        if !session.cache.iter().any(|(seen, _, _)| *seen == key) {
            session
                .cache
                .retain(|((page, _), _, _)| *page != frame.page);
            session.cache.push_back((key, Arc::clone(frame), geometry));
            while session.cache.len() > 2
                || session
                    .cache
                    .iter()
                    .map(|(_, item, _)| item.pixels.len())
                    .sum::<usize>()
                    > 24 * 1024 * 1024
            {
                session.cache.pop_front();
            }
        }
    }
    let actual = result.as_ref().map_or(page, |frame| frame.page);
    if result.is_ok()
        && let Some(size) = geometry
        && !send(ResultMessage::RasterGeometry(id, actual, size))
    {
        return;
    }
    let _ = send(ResultMessage::Page(id, actual, result));
}

fn step_search<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    session: &mut Session<E, F>,
    active: ActiveSearch,
    send: &G,
) -> Option<ActiveSearch> {
    if active.cancel.check().is_err() {
        return None;
    }
    let id = active.id;
    let document = match session.document(active.key, &active.path, &active.cancel, send) {
        Ok(document) => document,
        Err(PdfError::Cancelled) => return None,
        Err(error) => {
            let _ = send(ResultMessage::SearchFailed { id, error });
            return None;
        }
    };
    let page_count = document.page_count().unwrap_or(0);
    if active.next_page >= page_count {
        let _ = send(ResultMessage::Search {
            id,
            page: active.next_page.saturating_sub(1),
            matches: Vec::new(),
            complete: true,
            truncated: false,
        });
        return None;
    }
    let remaining = MAX_MATCHES.saturating_sub(active.total);
    if remaining == 0 {
        let _ = send(ResultMessage::Search {
            id,
            page: active.next_page,
            matches: Vec::new(),
            complete: true,
            truncated: true,
        });
        return None;
    }
    let page = active.next_page;
    let result = document.search_page(page, &active.query, remaining, &active.cancel);
    match result {
        Ok(matches) => {
            let mut active = active;
            active.total = active.total.saturating_add(matches.len());
            active.next_page = active.next_page.saturating_add(1);
            let done = active.next_page >= page_count;
            let truncated = active.total >= MAX_MATCHES;
            let complete = done || truncated;
            if !send(ResultMessage::Search {
                id,
                page,
                matches,
                complete,
                truncated,
            }) {
                return None;
            }
            (!complete).then_some(active)
        }
        Err(PdfError::Cancelled) => None,
        Err(error) => {
            let _ = send(ResultMessage::SearchFailed { id, error });
            None
        }
    }
}

fn step_export<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    session: &mut Session<E, F>,
    mut active: ActiveExport,
    send: &G,
) -> Option<ActiveExport> {
    if active.cancel.check().is_err() {
        active.abort();
        let _ = send(ResultMessage::ExportDone {
            id: active.id,
            result: Err(PdfError::Cancelled),
        });
        return None;
    }
    if active.image.is_some() {
        return step_image_export(session, active, send);
    }
    if active.writer.is_none() {
        if same_path(&active.path, &active.output) {
            active.abort();
            let _ = send(ResultMessage::ExportDone {
                id: active.id,
                result: Err(PdfError::Access(
                    "Export path must differ from the source PDF".into(),
                )),
            });
            return None;
        }
        if active.output.exists() && !active.overwrite {
            active.abort();
            let _ = send(ResultMessage::ExportDone {
                id: active.id,
                result: Err(PdfError::Access("Output file already exists".into())),
            });
            return None;
        }
        let (count, text_capable) =
            match session.document(active.key, &active.path, &active.cancel, send) {
                Ok(document) => {
                    let count = document.page_count().unwrap_or(0);
                    (count, document.capabilities().text)
                }
                Err(PdfError::Cancelled) => {
                    active.abort();
                    let _ = send(ResultMessage::ExportDone {
                        id: active.id,
                        result: Err(PdfError::Cancelled),
                    });
                    return None;
                }
                Err(error) => {
                    active.abort();
                    let _ = send(ResultMessage::ExportDone {
                        id: active.id,
                        result: Err(error),
                    });
                    return None;
                }
            };
        if !text_capable || count == 0 {
            active.abort();
            let _ = send(ResultMessage::ExportDone {
                id: active.id,
                result: Err(PdfError::Unsupported),
            });
            return None;
        }
        let file = match transaction::pin_output_directory(&active.output).and_then(|pins| {
            active.directory_pins = pins;
            transaction::reserve_output(&active.temp)
                .map_err(|error| PdfError::Access(error.to_string()))
        }) {
            Ok(file) => file,
            Err(error) => {
                active.abort();
                let _ = send(ResultMessage::ExportDone {
                    id: active.id,
                    result: Err(PdfError::Access(format!(
                        "Cannot create export file: {error}"
                    ))),
                });
                return None;
            }
        };
        active.writer = Some(BufWriter::new(file));
        active.total_pages = if active.single_page.is_some() {
            1
        } else {
            count
        };
        if active.single_page.is_some_and(|page| page >= count) {
            active.abort();
            let _ = send(ResultMessage::ExportDone {
                id: active.id,
                result: Err(PdfError::InvalidPage),
            });
            return None;
        }
        let _ = send(ResultMessage::ExportProgress {
            id: active.id,
            done: 0,
            total: active.total_pages,
        });
    }
    if active.next_page >= active.total_pages {
        return finish_export(active, send);
    }
    let page = active.single_page.unwrap_or(active.next_page);
    let extracted = {
        let document = match session.document(active.key, &active.path, &active.cancel, send) {
            Ok(document) => document,
            Err(PdfError::Cancelled) => {
                active.abort();
                let _ = send(ResultMessage::ExportDone {
                    id: active.id,
                    result: Err(PdfError::Cancelled),
                });
                return None;
            }
            Err(error) => {
                active.abort();
                let _ = send(ResultMessage::ExportDone {
                    id: active.id,
                    result: Err(error),
                });
                return None;
            }
        };
        document.text_page(page, &active.cancel)
    };
    let text = match extracted {
        Ok(text) => text.text(),
        Err(PdfError::Cancelled) => {
            active.abort();
            let _ = send(ResultMessage::ExportDone {
                id: active.id,
                result: Err(PdfError::Cancelled),
            });
            return None;
        }
        Err(error) => {
            active.abort();
            let _ = send(ResultMessage::ExportDone {
                id: active.id,
                result: Err(error),
            });
            return None;
        }
    };
    let mut chunk = String::new();
    if !active.first_page && !text.is_empty() {
        chunk.push_str("\n\n");
    }
    chunk.push_str(&text);
    if active.bytes.saturating_add(chunk.len()) > MAX_EXPORT_BYTES {
        active.abort();
        let _ = send(ResultMessage::ExportDone {
            id: active.id,
            result: Err(PdfError::Access(
                "Text export exceeds supported size".into(),
            )),
        });
        return None;
    }
    if let Some(writer) = active.writer.as_mut()
        && let Err(error) = writer.write_all(chunk.as_bytes())
    {
        let message = format!("Cannot write export file: {error}");
        active.abort();
        let _ = send(ResultMessage::ExportDone {
            id: active.id,
            result: Err(PdfError::Access(message)),
        });
        return None;
    }
    active.bytes = active.bytes.saturating_add(chunk.len());
    active.next_page = active.next_page.saturating_add(1);
    active.first_page = false;
    if !send(ResultMessage::ExportProgress {
        id: active.id,
        done: active.next_page,
        total: active.total_pages,
    }) {
        active.abort();
        return None;
    }
    if active.next_page >= active.total_pages {
        return finish_export(active, send);
    }
    Some(active)
}

fn image_export_target(base: &Path, count: usize, page: u32, format: ImageFormat) -> PathBuf {
    if count == 1 {
        let matches = base
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
            .is_some_and(|ext| match format {
                ImageFormat::Png => ext == "png",
                ImageFormat::Jpeg => ext == "jpg" || ext == "jpeg",
            });
        if matches {
            base.to_path_buf()
        } else {
            let mut name = base.as_os_str().to_os_string();
            name.push(".");
            name.push(format.extension());
            PathBuf::from(name)
        }
    } else {
        let stem = base
            .file_stem()
            .map_or_else(|| "page".into(), |stem| stem.to_string_lossy().into_owned());
        let parent = base
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        parent.join(format!("{stem}-{:03}.{}", page + 1, format.extension()))
    }
}

fn step_image_export<E: PdfEngine, F: Fn() -> E + Clone, G: Fn(ResultMessage) -> bool>(
    session: &mut Session<E, F>,
    mut active: ActiveExport,
    send: &G,
) -> Option<ActiveExport> {
    let cancel_fail = |active: &mut ActiveExport, error: PdfError, send: &G| {
        active.abort();
        let _ = send(ResultMessage::ExportDone {
            id: active.id,
            result: Err(error),
        });
    };
    if let Err(error) = active.cancel.check() {
        cancel_fail(&mut active, error, send);
        return None;
    }
    if active.image.is_none() {
        return finish_export(active, send);
    }
    let (count, page, dpi, format, quality) = {
        let Some(job) = active.image.as_ref() else {
            return finish_export(active, send);
        };
        (
            job.pages.len(),
            job.pages[active.next_page as usize],
            job.dpi,
            job.format,
            job.quality,
        )
    };
    let target = image_export_target(&active.output, count, page, format);
    if same_path(&active.path, &target) {
        cancel_fail(
            &mut active,
            PdfError::Access("Export path must differ from the source PDF".into()),
            send,
        );
        return None;
    }
    if target.exists() && !active.overwrite {
        cancel_fail(
            &mut active,
            PdfError::Access("Output file already exists".into()),
            send,
        );
        return None;
    }
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        cancel_fail(
            &mut active,
            PdfError::Access("Export folder does not exist".into()),
            send,
        );
        return None;
    }
    let file_name = target
        .file_name()
        .map_or_else(|| "page".into(), |name| name.to_string_lossy().into_owned());
    let temp = parent.join(format!(
        ".{file_name}.rspdf-{}-{}-{}.tmp",
        std::process::id(),
        active.id.request,
        page
    ));
    let frame = {
        let result = (|| {
            let document = session.document(active.key, &active.path, &active.cancel, send)?;
            let total = document.page_count().unwrap_or(0);
            if page >= total {
                return Err(PdfError::InvalidPage);
            }
            document.render_for_export(page, dpi, &active.cancel)
        })();
        match result {
            Ok(frame) => frame,
            Err(error) => {
                cancel_fail(&mut active, error, send);
                return None;
            }
        }
    };
    let encoded = rspdf::encode::encode_frame_memory(
        frame.width,
        frame.height,
        &frame.pixels,
        format,
        quality,
    );
    drop(frame);
    let output = (|| {
        let _directories = transaction::pin_output_directory(&target)?;
        let bytes = encoded
            .map_err(|error| PdfError::Access(format!("Cannot encode export image: {error}")))?;
        active.cancel.check()?;
        let mut file = transaction::reserve_output(&temp).map_err(|error| {
            PdfError::Access(format!("Cannot reserve export temporary: {error}"))
        })?;
        let result = (|| {
            file.write_all(&bytes)
                .and_then(|()| file.sync_all())
                .map_err(|error| PdfError::Access(format!("Cannot write export image: {error}")))?;
            active.cancel.check()?;
            transaction::publish_new_output(&file, &target)
        })();
        if result.is_err() {
            let _ = transaction::discard_output(&file);
        }
        result.map(|()| file)
    })();
    match output {
        Ok(file) => {
            if let Some(job) = active.image.as_mut().filter(|job| !job.keep_completed) {
                job.written.push(file);
            }
        }
        Err(error) => {
            cancel_fail(&mut active, error, send);
            return None;
        }
    }
    if active.image.as_ref().is_none_or(|job| !job.keep_completed)
        && let Err(error) = active.cancel.check()
    {
        cancel_fail(&mut active, error, send);
        return None;
    }
    active.next_page = active.next_page.saturating_add(1);
    active.first_page = false;
    if !send(ResultMessage::ExportProgress {
        id: active.id,
        done: active.next_page,
        total: active.total_pages,
    }) {
        active.abort();
        return None;
    }
    if active.next_page >= active.total_pages {
        let result = if count == 1 {
            target
        } else {
            parent.to_path_buf()
        };
        let _ = send(ResultMessage::ExportDone {
            id: active.id,
            result: Ok(result),
        });
        return None;
    }
    Some(active)
}

fn finish_export<G: Fn(ResultMessage) -> bool>(
    mut active: ActiveExport,
    send: &G,
) -> Option<ActiveExport> {
    let result = (|| -> Result<PathBuf, PdfError> {
        if let Some(writer) = active.writer.as_mut() {
            writer
                .flush()
                .map_err(|error| PdfError::Access(format!("Cannot flush export: {error}")))?;
            writer
                .get_ref()
                .sync_all()
                .map_err(|error| PdfError::Access(format!("Cannot sync export: {error}")))?;
        }
        let writer = active
            .writer
            .as_ref()
            .ok_or_else(|| PdfError::Backend("Export output is unavailable".into()))?;
        active.cancel.check()?;
        transaction::publish_new_output(writer.get_ref(), &active.output)?;
        Ok(active.output.clone())
    })();
    if result.is_err() {
        active.abort();
    }
    let _ = send(ResultMessage::ExportDone {
        id: active.id,
        result,
    });
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocr_winansi_whitelist_matches_helvetica_encoding() {
        for ch in ['A', 'ñ', 'Ñ', 'é', 'ü', '€', '–', '—', '“', '”', '…', '™'] {
            assert!(winansi_supported(ch), "expected supported: {ch}");
        }
        for ch in ['Ω', 'Д', '→', '✓', '中', '😀'] {
            assert!(!winansi_supported(ch), "expected unsupported: {ch}");
        }
    }

    struct Mock;
    impl PdfEngine for Mock {
        type Document = Self;
        fn open(&self, _: &std::path::Path, cancel: &Cancellation) -> Result<Self, PdfError> {
            cancel.check()?;
            Ok(Self)
        }
    }
    impl PdfDocument for Mock {
        fn page_count(&self) -> Option<u32> {
            Some(3)
        }
        fn capabilities(&self) -> Capabilities {
            Default::default()
        }
        fn render(&mut self, page: u32, cancel: &Cancellation) -> Result<Frame, PdfError> {
            cancel.check()?;
            Ok(Frame {
                page,
                count: 3,
                width: 1,
                height: 1,
                pixels: vec![page as u8; 4],
            })
        }
    }

    struct TextMock;
    impl PdfEngine for TextMock {
        type Document = Self;
        fn open(&self, _: &std::path::Path, cancel: &Cancellation) -> Result<Self, PdfError> {
            cancel.check()?;
            Ok(Self)
        }
    }
    impl PdfDocument for TextMock {
        fn page_count(&self) -> Option<u32> {
            Some(3)
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                metadata: false,
                page_dimensions: false,
                text: true,
                copy: true,
                edit: false,
                annotate: false,
                ..Capabilities::default()
            }
        }
        fn render(&mut self, page: u32, cancel: &Cancellation) -> Result<Frame, PdfError> {
            cancel.check()?;
            Ok(Frame {
                page,
                count: 3,
                width: 1,
                height: 1,
                pixels: vec![0; 4],
            })
        }
        fn text_page(&mut self, page: u32, cancel: &Cancellation) -> Result<TextPage, PdfError> {
            cancel.check()?;
            let text = format!("page {page} alpha alpha");
            Ok(TextPage {
                page,
                width_points: 100.0,
                height_points: 100.0,
                chars: text
                    .chars()
                    .map(|ch| rspdf::text::TextChar {
                        unicode: u32::from(ch),
                        rect: None,
                    })
                    .collect(),
            })
        }
    }

    fn ticket(request: u64) -> Ticket {
        Ticket {
            document: 1,
            generation: 1,
            request,
        }
    }

    #[test]
    fn renders_only_the_latest_queued_page() {
        let (send, receive) = mpsc::channel();
        for page in [0, 1, 2] {
            send.send(Request::Render {
                id: Ticket {
                    document: 1,
                    generation: 1,
                    request: page as u64,
                },
                path: "demo.pdf".into(),
                page,
                viewport: None,
                cancel: Cancellation::default(),
            })
            .unwrap();
        }
        drop(send);
        let rendered = std::cell::Cell::new(0);
        render_jobs(
            || Mock,
            receive,
            |event| {
                let ResultMessage::Page(id, page, Ok(frame)) = event else {
                    return true;
                };
                assert_eq!((id.request, page, frame.pixels[0]), (2, 2, 2));
                rendered.set(rendered.get() + 1);
                true
            },
            |_, _, _| Err(PdfError::Unsupported),
        );
        assert_eq!(rendered.get(), 1);
    }

    #[test]
    fn clamps_out_of_range_page_before_rendering_and_reports_actual_page() {
        let (send, receive) = mpsc::channel();
        send.send(Request::Render {
            id: Ticket {
                document: 1,
                generation: 1,
                request: 7,
            },
            path: "demo.pdf".into(),
            page: 999,
            viewport: None,
            cancel: Cancellation::default(),
        })
        .unwrap();
        drop(send);
        let rendered = std::cell::RefCell::new(Vec::new());
        render_jobs(
            || Mock,
            receive,
            |event| {
                let ResultMessage::Page(id, page, Ok(frame)) = event else {
                    return true;
                };
                assert_eq!((id.request, page, frame.page, frame.count), (7, 2, 2, 3));
                rendered.borrow_mut().push(page);
                true
            },
            |_, _, _| Err(PdfError::Unsupported),
        );
        assert_eq!(rendered.borrow().as_slice(), [2]);
    }

    #[test]
    fn cancelled_restoration_emits_no_result() {
        struct Waiting;
        impl PdfEngine for Waiting {
            type Document = Self;
            fn open(&self, _: &std::path::Path, cancel: &Cancellation) -> Result<Self, PdfError> {
                cancel.check()?;
                Ok(Self)
            }
        }
        impl PdfDocument for Waiting {
            fn page_count(&self) -> Option<u32> {
                Some(3)
            }
            fn capabilities(&self) -> Capabilities {
                Default::default()
            }
            fn render(&mut self, _: u32, cancel: &Cancellation) -> Result<Frame, PdfError> {
                cancel.check()?;
                Ok(Frame {
                    page: 0,
                    count: 3,
                    width: 1,
                    height: 1,
                    pixels: vec![0; 4],
                })
            }
        }
        let (send, receive) = mpsc::channel();
        let cancel = Cancellation::default();
        cancel.cancel();
        send.send(Request::Render {
            id: Ticket {
                document: 1,
                generation: 1,
                request: 1,
            },
            path: "demo.pdf".into(),
            page: 999,
            viewport: None,
            cancel,
        })
        .unwrap();
        drop(send);
        let emitted = std::cell::Cell::new(0);
        render_jobs(
            || Waiting,
            receive,
            |_| {
                emitted.set(emitted.get() + 1);
                true
            },
            |_, _, _| Err(PdfError::Unsupported),
        );
        assert_eq!(emitted.get(), 0);
    }

    #[test]
    fn search_is_incremental_and_reports_completion() {
        let (send, receive) = mpsc::channel();
        send.send(Request::Search {
            id: ticket(10),
            path: "demo.pdf".into(),
            query: SearchQuery::new("alpha", false, false).unwrap(),
            cancel: Cancellation::default(),
        })
        .unwrap();
        drop(send);
        let updates = std::cell::RefCell::new(Vec::new());
        let total = std::cell::Cell::new(0usize);
        render_jobs(
            || TextMock,
            receive,
            |event| {
                if let ResultMessage::Search {
                    page,
                    matches,
                    complete,
                    ..
                } = event
                {
                    total.set(total.get() + matches.len());
                    updates
                        .borrow_mut()
                        .push((page, matches.len(), total.get(), complete));
                }
                true
            },
            |_, _, _| Err(PdfError::Unsupported),
        );
        assert_eq!(
            updates.borrow().as_slice(),
            [(0, 2, 2, false), (1, 2, 4, false), (2, 2, 6, true)]
        );
    }

    #[test]
    fn render_preempts_background_search() {
        let (send, receive) = mpsc::channel();
        send.send(Request::Search {
            id: ticket(10),
            path: "demo.pdf".into(),
            query: SearchQuery::new("alpha", false, false).unwrap(),
            cancel: Cancellation::default(),
        })
        .unwrap();
        send.send(Request::Render {
            id: ticket(11),
            path: "demo.pdf".into(),
            page: 1,
            viewport: None,
            cancel: Cancellation::default(),
        })
        .unwrap();
        drop(send);
        let order = std::cell::RefCell::new(Vec::new());
        render_jobs(
            || TextMock,
            receive,
            |event| {
                match event {
                    ResultMessage::Page(_, page, _) => order.borrow_mut().push(("page", page)),
                    ResultMessage::Search { page, .. } => order.borrow_mut().push(("search", page)),
                    ResultMessage::Text(_, _page, Ok(text)) => {
                        assert!(text.text().contains("alpha"));
                    }
                    _ => {}
                }
                true
            },
            |_, _, _| Err(PdfError::Unsupported),
        );
        let seen = order.borrow();
        let page_position = seen.iter().position(|(kind, _)| *kind == "page").unwrap();
        let search_positions: Vec<_> = seen
            .iter()
            .enumerate()
            .filter(|(_, (kind, _))| *kind == "search")
            .map(|(index, _)| index)
            .collect();
        // A queued render runs first; search resumes one page per turn afterwards.
        let search_position = search_positions.first().copied().unwrap();
        assert!(page_position < search_position);
        assert!(
            seen.iter()
                .any(|(kind, page)| *kind == "search" && *page == 2)
        );
    }

    #[test]
    fn export_writes_utf8_progress_and_never_overwrites_without_permission() {
        let folder =
            std::env::temp_dir().join(format!("rspdf-worker-export-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let output = folder.join("out.txt");
        let (send, receive) = mpsc::channel();
        send.send(Request::Export {
            id: ticket(20),
            path: "demo.pdf".into(),
            output: output.clone(),
            overwrite: false,
            page: None,
            cancel: Cancellation::default(),
        })
        .unwrap();
        drop(send);
        let done = std::cell::RefCell::new(None);
        render_jobs(
            || TextMock,
            receive,
            |event| {
                if let ResultMessage::ExportDone { result, .. } = event {
                    *done.borrow_mut() = Some(result);
                }
                true
            },
            |_, _, _| Err(PdfError::Unsupported),
        );
        assert!(done.borrow().as_ref().unwrap().is_ok());
        let text = fs::read_to_string(&output).unwrap();
        assert!(text.contains("page 0 alpha alpha"));
        assert!(text.contains("page 2 alpha alpha"));
        assert!(text.contains("\n\n"));
        assert!(fs::read_dir(&folder).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
        fs::write(&output, "keep").unwrap();
        let (send, receive) = mpsc::channel();
        send.send(Request::Export {
            id: ticket(21),
            path: "demo.pdf".into(),
            output: output.clone(),
            overwrite: false,
            page: None,
            cancel: Cancellation::default(),
        })
        .unwrap();
        drop(send);
        let failed = std::cell::Cell::new(false);
        render_jobs(
            || TextMock,
            receive,
            |event| {
                if let ResultMessage::ExportDone { result, .. } = event {
                    failed.set(result.is_err());
                }
                true
            },
            |_, _, _| Err(PdfError::Unsupported),
        );
        assert!(failed.get());
        assert_eq!(fs::read_to_string(&output).unwrap(), "keep");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn cancelled_export_removes_temporary_file() {
        let folder =
            std::env::temp_dir().join(format!("rspdf-worker-cancel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let output = folder.join("out.txt");
        let (send, receive) = mpsc::channel();
        let cancel = Cancellation::default();
        cancel.cancel();
        send.send(Request::Export {
            id: ticket(30),
            path: "demo.pdf".into(),
            output: output.clone(),
            overwrite: false,
            page: None,
            cancel,
        })
        .unwrap();
        drop(send);
        let cancelled = std::cell::Cell::new(false);
        render_jobs(
            || TextMock,
            receive,
            |event| {
                if let ResultMessage::ExportDone { result, .. } = event {
                    cancelled.set(matches!(result, Err(PdfError::Cancelled)));
                }
                true
            },
            |_, _, _| Err(PdfError::Unsupported),
        );
        assert!(cancelled.get());
        assert!(!output.exists());
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        fs::remove_dir_all(folder).unwrap();
    }

    #[derive(Clone)]
    struct EditMock;

    fn snapshot_pages(path: &Path) -> u32 {
        let Ok(bytes) = fs::read(path) else {
            return 3;
        };
        String::from_utf8_lossy(&bytes)
            .lines()
            .find_map(|line| line.strip_prefix("SNAP:"))
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(3)
    }

    struct EditDoc {
        pages: u32,
    }

    impl PdfEngine for EditMock {
        type Document = EditDoc;
        fn open(&self, path: &Path, cancel: &Cancellation) -> Result<EditDoc, PdfError> {
            cancel.check()?;
            Ok(EditDoc {
                pages: snapshot_pages(path),
            })
        }
    }

    impl PdfDocument for EditDoc {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                page_dimensions: true,
                ..Capabilities::default()
            }
        }
        fn page_count(&self) -> Option<u32> {
            Some(self.pages)
        }
        fn page_dimensions(
            &mut self,
            _page: u32,
            _cancel: &Cancellation,
        ) -> Result<PageDimensions, PdfError> {
            Ok(PageDimensions {
                width_points: 100.0,
                height_points: 200.0,
            })
        }
        fn page_rotation(&mut self, _page: u32, _cancel: &Cancellation) -> Result<u8, PdfError> {
            Ok(0)
        }
        fn render(&mut self, page: u32, cancel: &Cancellation) -> Result<Frame, PdfError> {
            cancel.check()?;
            Ok(Frame {
                page,
                count: self.pages,
                width: 1,
                height: 1,
                pixels: vec![self.pages as u8; 4],
            })
        }
        fn editable(&self) -> bool {
            true
        }
        fn insert_blank_page(
            &mut self,
            _index: u32,
            _cancel: &Cancellation,
        ) -> Result<(), PdfError> {
            self.pages += 1;
            Ok(())
        }
        fn save_as_copy(
            &mut self,
            writer: &mut dyn Write,
            _cancel: &Cancellation,
        ) -> Result<(), PdfError> {
            writer
                .write_all(format!("%PDF-1.4\nSNAP:{}\n%%EOF\n", self.pages).as_bytes())
                .map_err(|error| PdfError::Access(error.to_string()))
        }
    }

    #[test]
    fn edits_survive_document_switches_with_bounded_undo_redo_and_validation() {
        let folder =
            std::env::temp_dir().join(format!("rspdf-worker-edits-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let original = folder.join("original.pdf");
        fs::write(&original, "%PDF-1.4\nSNAP:3\n%%EOF\n").unwrap();
        let original_before = fs::read(&original).unwrap();
        let destination = folder.join("saved.pdf");
        let snapshot_dir = std::env::temp_dir().join(format!("rspdf-edits-{}", std::process::id()));
        let _ = fs::remove_dir_all(&snapshot_dir);

        let ticket = |document: DocId, generation: u64, request: u64| Ticket {
            document,
            generation,
            request,
        };
        let render =
            |document: DocId, generation: u64, request: u64, path: &Path| Request::Render {
                id: ticket(document, generation, request),
                path: path.to_path_buf(),
                page: 0,
                viewport: None,
                cancel: Cancellation::default(),
            };
        // Run the worker on another thread so each request is observed before
        // the next one is sent (the worker coalesces queued renders).
        let (job_tx, job_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            render_jobs(
                || EditMock,
                job_rx,
                move |message| result_tx.send(message).is_ok(),
                |_, _, _| Err(PdfError::Unsupported),
            );
        });
        let expect_edited = |expected_ok: bool| {
            loop {
                let message = result_rx
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .expect("edited message");
                if let ResultMessage::Edited { result, .. } = message {
                    assert_eq!(result.is_ok(), expected_ok, "{result:?}");
                    break;
                }
            }
        };
        let expect_pages = |expected: u8| {
            loop {
                let message = result_rx
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .expect("page message");
                if let ResultMessage::Page(_, _, Ok(frame)) = message {
                    assert_eq!(frame.pixels[0], expected);
                    break;
                }
            }
        };

        job_tx.send(render(1, 1, 1, &original)).unwrap();
        expect_pages(3);
        job_tx
            .send(Request::InsertBlankPage {
                id: ticket(1, 1, 2),
                path: original.clone(),
                index: 0,
                cancel: Cancellation::default(),
            })
            .unwrap();
        expect_edited(true);
        job_tx.send(render(1, 2, 3, &original)).unwrap();
        expect_pages(4);
        job_tx
            .send(Request::Undo {
                id: ticket(1, 2, 4),
                path: original.clone(),
                cancel: Cancellation::default(),
            })
            .unwrap();
        expect_edited(true);
        job_tx.send(render(1, 3, 5, &original)).unwrap();
        expect_pages(3);
        job_tx
            .send(Request::Redo {
                id: ticket(1, 3, 6),
                path: original.clone(),
                cancel: Cancellation::default(),
            })
            .unwrap();
        expect_edited(true);
        job_tx.send(render(1, 4, 7, &original)).unwrap();
        expect_pages(4);
        // Switching to another document keeps the edited state of document 1.
        job_tx
            .send(render(2, 1, 8, &folder.join("other.pdf")))
            .unwrap();
        expect_pages(3);
        job_tx.send(render(1, 5, 9, &original)).unwrap();
        expect_pages(4);
        job_tx
            .send(Request::SaveAsCopy {
                id: ticket(1, 5, 10),
                path: original.clone(),
                destination: destination.clone(),
                overwrite: false,
                protected: vec![original.clone()],
                cancel: Cancellation::default(),
            })
            .unwrap();
        expect_edited(true);
        job_tx.send(render(1, 5, 11, &original)).unwrap();
        expect_pages(4);
        job_tx
            .send(Request::DiscardEdits {
                id: ticket(1, 5, 12),
                path: original.clone(),
                cancel: Cancellation::default(),
            })
            .unwrap();
        expect_edited(true);
        job_tx.send(render(1, 6, 13, &original)).unwrap();
        expect_pages(3);
        job_tx
            .send(Request::Undo {
                id: ticket(1, 6, 14),
                path: original.clone(),
                cancel: Cancellation::default(),
            })
            .unwrap();
        expect_edited(false);
        drop(job_tx);
        worker.join().unwrap();

        let saved = fs::read(&destination).unwrap();
        assert_eq!(saved, b"%PDF-1.4\nSNAP:4\n%%EOF\n");
        assert_eq!(fs::read(&original).unwrap(), original_before);
        assert!(!snapshot_dir.exists(), "snapshot folder must be cleaned");
        fs::remove_dir_all(folder).unwrap();
    }
}
