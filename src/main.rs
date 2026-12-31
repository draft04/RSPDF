// RSPDF-owned code: GPL v3 only with the permission in LICENSE-EXCEPTION.
#![cfg_attr(not(test), windows_subsystem = "windows")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum BackendChoice {
    Default,
    Auto,
    System,
    Auxiliary,
    Lua,
}

fn parse_arguments() -> (
    bool,
    BackendChoice,
    bool,
    bool,
    Vec<PathBuf>,
    Option<PathBuf>,
) {
    let mut args = std::env::args_os().skip(1);
    let mut english = false;
    let mut backend = BackendChoice::Default;
    let mut server = false;
    let mut files = Vec::new();
    let mut persistence = true;
    let mut dll = None;
    while let Some(arg) = args.next() {
        if arg == "--en" {
            english = true;
        } else if arg == "--auxiliary" {
            // Internal mode: this process serves the IPC protocol over stdio.
            server = true;
        } else if arg == "--backend" {
            if let Some(value) = args.next() {
                if value == "pdfium" || value == "auxiliary" {
                    backend = BackendChoice::Auxiliary;
                } else if value == "lua" {
                    backend = BackendChoice::Lua;
                } else if value == "auto" {
                    backend = BackendChoice::Auto;
                } else if value == "system" {
                    backend = BackendChoice::System;
                }
            }
        } else if arg == "--dll" {
            if let Some(value) = args.next() {
                dll = Some(value.into());
            }
        } else if arg == "--no-history" {
            persistence = false;
        } else {
            files.push(arg.into());
        }
    }
    (english, backend, server, persistence, files, dll)
}

mod annotationbar;
mod batch_dialog;
mod chrome;
mod compress_dialog;
mod default_app;
mod design;
mod editbar;
mod export_dialog;
mod header_dialog;
mod history;
mod home;
mod io_worker;
mod language;
mod objects;
mod ocr_dialog;
mod ocr_helper;
mod organizer;
mod overflow;
mod qpdf_dialog;
mod searchbar;
mod tabbar;
mod tabs;
mod theme;
mod toolbar;
mod tools;
mod updater_ui;
mod view_preferences;
use design::metrics;
use tabs::{DocId, Tabs, Ticket, View};
use theme::{Effective, Preference};
mod help_dialog;
mod pdf;
mod print;
mod print_dialog;
mod public_urls;
mod reader_worker;
mod watermark_dialog;
mod win;
use rspdf::{
    encode::ImageFormat,
    engine::{
        AnnotationColor, AnnotationInfo, AnnotationKind, AnnotationStroke, Cancellation,
        Capabilities, Frame, MAX_IMAGE_BYTES, MAX_STROKE_POINTS, ObjectLayers, PageObjectInfo,
        PageObjectKind, PdfError, TextStyleEdit, image_dimensions,
    },
    startup_trace::mark,
    text::{SearchQuery, TextMatch, TextPage, TextRect, selection_range, selection_rects, word_at},
};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::OsString,
    io::Read,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{Arc, mpsc},
    thread,
};
use win::*;

use reader_worker::{
    Backend, CompressionResult, EditState, MarkPosition, NumberFormat, OcrPage, READY, Request,
    ResultMessage,
};

type OcrLayerResult = Result<(u32, u32, Vec<(u32, u8)>, u32), String>;

thread_local! {
    static OCR_PAGES: RefCell<Vec<OcrPage>> = const { RefCell::new(Vec::new()) };
    static OCR_CANCEL: RefCell<Option<Cancellation>> = const { RefCell::new(None) };
    static OCR_RUNNING: RefCell<bool> = const { RefCell::new(false) };
    static OCR_PROGRESS: RefCell<Option<(u32, u32)>> = const { RefCell::new(None) };
    static OCR_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
    static OCR_LAYER: RefCell<Option<OcrLayerResult>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy)]
enum PendingClose {
    Tab(DocId),
    App,
}

struct CompressUi {
    ticket: Ticket,
    cancel: Cancellation,
    phase: u8,
    done: u32,
    total: u32,
    result: Option<Result<CompressionResult, PdfError>>,
}

struct PrintUi {
    ticket: Ticket,
    cancel: Cancellation,
    done: u32,
    total: u32,
    sent: u32,
    result: Option<Result<(), PdfError>>,
}

struct PrintPreviewUi {
    ticket: Ticket,
    cancel: Cancellation,
    page: u32,
    result: Option<Result<Frame, PdfError>>,
}

#[derive(Clone)]
struct ImageInsert {
    data: Vec<u8>,
    pixel_w: u32,
    pixel_h: u32,
    preview: std::rc::Rc<chrome::PreviewBitmap>,
}

#[derive(Clone)]
enum PendingEdit {
    Annotation(AnnotationKind),
    UpdateAnnotation,
    RemoveAnnotation,
    InsertText(String),
    InsertImage(ImageInsert),
    MoveObject,
    ScaleObject,
    RemoveObject,
    EditObjectText,
    FormText,
    HeaderFooter,
    Watermark,
    Numbering,
    Undo,
    Redo,
    Save(PathBuf),
}

struct AnnotationDrag {
    item: AnnotationInfo,
    start: (f64, f64),
    bounds: TextRect,
    resize: (bool, bool),
}

struct AnnotationPresentation {
    edit: Ticket,
    raster: Option<Ticket>,
    retried: bool,
    drag: AnnotationDrag,
    layers: Option<DragLayers>,
}

#[derive(Clone, Debug)]
enum FormClick {
    None,
    Handled,
    Toggle(u32),
    Options {
        field: u32,
        at: [i32; 2],
    },
    Edit {
        field: u32,
        name: String,
        value: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DragLayerKey {
    index: u32,
    generation: u64,
    page: u32,
    size: [i32; 2],
}

struct DragLayers {
    key: DragLayerKey,
    background: chrome::PreviewBitmap,
    foreground: chrome::PreviewBitmap,
}

struct ObjectDrag {
    object: PageObjectInfo,
    mode: ObjectDragMode,
    start: (f64, f64),
    current: (f64, f64),
}

impl ObjectDrag {
    fn delta(&self) -> (f64, f64) {
        let bounds = self.object.bounds;
        (
            (self.current.0 - self.start.0).clamp(-bounds.left, 1.0 - bounds.right),
            (self.current.1 - self.start.1).clamp(-bounds.top, 1.0 - bounds.bottom),
        )
    }

    fn scale(&self) -> f64 {
        // PDFium anchors uniform scaling at the displayed top-left.
        let bounds = self.object.bounds;
        let w = bounds.right - bounds.left;
        let h = bounds.bottom - bounds.top;
        let u = (self.start.0 - bounds.left) / w.max(1e-6);
        let v = (self.start.1 - bounds.top) / h.max(1e-6);
        let dx = (self.current.0 - self.start.0) / w.max(1e-6);
        let dy = (self.current.1 - self.start.1) / h.max(1e-6);
        let limit = ((1.0 - bounds.left) / w.max(1e-6))
            .min((1.0 - bounds.top) / h.max(1e-6))
            .clamp(1.0, 20.0);
        (1.0 + (u * dx + v * dy) / (u * u + v * v).max(0.05)).clamp(0.05, limit)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ObjectDragMode {
    Move,
    Scale,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum WorkspaceMode {
    Reading,
    #[default]
    Annotate,
    Edit,
}

#[derive(Default)]
struct Reader {
    tabs: Tabs,
    view: View,
    generation: u64,
    frame: Option<Arc<Frame>>,
    paint_buffer: Option<PaintBuffer>,
    thumbs: std::collections::VecDeque<(u32, Option<Frame>)>,
    rail_first: u32,
    pending_thumb: Option<(Ticket, u32, Cancellation)>,
    visible_text: Option<(Ticket, u32)>,
    pending_document_state: Option<Ticket>,
    jobs: Option<mpsc::Sender<Request>>,
    results: Option<mpsc::Receiver<ResultMessage>>,
    request: u64,
    requested_page: u32,
    raster_viewport: Option<[i32; 3]>,
    refining_raster: bool,
    raster_geometry: Option<(u32, rspdf::engine::PageDimensions)>,
    cancel: Option<Cancellation>,
    controls: Vec<(H, i32)>,
    rail_focus: bool,
    view_preferences: view_preferences::ViewPreferences,
    last_maximized: bool,
    rail_resize: Option<i32>,
    wheel_edge: i16,
    menu_brush: H,
    preference: Preference,
    effective: Effective,
    colors: design::Palette,
    preferences_path: Option<PathBuf>,
    language: language::Preference,
    theme_menu: H,
    toolbar_tooltip: H,
    native: bool,
    password_prompt: Option<(Ticket, bool)>,
    password_open: bool,
    backend_fallback: Option<String>,
    pending: bool,
    english: bool,
    home: bool,
    home_notice: Option<String>,
    history: history::History,
    io_jobs: Option<mpsc::SyncSender<io_worker::Request>>,
    io_events: Option<mpsc::Receiver<io_worker::Event>>,
    next_io_request: u64,
    pending_recent: Option<u64>,
    pending_drop: Option<u64>,
    history_pending: usize,
    last_history_request: u64,
    progress_in_flight: bool,
    pending_opens: Vec<(PathBuf, u32, i32)>,
    pending_progress: Vec<(PathBuf, u32, i32)>,
    tabs_dirty: bool,
    capabilities: Capabilities,
    page_text: Option<Arc<TextPage>>,
    text_error: Option<String>,
    search_controls: searchbar::Controls,
    search_open: bool,
    search_visible: bool,
    search_query: String,
    search_match_case: bool,
    search_whole_word: bool,
    search_ticket: Option<Ticket>,
    search_cancel: Option<Cancellation>,
    search_matches: Vec<TextMatch>,
    search_active: Option<usize>,
    search_complete: bool,
    search_truncated: bool,
    search_error: Option<String>,
    selection: Option<(usize, usize)>,
    selecting: bool,
    select_anchor: Option<usize>,
    export_ticket: Option<Ticket>,
    export_cancel: Option<Cancellation>,
    export_progress: Option<(u32, u32)>,
    export_images: bool,
    image_export_dpi: u32,
    numbering_position: Option<reader_worker::MarkPosition>,
    next_text_request: u64,
    window: H,
    tab_states: HashMap<DocId, EditState>,
    organizer: Option<organizer::Organizer>,
    pending_save: Option<(Ticket, PendingClose)>,
    close_save_error: Option<String>,
    combine: Option<tools::CombineDialog>,
    divide: Option<tools::DivideDialog>,
    pending_edit: Option<(Ticket, PendingEdit)>,
    compress: Option<CompressUi>,
    print_job: Option<PrintUi>,
    print_preview: Option<PrintPreviewUi>,
    watermark_progress: Option<(usize, usize)>,
    watermark_cancel: Option<Cancellation>,
    annotation_color: Option<AnnotationColor>,
    annotations: Vec<AnnotationInfo>,
    pending_list: Option<Ticket>,
    annotations_owner: Option<(DocId, u64)>,
    selected_annotation: Option<(u32, u32)>,
    annotation_drag: Option<AnnotationDrag>,
    annotation_presentation: Option<AnnotationPresentation>,
    comments_hwnd: Option<H>,
    comments_type_filter: Option<AnnotationKind>,
    comments_page_filter: Option<u32>,
    comments_sort_page: bool,
    annotation_tool: Option<AnnotationKind>,
    annotation_width: f32,
    annotation_bar: bool,
    workspace_mode: WorkspaceMode,
    annotation_controls: Vec<(H, i32)>,
    annotation_tooltip: H,
    annotation_overflow: H,
    edit_controls: Vec<(H, i32)>,
    edit_tooltip: H,
    edit_overflow: H,
    shape_start: Option<(f64, f64)>,
    shape_current: Option<(f64, f64)>,
    shape_points: Vec<(f64, f64)>,
    text_insert: Option<String>,
    signature_text_pending: bool,
    image_insert: Option<ImageInsert>,
    insert_cursor: Option<(f64, f64)>,
    insert_text_size: f32,
    insert_text_font: rspdf::engine::TextFont,
    insert_text_color: Option<AnnotationColor>,
    insert_image_scale: f64,
    edit_select: bool,
    form_fill: bool,
    form_fields: Vec<rspdf::engine::FormField>,
    form_owner: Option<(DocId, u64, u32)>,
    form_ticket: Option<Ticket>,
    form_hover: Option<u32>,
    form_focus: Option<u32>,
    page_objects: Vec<PageObjectInfo>,
    objects_owner: Option<(DocId, u64, u32)>,
    pending_objects: Option<Ticket>,
    selected_object: Option<PageObjectInfo>,
    object_drag: Option<ObjectDrag>,
    drag_layers: Option<DragLayers>,
    pending_drag_layers: Option<(Ticket, DragLayerKey, Cancellation)>,
    reselect_object: Option<(u32, PageObjectKind)>,
}
thread_local! {
    static APP: RefCell<Reader> = RefCell::default();
    /// Mirrors `Reader::colors` for re-entrant WM_CTLCOLOR* handling during child paints.
    static PALETTE: std::cell::Cell<design::Palette> =
        const { std::cell::Cell::new(design::Palette::LIGHT) };
}
const PENDING_HISTORY_LIMIT: usize = 32;
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn same_document(first: &std::path::Path, second: &std::path::Path) -> bool {
    first == second
        || first
            .to_string_lossy()
            .to_lowercase()
            .eq(&second.to_string_lossy().to_lowercase())
}
fn history_save_failed(english: bool) -> &'static str {
    if english {
        "Could not save history. Try again."
    } else {
        "No se pudo guardar el historial. Inténtalo de nuevo."
    }
}
fn opening_label(english: bool) -> &'static str {
    if english {
        "Opening document…"
    } else {
        "Abriendo documento…"
    }
}
fn history_updating_label(english: bool) -> &'static str {
    if english {
        "Updating history…"
    } else {
        "Actualizando historial…"
    }
}
fn access_failed(english: bool, name: &str) -> String {
    if english {
        format!("Could not access the file: {name}")
    } else {
        format!("No se pudo acceder al archivo: {name}")
    }
}
fn scale(sw: i32, sh: i32, w: i32, h: i32, zoom: i32) -> (i32, i32) {
    let factor = match zoom {
        0 => (f64::from(w.max(1)) / f64::from(sw)).min(f64::from(h.max(1)) / f64::from(sh)),
        -1 => f64::from(w.max(1)) / f64::from(sw),
        _ => zoom as f64 / 100.0,
    };
    (
        (sw as f64 * factor).round().max(1.) as i32,
        (sh as f64 * factor).round().max(1.) as i32,
    )
}
fn display_raster(w: f64, h: f64, available_w: i32, available_h: i32, zoom: i32) -> u32 {
    use rspdf::engine::raster;
    let width = match zoom {
        0 => f64::from(available_w).min(f64::from(available_h) * w / h),
        -1 => f64::from(available_w),
        _ => raster::dimensions(raster::MAX_WIDTH, w, h)
            .map_or(1.0, |(width, _)| f64::from(width) * f64::from(zoom) / 100.0),
    };
    width
        .round()
        .clamp(1.0, f64::from(raster::MAX_PDFIUM_WIDTH)) as u32
}

fn mouse_point(l: H) -> (i32, i32) {
    ((l as u16) as i16 as i32, ((l >> 16) as u16) as i16 as i32)
}

fn trace_paint() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED
        .get_or_init(|| std::env::var_os("RSPDF_TRACE_STARTUP").as_deref() == Some("1".as_ref()))
}

fn page_rect_screen(page: [i32; 4], rect: TextRect) -> [i32; 4] {
    let [x, y, w, h] = page;
    let left = x + (rect.left * f64::from(w)).round() as i32;
    let top = y + (rect.top * f64::from(h)).round() as i32;
    let right = x + (rect.right * f64::from(w)).round() as i32;
    let bottom = y + (rect.bottom * f64::from(h)).round() as i32;
    [
        left.clamp(x, x + w),
        top.clamp(y, y + h),
        right.clamp(x, x + w),
        bottom.clamp(y, y + h),
    ]
}

#[allow(clippy::too_many_arguments)]
fn paint_text_overlays(
    dc: H,
    text: Option<&TextPage>,
    page: u32,
    matches: &[TextMatch],
    active_match: Option<usize>,
    selection: Option<(usize, usize)>,
    page_rect: [i32; 4],
    colors: design::Palette,
) {
    let Some(text) = text.filter(|text| text.page == page) else {
        return;
    };
    for (index, item) in matches.iter().enumerate() {
        if item.page != page || active_match == Some(index) {
            continue;
        }
        for rect in text.highlight_rects(item.start, item.start + item.count) {
            let target = page_rect_screen(page_rect, rect);
            chrome::alpha_fill(dc, target, colors.search_match, 95);
        }
    }
    if let Some(item) = active_match.and_then(|index| matches.get(index))
        && item.page == page
    {
        for rect in text.highlight_rects(item.start, item.start + item.count) {
            let target = page_rect_screen(page_rect, rect);
            chrome::alpha_fill(dc, target, colors.search_active, 155);
        }
    }
    if let Some((start, end)) = selection {
        for rect in text.highlight_rects(start, end) {
            let target = page_rect_screen(page_rect, rect);
            chrome::alpha_fill(dc, target, colors.selection, 115);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_annotation_preview(
    dc: H,
    kind: Option<AnnotationKind>,
    start: Option<(f64, f64)>,
    current: Option<(f64, f64)>,
    points: &[(f64, f64)],
    width: f32,
    color: AnnotationColor,
    page_rect: [i32; 4],
    dpi: i32,
) {
    let Some(kind) = kind else { return };
    let [x, y, w, h] = page_rect;
    if w <= 0 || h <= 0 {
        return;
    }
    let to_screen = |p: (f64, f64)| -> [i32; 2] {
        [
            x + (p.0 * f64::from(w)).round() as i32,
            y + (p.1 * f64::from(h)).round() as i32,
        ]
    };
    let pen_width = (width * dpi as f32 / 96.0).round().clamp(1.0, 64.0) as i32;
    let colorref = u32::from(color.green) << 8 | u32::from(color.red) | u32::from(color.blue) << 16;
    // SAFETY: painting DC is live; objects are restored and deleted below.
    unsafe {
        let pen = CreatePen(0, pen_width, colorref);
        if pen == 0 {
            return;
        }
        let old_pen = SelectObject(dc, pen);
        let old_brush = SelectObject(dc, GetStockObject(5));
        match kind {
            AnnotationKind::Ink => {
                let mut screen: Vec<[i32; 2]> = points.iter().map(|p| to_screen(*p)).collect();
                if let Some(last) = current
                    && points.last().is_none_or(|p| {
                        (p.0 - last.0).abs() > 0.0001 || (p.1 - last.1).abs() > 0.0001
                    })
                {
                    screen.push(to_screen(last));
                }
                if screen.len() >= 2 {
                    Polyline(dc, screen.as_ptr(), screen.len() as i32);
                }
            }
            AnnotationKind::Line | AnnotationKind::Arrow => {
                if let (Some(a), Some(b)) = (start, current) {
                    let (pa, pb) = (to_screen(a), to_screen(b));
                    MoveToEx(dc, pa[0], pa[1], null_mut());
                    LineTo(dc, pb[0], pb[1]);
                    if kind == AnnotationKind::Arrow {
                        let dx = f64::from(pb[0] - pa[0]);
                        let dy = f64::from(pb[1] - pa[1]);
                        let length = dx.hypot(dy);
                        if length > 1.0 {
                            let head = (length * 0.28).min(f64::from(w.min(h)) * 0.05).max(8.0);
                            let (ux, uy) = (dx / length, dy / length);
                            let spread = head * 0.45;
                            for sign in [1.0, -1.0] {
                                let wx = f64::from(pb[0]) - ux * head - uy * spread * sign;
                                let wy = f64::from(pb[1]) - uy * head + ux * spread * sign;
                                MoveToEx(dc, pb[0], pb[1], null_mut());
                                LineTo(dc, wx.round() as i32, wy.round() as i32);
                            }
                        }
                    }
                }
            }
            AnnotationKind::Rectangle | AnnotationKind::Circle => {
                if let (Some(a), Some(b)) = (start, current) {
                    let (pa, pb) = (to_screen(a), to_screen(b));
                    let (left, right) = (pa[0].min(pb[0]), pa[0].max(pb[0]));
                    let (top, bottom) = (pa[1].min(pb[1]), pa[1].max(pb[1]));
                    if kind == AnnotationKind::Rectangle {
                        Rectangle(dc, left, top, right, bottom);
                    } else {
                        Ellipse(dc, left, top, right, bottom);
                    }
                }
            }
            _ => {}
        }
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        DeleteObject(pen);
    }
}

fn paint_text_insert_preview(
    dc: H,
    text: &str,
    font: (rspdf::engine::TextFont, i32),
    color: AnnotationColor,
    point: (f64, f64),
    page_rect: [i32; 4],
) {
    let [x, y, w, h] = page_rect;
    if w <= 0 || h <= 0 || text.is_empty() {
        return;
    }
    let sx = x + (point.0 * f64::from(w)).round() as i32;
    let sy = y + (point.1 * f64::from(h)).round() as i32;
    let colorref = u32::from(color.green) << 8 | u32::from(color.red) | u32::from(color.blue) << 16;
    // Approximate preview only: the PDF object uses exact point metrics.
    let pixel_size = font.1;
    let right = (x + w).max(sx + 1);
    chrome::preview_text(
        dc,
        [
            sx,
            sy - pixel_size - pixel_size / 4,
            right,
            sy + pixel_size / 4,
        ],
        text,
        colorref,
        font,
    );
}

fn paint_image_insert_preview(
    dc: H,
    image: &ImageInsert,
    bounds: TextRect,
    page: [i32; 4],
    accent: u32,
) {
    let [left, top, right, bottom] = objects::rect_screen(page, bounds);
    image
        .preview
        .paint(dc, [left, top, right, bottom], 184, true);
    // SAFETY: painting DC is live; pen is restored and deleted below.
    unsafe {
        let pen = CreatePen(0, 1, accent);
        if pen == 0 {
            return;
        }
        let old = SelectObject(dc, pen);
        let old_brush = SelectObject(dc, GetStockObject(5));
        Rectangle(dc, left, top, right, bottom);
        SelectObject(dc, old_brush);
        SelectObject(dc, old);
        DeleteObject(pen);
    }
}

fn choose_image_path(window: H, english: bool) -> Option<PathBuf> {
    let mut buffer = vec![0u16; 32768];
    let filter = wide("Images (*.jpg;*.jpeg;*.png)\0*.jpg;*.jpeg;*.png\0All files (*.*)\0*.*\0\0");
    let title = wide(if english {
        "Insert image (JPEG/PNG)"
    } else {
        "Insertar imagen (JPEG/PNG)"
    });
    // SAFETY: the dialog receives the actual writable capacity in UTF-16 units.
    unsafe {
        let mut dialog = Open {
            size: size_of::<Open>() as u32,
            owner: window,
            file: buffer.as_mut_ptr(),
            max: buffer.len() as u32,
            filter: filter.as_ptr(),
            title: title.as_ptr() as H,
            flags: 0x180c,
            ..Default::default()
        };
        if GetOpenFileNameW(&mut dialog) == 0 {
            return None;
        }
    }
    let length = buffer.iter().position(|unit| *unit == 0)?;
    Some(OsString::from_wide(&buffer[..length]).into())
}

fn load_image_file(path: &std::path::Path) -> Result<(Vec<u8>, u32, u32), String> {
    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let length = file.metadata().map_err(|error| error.to_string())?.len();
    if length == 0 || length > MAX_IMAGE_BYTES as u64 {
        return Err("file size is outside the allowed limit".into());
    }
    let mut data = Vec::with_capacity(length as usize);
    file.take((MAX_IMAGE_BYTES as u64) + 1)
        .read_to_end(&mut data)
        .map_err(|error| error.to_string())?;
    if data.len() > MAX_IMAGE_BYTES {
        return Err("file size is outside the allowed limit".into());
    }
    let (width, height) = image_dimensions(&data)
        .ok_or_else(|| "invalid JPEG/PNG or dimensions outside limits".to_string())?;
    Ok((data, width, height))
}

fn set_clipboard(owner: H, text: &str) -> Result<(), String> {
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = units.len() * 2;
    // SAFETY: the clipboard is opened for this live owner window and every
    // handle is closed or handed to the clipboard before returning.
    unsafe {
        if OpenClipboard(owner) == 0 {
            return Err("clipboard unavailable".into());
        }
        let result = (|| {
            if EmptyClipboard() == 0 {
                return Err("clipboard unavailable".into());
            }
            let memory = GlobalAlloc(0x0002, bytes);
            if memory.is_null() {
                return Err("not enough memory".into());
            }
            let target = GlobalLock(memory);
            if target.is_null() {
                GlobalFree(memory);
                return Err("not enough memory".into());
            }
            std::ptr::copy_nonoverlapping(units.as_ptr().cast::<u8>(), target.cast::<u8>(), bytes);
            GlobalUnlock(memory);
            if SetClipboardData(13, memory as H) == 0 {
                GlobalFree(memory);
                return Err("clipboard unavailable".into());
            }
            Ok(())
        })();
        CloseClipboard();
        result
    }
}

fn choose_export_path(window: H, english: bool, default_name: &str) -> Option<PathBuf> {
    let mut buffer = vec![0u16; 1024];
    for (slot, unit) in buffer.iter_mut().zip(default_name.encode_utf16()) {
        *slot = unit;
    }
    let filter = wide("Texto UTF-8 (*.txt)\0*.txt\0All files (*.*)\0*.*\0\0");
    let extension = wide("txt");
    let title = wide(if english {
        "Export text"
    } else {
        "Exportar texto"
    });
    // SAFETY: all strings are NUL-terminated and buffer is writable for its declared capacity.
    let mut dialog = Open {
        size: size_of::<Open>() as u32,
        owner: window,
        file: buffer.as_mut_ptr(),
        max: buffer.len() as u32,
        filter: filter.as_ptr(),
        title: title.as_ptr() as H,
        ext: 1,
        default_ext: extension.as_ptr() as H,
        flags: 0x80A06,
        ..Default::default()
    };
    let accepted = unsafe { GetSaveFileNameW(&mut dialog) != 0 };
    if !accepted {
        return None;
    }
    let length = buffer.iter().position(|unit| *unit == 0)?;
    Some(OsString::from_wide(&buffer[..length]).into())
}

fn choose_image_export_path(
    window: H,
    english: bool,
    default_name: &str,
    format: ImageFormat,
) -> Option<PathBuf> {
    let mut buffer = vec![0u16; 1024];
    for (slot, unit) in buffer.iter_mut().zip(default_name.encode_utf16()) {
        *slot = unit;
    }
    let filter = match format {
        ImageFormat::Png => wide("PNG (*.png)\0*.png\0All files (*.*)\0*.*\0\0"),
        ImageFormat::Jpeg => wide("JPEG (*.jpg)\0*.jpg;*.jpeg\0All files (*.*)\0*.*\0\0"),
    };
    let extension = wide(format.extension());
    let title = wide(match (format, english) {
        (ImageFormat::Png, true) => "Export images as PNG",
        (ImageFormat::Png, false) => "Exportar imágenes como PNG",
        (ImageFormat::Jpeg, true) => "Export images as JPEG",
        (ImageFormat::Jpeg, false) => "Exportar imágenes como JPEG",
    });
    // SAFETY: all strings are NUL-terminated and buffer is writable for its declared capacity.
    let mut dialog = Open {
        size: size_of::<Open>() as u32,
        owner: window,
        file: buffer.as_mut_ptr(),
        max: buffer.len() as u32,
        filter: filter.as_ptr(),
        title: title.as_ptr() as H,
        ext: 1,
        default_ext: extension.as_ptr() as H,
        flags: 0x80A06,
        ..Default::default()
    };
    let accepted = unsafe { GetSaveFileNameW(&mut dialog) != 0 };
    if !accepted {
        return None;
    }
    let length = buffer.iter().position(|unit| *unit == 0)?;
    Some(OsString::from_wide(&buffer[..length]).into())
}

/// Parses a 1-based page range such as `1-3,5` into sorted zero-based pages.
pub(crate) fn parse_page_range(text: &str, count: u32) -> Option<Vec<u32>> {
    if count == 0 || text.chars().count() > 512 {
        return None;
    }
    let mut pages = Vec::new();
    for part in text.split([',', ';']) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let mut bounds = part.split('-');
        let first = bounds.next()?.trim().parse::<u32>().ok()?;
        let last = match bounds.next() {
            Some(value) => value.trim().parse::<u32>().ok()?,
            None => first,
        };
        if bounds.next().is_some() || first == 0 || last < first || last > count {
            return None;
        }
        for page in first..=last {
            pages.push(page - 1);
        }
        if pages.len() > 10_000 {
            return None;
        }
    }
    pages.sort_unstable();
    pages.dedup();
    (!pages.is_empty()).then_some(pages)
}

fn sync_searchbar(window: H, r: [i32; 4], dpi: i32) {
    let (visible, controls, canvas) = APP.with_borrow_mut(|a| {
        let visible = a.search_open && a.command_available(searchbar::CMD_FIND);
        a.search_visible = visible;
        (visible, a.search_controls, a.layout(r, dpi).canvas)
    });
    searchbar::layout(&controls, canvas, dpi, visible);
    let _ = window;
}

fn sync_reader_menu(window: H) {
    chrome::sync_menu_commands(window, true, |id| {
        APP.with_borrow(|a| a.command_available(id))
    });
}

fn sync_annotation_bar(window: H, r: [i32; 4], dpi: i32) {
    let (
        mode,
        visible,
        annotation_controls,
        annotation_overflow,
        annotation_states,
        edit_controls,
        edit_overflow,
        edit_states,
        bar_toggle,
    ) = APP.with_borrow(|a| {
        (
            a.workspace_mode,
            a.bar_visible(),
            a.annotation_controls.clone(),
            a.annotation_overflow,
            a.bar_states(),
            a.edit_controls.clone(),
            a.edit_overflow,
            a.edit_states(),
            a.annotation_bar,
        )
    });
    let top = chrome::Layout::context_top(r[3], dpi, visible);
    let show_annotations = visible && mode == WorkspaceMode::Annotate;
    let show_edit = visible && mode == WorkspaceMode::Edit;
    sync_workspaces(window, r[2], dpi);
    sync_reader_menu(window);
    tools::sync_divide_document();
    let (comments, organizer) = APP.with_borrow(|a| {
        let comments = a.comments_hwnd.filter(|_| !a.command_available(69));
        let organizer = a
            .organizer
            .as_ref()
            .filter(|org| {
                !a.document_ready() || a.tabs.active != Some(org.document) || !a.capabilities.edit
            })
            .map(|org| org.hwnd);
        (comments, organizer)
    });
    // SAFETY: these optional modeless windows are owned by the reader.
    unsafe {
        for panel in [comments, organizer].into_iter().flatten() {
            if IsWindowVisible(panel) != 0 {
                ShowWindow(panel, 0);
            }
        }
    }

    annotationbar::layout(
        &annotation_controls,
        annotation_overflow,
        r[2],
        top,
        dpi,
        show_annotations,
    );
    annotationbar::refresh(
        window,
        &annotation_controls,
        annotation_overflow,
        annotation_states,
    );
    editbar::layout(&edit_controls, edit_overflow, r[2], top, dpi, show_edit);
    editbar::refresh(window, &edit_controls, edit_overflow, edit_states);
    // SAFETY: menu belongs to the live main window.
    unsafe {
        let menu = GetMenu(window);
        if menu != 0 {
            CheckMenuItem(
                menu,
                33,
                if APP.with_borrow(|a| a.view_preferences.rail_collapsed) {
                    0
                } else {
                    8
                },
            );
            CheckMenuItem(menu, 84, if bar_toggle { 0x8 } else { 0 });
            CheckMenuItem(
                menu,
                51,
                if mode == WorkspaceMode::Reading {
                    0x8
                } else {
                    0
                },
            );
            CheckMenuItem(
                menu,
                52,
                if mode == WorkspaceMode::Annotate {
                    0x8
                } else {
                    0
                },
            );
            CheckMenuItem(menu, 53, if mode == WorkspaceMode::Edit { 0x8 } else { 0 });
        }
    }
}

fn sync_workspaces(window: H, width: i32, dpi: i32) {
    let gap = dip(dpi, metrics::WORKSPACE_GAP);
    let (visible, start, button_width, enabled) = APP.with_borrow(|reader| {
        let start = toolbar::end(&reader.controls, width, dpi)
            + dip(
                dpi,
                metrics::TOOLBAR_STATUS_WIDTH + 2 * metrics::TOOLBAR_STATUS_GAP,
            );
        let button_width = ((width - start - 3 * gap) / 3).min(dip(dpi, metrics::WORKSPACE_MAX));
        (
            !reader.showing_home() && button_width >= dip(dpi, metrics::WORKSPACE_MIN),
            start,
            button_width,
            [51, 52, 53].map(|id| reader.command_available(id)),
        )
    });
    // SAFETY: these are native children of the live main window.
    unsafe {
        for (index, command) in [51, 52, 53].into_iter().enumerate() {
            let child = GetDlgItem(window, command);
            if child == 0 {
                continue;
            }
            if (IsWindowEnabled(child) != 0) != enabled[index] {
                if !enabled[index] && GetFocus() == child {
                    SetFocus(window);
                }
                EnableWindow(child, i32::from(enabled[index]));
            }
            if visible {
                MoveWindow(
                    child,
                    start + (button_width + gap) * index as i32,
                    dip(dpi, metrics::CONTROL_INSET),
                    button_width,
                    dip(dpi, metrics::CONTROL_HEIGHT),
                    1,
                );
                ShowWindow(child, 5);
            } else {
                if GetFocus() == child {
                    SetFocus(window);
                }
                ShowWindow(child, 0);
            }
        }
    }
}

impl Reader {
    fn document_ready(&self) -> bool {
        !self.showing_home() && self.frame.is_some() && self.view.error.is_none()
    }

    fn navigation_state(&self) -> Option<(u32, u32)> {
        let frame = self.frame.as_ref()?;
        self.document_ready().then_some((
            if self.pending {
                self.requested_page
            } else {
                self.view.page
            },
            frame.count,
        ))
    }

    pub(crate) fn command_available(&self, command: usize) -> bool {
        let ready = self.document_ready();
        let idle = self.pending_edit.is_none();
        let editable = ready && self.native && self.capabilities.edit;
        let annotatable = ready && self.native && self.capabilities.annotate;
        let text = ready && self.capabilities.text && self.capabilities.copy;
        let page_text = text
            && self
                .page_text
                .as_ref()
                .is_some_and(|t| t.page == self.view.page && !t.is_empty());
        let can_extract = ready && (!self.native || self.capabilities.copy);
        let has_ocr = || OCR_PAGES.with(|slot| !slot.borrow().is_empty());
        match command {
            1..=7 => toolbar::enabled(self.navigation_state())[command - 1],
            9 => self.tabs.active.is_some(),
            10..=13 | 33 | 51 | 84 => ready,
            22 | 24 | 320..=331 | 340 | 350..=354 | 360..=361 | 370..=372 => editable && idle,
            410 => {
                ready
                    && self.native
                    && self.capabilities.print
                    && idle
                    && self.frame.is_some()
                    && !self.showing_home()
            }
            qpdf_dialog::OPTIMIZE | qpdf_dialog::PROTECT => {
                idle && rspdf::experimental_qpdf::enabled()
            }
            355 => {
                editable
                    && idle
                    && self.form_fill
                    && self.form_focus.is_some()
                    && self.form_fields_current()
            }
            searchbar::CMD_FIND | searchbar::EDIT_ID..=searchbar::WORD_ID => text,
            searchbar::CMD_COPY => page_text && self.selection.is_some(),
            searchbar::CMD_SELECT_ALL => page_text,
            searchbar::CMD_EXPORT_PAGE | searchbar::CMD_EXPORT_DOC => {
                text && self.export_ticket.is_none()
            }
            searchbar::CMD_CANCEL_EXPORT => ready && self.export_ticket.is_some(),
            52 => annotatable,
            53 => editable,
            60..=62 => annotatable && idle && self.bar_states().has_selection,
            63 | 67..=68 | 70..=77 | 81..=83 | overflow::ANNOTATION_COMMAND => annotatable && idle,
            64..=65 => {
                ready
                    && idle
                    && (editable || annotatable)
                    && self
                        .tabs
                        .active
                        .and_then(|id| self.tab_states.get(&id))
                        .is_some_and(|state| {
                            if command == 64 {
                                state.can_undo
                            } else {
                                state.can_redo
                            }
                        })
            }
            66 => ready && self.native && idle && !self.password_open,
            69 => annotatable,
            78 => ready || self.object_drag.is_some(),
            85 => {
                if self.workspace_mode == WorkspaceMode::Edit {
                    editable
                } else {
                    annotatable
                }
            }
            86..=87 | 97..=99 | overflow::EDIT_COMMAND => editable && idle,
            90..=96 | 204 | 206..=209 => editable && idle && self.edit_states().enabled(command),
            205 => {
                if self.workspace_mode == WorkspaceMode::Annotate {
                    annotatable && idle && self.selected_page_annotation().is_some()
                } else {
                    editable && idle && self.edit_states().can_remove
                }
            }
            220..=235 => editable && idle && self.edit_states().enabled(208),
            240..=248 => editable && idle && self.edit_states().enabled(209),
            300..=305 => can_extract && self.export_ticket.is_none(),
            390 => {
                can_extract
                    && idle
                    && !self.showing_home()
                    && self.frame.is_some()
                    && self.export_ticket.is_none()
            }
            380..=383 => can_extract && OCR_CANCEL.with(|slot| slot.borrow().is_none()),
            384 | 386 => can_extract && has_ocr(),
            385 => ready && OCR_CANCEL.with(|slot| slot.borrow().is_some()),
            387 => editable && idle && can_extract && has_ocr(),
            1000.. => self
                .navigation_state()
                .is_some_and(|(_, count)| command - 1000 < count as usize),
            _ => true,
        }
    }

    fn obsolete(&mut self) {
        if self.pending {
            mark("render_cancelled");
        }
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        self.request = self.request.wrapping_add(1);
        self.pending = false;
        self.refining_raster = false;
        self.visible_text = None;
        self.cancel_thumbnail();
        self.clear_objects();
    }
    fn showing_home(&self) -> bool {
        self.home || self.tabs.active.is_none()
    }

    fn next_text_ticket(&mut self) -> Option<Ticket> {
        let document = self.tabs.active?;
        self.next_text_request = self.next_text_request.wrapping_add(1);
        Some(Ticket {
            document,
            generation: self.generation,
            request: self.next_text_request,
        })
    }

    fn describe_text_error(&self, error: &PdfError) -> String {
        let message = error.to_string();
        if message.contains("not permitted") {
            if self.english {
                "Text extraction is not permitted by this PDF".into()
            } else {
                "La extracción de texto no está permitida en este PDF".into()
            }
        } else if matches!(error, PdfError::Unsupported) {
            if self.english {
                "Text features are unavailable for this PDF".into()
            } else {
                "Las funciones de texto no están disponibles para este PDF".into()
            }
        } else {
            visible_error(message, self.english)
        }
    }

    fn cancel_search(&mut self) {
        if let Some(cancel) = self.search_cancel.take() {
            cancel.cancel();
        }
        self.search_ticket = None;
        self.search_matches.clear();
        self.search_active = None;
        self.search_complete = false;
        self.search_truncated = false;
        self.search_error = None;
    }

    fn cancel_export(&mut self) {
        if let Some(cancel) = self.export_cancel.take() {
            cancel.cancel();
        }
        self.export_ticket = None;
        self.export_progress = None;
        self.export_images = false;
    }

    fn clear_page_text(&mut self) {
        self.page_text = None;
        self.text_error = None;
        self.selection = None;
        self.selecting = false;
        self.select_anchor = None;
    }

    fn search_status(&self) -> String {
        if !self.search_open || self.search_query.is_empty() {
            return String::new();
        }
        if let Some(error) = &self.search_error {
            return error.clone();
        }
        if let Some(error) = &self.text_error {
            return error.clone();
        }
        if !self.capabilities.text {
            return if self.english {
                "Text search is unavailable for this PDF".into()
            } else {
                "La búsqueda de texto no está disponible para este PDF".into()
            };
        }
        if !self.capabilities.copy {
            return if self.english {
                "PDF restricts text copy".into()
            } else {
                "El PDF restringe la copia de texto".into()
            };
        }
        if self.search_ticket.is_some() && !self.search_complete {
            return if let Some(active) = self.search_active {
                format!("{}/{}…", active + 1, self.search_matches.len())
            } else if self.english {
                "Searching…".into()
            } else {
                "Buscando…".into()
            };
        }
        if self.search_matches.is_empty() {
            return if self.search_complete {
                if self.english {
                    "No results".into()
                } else {
                    "Sin resultados".into()
                }
            } else {
                String::new()
            };
        }
        let active = self
            .search_active
            .unwrap_or(0)
            .min(self.search_matches.len() - 1);
        let suffix = if self.search_truncated {
            if self.english { " (max)" } else { " (máx.)" }
        } else {
            ""
        };
        format!("{}/{}{suffix}", active + 1, self.search_matches.len())
    }

    fn update_search_status(&self) {
        searchbar::set_status(&self.search_controls, &self.search_status());
    }

    fn start_search(&mut self) {
        self.cancel_search();
        self.text_error = None;
        if !self.search_open || self.showing_home() || self.search_query.is_empty() {
            self.update_search_status();
            return;
        }
        if !self.capabilities.text || !self.capabilities.copy {
            self.update_search_status();
            return;
        }
        let query = match SearchQuery::new(
            self.search_query.clone(),
            self.search_match_case,
            self.search_whole_word,
        ) {
            Ok(query) => query,
            Err(_) => {
                self.search_error = Some(if self.english {
                    "Invalid query".into()
                } else {
                    "Consulta no válida".into()
                });
                self.update_search_status();
                return;
            }
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let Some(id) = self.next_text_ticket() else {
            return;
        };
        let cancel = Cancellation::default();
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::Search {
                id,
                path,
                query,
                cancel: cancel.clone(),
            })
            .is_ok()
        });
        if sent {
            self.search_ticket = Some(id);
            self.search_cancel = Some(cancel);
            self.search_complete = false;
        } else {
            self.search_error = Some(if self.english {
                "Search is unavailable".into()
            } else {
                "La búsqueda no está disponible".into()
            });
        }
        self.update_search_status();
    }

    fn open_search(&mut self) {
        if !self.command_available(searchbar::CMD_FIND) {
            return;
        }
        self.search_open = true;
        if self.search_query.is_empty() {
            self.cancel_search();
            self.update_search_status();
        } else {
            self.start_search();
        }
    }

    fn close_search(&mut self) {
        self.cancel_search();
        self.search_open = false;
        self.search_query.clear();
        searchbar::set_edit_text(&self.search_controls, "");
        self.update_search_status();
    }

    fn on_search_edit(&mut self) {
        let text = searchbar::edit_text(&self.search_controls);
        if text == self.search_query {
            return;
        }
        self.search_query = text;
        self.start_search();
    }

    fn toggle_search_option(&mut self, word: bool) {
        if word {
            self.search_whole_word = !self.search_whole_word;
        } else {
            self.search_match_case = !self.search_match_case;
        }
        searchbar::refresh_buttons(&self.search_controls);
        if !self.search_query.is_empty() {
            self.start_search();
        }
        self.update_search_status();
    }

    fn next_match(&mut self, forward: bool) {
        let length = self.search_matches.len();
        if length == 0 {
            return;
        }
        let next = if forward {
            match self.search_active {
                Some(index) if index + 1 < length => index + 1,
                Some(_) if self.search_complete => 0,
                Some(index) => index,
                None => 0,
            }
        } else {
            match self.search_active {
                Some(index) if index > 0 => index - 1,
                Some(_) if self.search_complete => length - 1,
                Some(index) => index,
                None => 0,
            }
        };
        self.search_active = Some(next);
        let page = self.search_matches[next].page;
        if page != self.view.page {
            self.load(page);
        }
        self.update_search_status();
    }

    fn select_all_text(&mut self) {
        if !self.command_available(searchbar::CMD_SELECT_ALL) {
            return;
        }
        if let Some(text) = &self.page_text
            && !text.is_empty()
        {
            self.selection = Some((0, text.char_count()));
            self.selecting = false;
            self.select_anchor = None;
        }
    }

    fn copy_selection(&mut self, owner: H) {
        if !self.command_available(searchbar::CMD_COPY) {
            return;
        }
        let Some((start, end)) = self.selection else {
            return;
        };
        let Some(text) = &self.page_text else {
            return;
        };
        let selected = text.selection_text(start, end);
        if selected.is_empty() {
            return;
        }
        if let Err(error) = set_clipboard(owner, &selected) {
            self.home_notice = Some(format!(
                "{}: {error}",
                if self.english {
                    "Cannot copy text"
                } else {
                    "No se pudo copiar el texto"
                }
            ));
        }
    }

    fn viewport(&self, r: [i32; 4], dpi: i32) -> [i32; 3] {
        // The PDFium rail appears together with the first frame.
        let layout = chrome::Layout::with_bar(r, dpi, self.rail_width(), self.bar_visible());
        let gap = 2 * layout.dip(metrics::PAGE_PADDING);
        let [x0, y0, x1, y1] = layout.canvas;
        [
            (x1 - x0 - gap).max(1),
            (y1 - y0 - gap).max(1),
            self.view.zoom,
        ]
    }

    fn zoom_base(&self, frame: &Frame) -> i32 {
        if self.native {
            let (w, h) = self.document_size(frame);
            rspdf::engine::raster::dimensions(rspdf::engine::raster::MAX_WIDTH, w, h)
                .map_or(frame.width, |(w, _)| w as i32)
        } else {
            frame.width
        }
    }

    fn document_size(&self, frame: &Frame) -> (f64, f64) {
        self.raster_geometry
            .filter(|(page, _)| *page == frame.page)
            .map_or(
                (f64::from(frame.width), f64::from(frame.height)),
                |(_, size)| (size.width_points, size.height_points),
            )
    }

    fn page_size(&self, frame: &Frame, w: i32, h: i32) -> (i32, i32) {
        if !self.native {
            return scale(frame.width, frame.height, w, h, self.view.zoom);
        }
        let (page_w, page_h) = self.document_size(frame);
        let ratio = page_h / page_w;
        let wanted = match self.view.zoom {
            0 => f64::from(w.max(1)).min(f64::from(h.max(1)) / ratio),
            -1 => f64::from(w.max(1)),
            zoom => f64::from(self.zoom_base(frame)) * f64::from(zoom) / 100.0,
        };
        let width = wanted.round().max(1.0) as i32;
        let height = (wanted * ratio).round().max(1.0) as i32;
        // Choose the integral raster geometry when page rounding differs by one pixel.
        if frame.width == width && (frame.height - height).abs() <= 1 {
            (frame.width, frame.height)
        } else {
            (width, height)
        }
    }

    fn page_rect(&self, r: [i32; 4], dpi: i32) -> Option<[i32; 4]> {
        let frame = self.frame.as_ref()?;
        if !self.document_ready() {
            return None;
        }
        let layout = self.layout(r, dpi);
        let gap = layout.dip(metrics::PAGE_PADDING);
        let [x0, y0, x1, y1] = layout.canvas;
        let (w, h) = self.page_size(frame, x1 - x0 - 2 * gap, y1 - y0 - 2 * gap);
        let offset = self.view.offset.clamp(0, (h + 2 * gap - (y1 - y0)).max(0));
        let left = self.view.left.clamp(0, (w + 2 * gap - (x1 - x0)).max(0));
        let x = x0 + ((x1 - x0 - w) / 2).max(gap) - left;
        let y = y0 + ((y1 - y0 - h) / 2).max(gap) - offset;
        Some([x, y, w, h])
    }

    fn page_point(&self, px: i32, py: i32, r: [i32; 4], dpi: i32) -> Option<(f64, f64)> {
        let [x, y, w, h] = self.page_rect(r, dpi)?;
        if w <= 0 || h <= 0 || px < x || py < y || px >= x + w || py >= y + h {
            return None;
        }
        Some((
            f64::from(px - x) / f64::from(w),
            f64::from(py - y) / f64::from(h),
        ))
    }

    fn annotation_ready(&mut self, markup: bool) -> bool {
        if let Some(message) = self.editing_unavailable(true) {
            self.home_notice = Some(message);
            return false;
        }
        if markup {
            let has_selection = self.selection.is_some();
            let has_text = self
                .page_text
                .as_ref()
                .is_some_and(|text| text.page == self.view.page);
            if !has_selection || !has_text {
                self.home_notice = Some(if self.english {
                    "Select text on the page first".into()
                } else {
                    "Selecciona texto en la página primero".into()
                });
                return false;
            }
        }
        true
    }

    fn add_annotation(&mut self, kind: AnnotationKind) {
        if !self.annotation_ready(kind != AnnotationKind::Text || self.selection.is_some()) {
            return;
        }
        let mut rects = Vec::new();
        let mut contents = None;
        if kind == AnnotationKind::Text {
            contents = Some(if self.english {
                "Note".to_string()
            } else {
                "Nota".to_string()
            });
        } else {
            let Some((start, end)) = self.selection else {
                return;
            };
            let Some(text) = self
                .page_text
                .as_ref()
                .filter(|text| text.page == self.view.page)
            else {
                return;
            };
            rects = selection_rects(text, start, end);
            if rects.is_empty() {
                self.home_notice = Some(if self.english {
                    "The selection has no text boxes".into()
                } else {
                    "La selección no tiene cajas de texto".into()
                });
                return;
            }
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let color = self.annotation_color.unwrap_or(AnnotationColor::YELLOW);
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::AddAnnotation {
                id: ticket,
                path,
                page,
                kind,
                color,
                rects,
                contents,
                stroke: None,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_edit = Some((ticket, PendingEdit::Annotation(kind)));
            self.home_notice = Some(if self.english {
                "Adding annotation…".into()
            } else {
                "Añadiendo anotación…".into()
            });
        } else {
            self.home_notice = Some(if self.english {
                "Could not start the annotation: worker unavailable".into()
            } else {
                "No se pudo iniciar la anotación: trabajador no disponible".into()
            });
        }
    }

    fn reader_history(&mut self, redo: bool) {
        if !self.command_available(if redo { 65 } else { 64 }) {
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let cancel = Cancellation::default();
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            let request = if redo {
                Request::Redo {
                    id: ticket,
                    path,
                    cancel,
                }
            } else {
                Request::Undo {
                    id: ticket,
                    path,
                    cancel,
                }
            };
            jobs.send(request).is_ok()
        });
        if sent {
            self.pending_edit = Some((
                ticket,
                if redo {
                    PendingEdit::Redo
                } else {
                    PendingEdit::Undo
                },
            ));
            self.home_notice = Some(if self.english {
                if redo { "Redoing…" } else { "Undoing…" }.into()
            } else if redo {
                "Rehaciendo…".into()
            } else {
                "Deshaciendo…".into()
            });
        }
    }

    fn start_compress(&mut self, destination: PathBuf, max_dpi: u32, quality: u8) {
        if self.showing_home() || self.tabs.active.is_none() || !self.content_edit_ready() {
            return;
        }
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let protected: Vec<PathBuf> = self.tabs.items.iter().map(|tab| tab.path.clone()).collect();
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let cancel = Cancellation::default();
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::CompressPdf {
                id: ticket,
                path,
                destination,
                overwrite: true,
                protected,
                max_dpi,
                quality,
                cancel: cancel.clone(),
            })
            .is_ok()
        });
        if sent {
            self.compress = Some(CompressUi {
                ticket,
                cancel,
                phase: 0,
                done: 0,
                total: self.frame.as_ref().map_or(0, |frame| frame.count),
                result: None,
            });
        }
        self.home_notice = Some(if sent {
            if self.english {
                "Compressing PDF…".into()
            } else {
                "Comprimiendo PDF…".into()
            }
        } else if self.english {
            "Compression is unavailable".into()
        } else {
            "La compresión no está disponible".into()
        });
    }

    fn start_print_preview(&mut self, page: u32, dpi: u32, grayscale: bool) -> Option<Ticket> {
        if let Some(previous) = self.print_preview.take() {
            previous.cancel.cancel();
        }
        let ticket = self.next_text_ticket()?;
        let path = self.tabs.path()?.to_path_buf();
        let cancel = Cancellation::default();
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::PrintPreview {
                id: ticket,
                path,
                page,
                dpi,
                grayscale,
                cancel: cancel.clone(),
            })
            .is_ok()
        });
        if sent {
            self.print_preview = Some(PrintPreviewUi {
                ticket,
                cancel,
                page,
                result: None,
            });
            Some(ticket)
        } else {
            None
        }
    }

    fn start_print_job(&mut self, plan: crate::print::PrintPlan) -> bool {
        if self.print_job.is_some() {
            return false;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return false;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return false;
        };
        let cancel = Cancellation::default();
        let total = plan.pages.len() as u32;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::PrintDocument {
                id: ticket,
                path,
                plan,
                cancel: cancel.clone(),
            })
            .is_ok()
        });
        if sent {
            self.print_job = Some(PrintUi {
                ticket,
                cancel,
                done: 0,
                total,
                sent: 0,
                result: None,
            });
        }
        sent
    }

    fn cancel_print_job(&mut self) {
        if let Some(job) = self.print_job.as_ref() {
            job.cancel.cancel();
        }
    }

    fn save_reader_as_to(&mut self, destination: PathBuf) {
        if !self.command_available(66) {
            return;
        }
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let protected: Vec<PathBuf> = self.tabs.items.iter().map(|tab| tab.path.clone()).collect();
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::SaveAsCopy {
                id: ticket,
                path,
                destination: destination.clone(),
                overwrite: true,
                protected,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_edit = Some((ticket, PendingEdit::Save(destination)));
            self.home_notice = Some(if self.english {
                "Saving copy…".into()
            } else {
                "Guardando copia…".into()
            });
        }
    }

    fn comments_requested(&self) -> bool {
        self.workspace_mode == WorkspaceMode::Annotate
            || self.comments_hwnd.is_some_and(|hwnd| {
                // SAFETY: the panel belongs to this UI thread.
                unsafe { IsWindowVisible(hwnd) != 0 }
            })
    }

    fn request_annotations(&mut self) {
        // Any new list request invalidates old slot indices until the fresh
        // list arrives, so a stale index can never edit another annotation.
        self.annotations.clear();
        self.annotation_drag = None;
        self.selected_annotation = None;
        self.annotations_owner = None;
        if self.showing_home() || !self.capabilities.annotate {
            self.refresh_comments();
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::ListAnnotations {
                id: ticket,
                path,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_list = Some(ticket);
        }
        self.refresh_comments();
    }

    fn comments_visible(&self) -> Vec<AnnotationInfo> {
        let mut items: Vec<AnnotationInfo> = self
            .annotations
            .iter()
            .filter(|item| {
                self.comments_type_filter
                    .is_none_or(|kind| item.kind == kind)
                    && self
                        .comments_page_filter
                        .is_none_or(|page| item.page == page)
            })
            .cloned()
            .collect();
        if self.comments_sort_page {
            items.sort_by_key(|item| (item.page, item.index));
        }
        items
    }

    fn annotations_current(&self, page: u32, index: u32) -> bool {
        self.annotations_owner == self.tabs.active.map(|doc| (doc, self.generation))
            && self
                .annotations
                .iter()
                .any(|item| item.page == page && item.index == index)
    }

    fn refresh_comments(&mut self) {
        if let Some(hwnd) = self.comments_hwnd
            // SAFETY: the panel belongs to this UI thread.
            && unsafe { IsWindowVisible(hwnd) != 0 }
        {
            let items = self.comments_visible();
            refresh_comments_window(
                hwnd,
                &items,
                self.annotations.len(),
                self.selected_annotation,
                self.comments_type_filter,
                self.comments_page_filter,
                self.comments_sort_page,
                &self.annotations,
                self.english,
            );
        }
    }

    fn selected_annotation(&self) -> Option<AnnotationInfo> {
        let (page, index) = self.selected_annotation?;
        if self.annotations_owner != self.tabs.active.map(|doc| (doc, self.generation)) {
            return None;
        }
        self.annotations
            .iter()
            .find(|item| item.page == page && item.index == index)
            .cloned()
    }

    fn selected_page_annotation(&self) -> Option<AnnotationInfo> {
        self.selected_annotation()
            .filter(|item| item.page == self.view.page)
    }

    fn begin_annotation_drag(&mut self, x: i32, y: i32, r: [i32; 4], dpi: i32) -> bool {
        if self.workspace_mode != WorkspaceMode::Annotate
            || self.annotation_tool.is_some()
            || self.pending_edit.is_some()
            || self.annotation_presentation.is_some()
            || self.pending_list.is_some()
            || self.annotations_owner != self.tabs.active.map(|doc| (doc, self.generation))
        {
            return false;
        }
        let Some(start) = self.page_point(x, y, r, dpi) else {
            return false;
        };
        let Some(page) = self.page_rect(r, dpi) else {
            return false;
        };
        let handle = self.selected_page_annotation().and_then(|item| {
            if !matches!(
                item.kind,
                AnnotationKind::Rectangle | AnnotationKind::Circle
            ) {
                return None;
            }
            let [l, t, r, b] = objects::rect_screen(page, item.rect);
            let near = |x: i32, y: i32| (x.abs().max(y.abs())) <= dip(dpi, 7);
            let resize = if near(x - r, y - b) {
                (true, true)
            } else if near(x - r, y - (t + b) / 2) {
                (true, false)
            } else if near(x - (l + r) / 2, y - b) {
                (false, true)
            } else {
                return None;
            };
            Some((item, resize))
        });
        let hit = handle.or_else(|| {
            self.annotations
                .iter()
                .rev()
                .find(|item| {
                    item.page == self.view.page
                        && item.rect.contains(start.0, start.1)
                        && (matches!(
                            item.kind,
                            AnnotationKind::Rectangle | AnnotationKind::Circle
                        ) || item.kind.is_stroke())
                })
                .cloned()
                .map(|item| (item, (false, false)))
        });
        let Some((item, resize)) = hit else {
            self.selected_annotation = None;
            self.refresh_comments();
            return false;
        };
        self.selection = None;
        self.annotation_color = Some(item.color);
        if let Some(width) = item.width {
            self.annotation_width = width;
        }
        self.selected_annotation = Some((item.page, item.index));
        self.annotation_drag = Some(AnnotationDrag {
            bounds: item.rect,
            item,
            start,
            resize,
        });
        self.request_drag_layers();
        self.refresh_comments();
        true
    }

    fn update_annotation_drag(&mut self, x: i32, y: i32, r: [i32; 4], dpi: i32) {
        if self.annotation_drag.is_none() {
            return;
        }
        let Some([left, top, width, height]) = self.page_rect(r, dpi) else {
            return;
        };
        let Some(drag) = self.annotation_drag.as_mut() else {
            return;
        };
        if width <= 0 || height <= 0 {
            return;
        }
        let dx = f64::from(x - left) / f64::from(width) - drag.start.0;
        let dy = f64::from(y - top) / f64::from(height) - drag.start.1;
        let mut bounds = drag.item.rect;
        if !bounds.is_valid() {
            return;
        }
        if drag.resize != (false, false) {
            if drag.resize.0 {
                bounds.right =
                    (bounds.right + dx).clamp((bounds.left + 0.004).min(bounds.right), 1.0);
            }
            if drag.resize.1 {
                bounds.bottom =
                    (bounds.bottom + dy).clamp((bounds.top + 0.004).min(bounds.bottom), 1.0);
            }
        } else {
            let dx = dx.clamp(-bounds.left, 1.0 - bounds.right);
            let dy = dy.clamp(-bounds.top, 1.0 - bounds.bottom);
            bounds.left += dx;
            bounds.right += dx;
            bounds.top += dy;
            bounds.bottom += dy;
        }
        drag.bounds = bounds;
    }

    fn finish_annotation_drag(&mut self) {
        let Some(drag) = self.annotation_drag.take() else {
            return;
        };
        if self.pending_edit.is_some() || drag.bounds == drag.item.rect || !drag.bounds.is_valid() {
            return;
        }
        self.update_annotation(
            drag.item.page,
            drag.item.index,
            None,
            None,
            None,
            Some(drag.bounds),
        );
        if let Some((edit, PendingEdit::UpdateAnnotation)) = self.pending_edit.as_ref() {
            let layers = self
                .drag_layers
                .take()
                .filter(|layers| self.annotation_layer_key(&drag.item) == Some(layers.key));
            self.annotation_presentation = Some(AnnotationPresentation {
                edit: *edit,
                raster: None,
                retried: false,
                drag,
                layers,
            });
        }
    }

    fn annotation_edit_blocked(&mut self) -> bool {
        if self.pending_edit.is_some() || self.pending_list.is_some() {
            self.home_notice = Some(if self.english {
                "Another annotation change is still in progress".into()
            } else {
                "Hay otro cambio de anotación en curso".into()
            });
            return true;
        }
        false
    }

    fn send_update_annotation(
        &mut self,
        page: u32,
        index: u32,
        color: Option<AnnotationColor>,
        contents: Option<String>,
        width: Option<f32>,
    ) {
        self.update_annotation(page, index, color, contents, width, None);
    }

    fn update_annotation(
        &mut self,
        page: u32,
        index: u32,
        color: Option<AnnotationColor>,
        contents: Option<String>,
        width: Option<f32>,
        bounds: Option<TextRect>,
    ) {
        if self.annotation_edit_blocked() {
            return;
        }
        if !self.annotations_current(page, index) {
            self.home_notice = Some(if self.english {
                "The annotation is no longer current; reopen the comments list".into()
            } else {
                "La anotación ya no está vigente; vuelve a abrir la lista de comentarios".into()
            });
            self.refresh_comments();
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::UpdateAnnotation {
                id: ticket,
                path,
                page,
                index,
                color,
                contents,
                width,
                bounds,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_edit = Some((ticket, PendingEdit::UpdateAnnotation));
            self.home_notice = Some(if self.english {
                "Updating annotation…".into()
            } else {
                "Actualizando anotación…".into()
            });
        }
    }

    fn send_remove_annotation(&mut self, page: u32, index: u32) {
        if self.annotation_edit_blocked() {
            return;
        }
        if !self.annotations_current(page, index) {
            self.home_notice = Some(if self.english {
                "The annotation is no longer current; reopen the comments list".into()
            } else {
                "La anotación ya no está vigente; vuelve a abrir la lista de comentarios".into()
            });
            self.refresh_comments();
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::RemoveAnnotation {
                id: ticket,
                path,
                page,
                index,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_edit = Some((ticket, PendingEdit::RemoveAnnotation));
            self.home_notice = Some(if self.english {
                "Removing annotation…".into()
            } else {
                "Eliminando anotación…".into()
            });
        }
    }

    fn send_add_note(&mut self, text: String) -> bool {
        if !self.annotation_ready(false) {
            return false;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return false;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return false;
        };
        let color = self.annotation_color.unwrap_or(AnnotationColor::YELLOW);
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::AddAnnotation {
                id: ticket,
                path,
                page,
                kind: AnnotationKind::Text,
                color,
                rects: Vec::new(),
                contents: Some(text),
                stroke: None,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_edit = Some((ticket, PendingEdit::Annotation(AnnotationKind::Text)));
            self.home_notice = Some(if self.english {
                "Adding note…".into()
            } else {
                "Añadiendo nota…".into()
            });
        }
        sent
    }

    fn set_annotation_color(&mut self, color: AnnotationColor, label_es: &str, label_en: &str) {
        self.annotation_color = Some(color);
        if let Some(item) = self.selected_annotation() {
            self.send_update_annotation(item.page, item.index, Some(color), None, None);
            return;
        }
        self.home_notice = Some(if self.english {
            format!("Annotation color: {label_en}")
        } else {
            format!("Color de anotación: {label_es}")
        });
    }

    fn cycle_selected_annotation_color(&mut self) {
        let Some(item) = self.selected_annotation() else {
            self.home_notice = Some(if self.english {
                "Select an annotation in the list first".into()
            } else {
                "Selecciona una anotación en la lista primero".into()
            });
            return;
        };
        let palette = [
            AnnotationColor::YELLOW,
            AnnotationColor::GREEN,
            AnnotationColor::BLUE,
            AnnotationColor::PINK,
            AnnotationColor::ORANGE,
        ];
        let distance = |color: AnnotationColor| {
            let dr = i32::from(color.red) - i32::from(item.color.red);
            let dg = i32::from(color.green) - i32::from(item.color.green);
            let db = i32::from(color.blue) - i32::from(item.color.blue);
            dr * dr + dg * dg + db * db
        };
        let current = palette
            .iter()
            .position(|color| distance(*color) == 0)
            .unwrap_or_else(|| {
                palette
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, color)| distance(**color))
                    .map_or(0, |(index, _)| index)
            });
        let next = palette[(current + 1) % palette.len()];
        self.send_update_annotation(item.page, item.index, Some(next), None, None);
    }

    fn cycle_selected_annotation_width(&mut self) {
        let Some(item) = self.selected_annotation() else {
            self.home_notice = Some(if self.english {
                "Select an annotation in the list first".into()
            } else {
                "Selecciona una anotación en la lista primero".into()
            });
            return;
        };
        if !item.kind.is_stroke() {
            self.home_notice = Some(if self.english {
                "Width applies only to Line, Arrow and Freehand".into()
            } else {
                "El grosor solo aplica a Línea, Flecha y Dibujo libre".into()
            });
            return;
        }
        let widths = [1.0f32, 3.0, 6.0];
        let current = item.width.unwrap_or(3.0);
        let next = widths
            .iter()
            .copied()
            .find(|width| *width > current + 0.05)
            .unwrap_or(widths[0]);
        self.send_update_annotation(item.page, item.index, None, None, Some(next));
    }

    fn bar_visible(&self) -> bool {
        self.annotation_bar
            && self.document_ready()
            && self.workspace_mode != WorkspaceMode::Reading
    }

    fn edit_states(&self) -> editbar::States {
        let open = self.document_ready();
        let (can_undo, can_redo) = self
            .tabs
            .active
            .and_then(|id| self.tab_states.get(&id))
            .map_or((false, false), |state| (state.can_undo, state.can_redo));
        let object = self
            .selected_object
            .as_ref()
            .filter(|object| self.object_is_current(object));
        let text = object.filter(|object| object.kind == PageObjectKind::Text);
        editbar::States {
            open,
            edit: open && self.native && self.capabilities.edit && self.pending_edit.is_none(),
            active_text: self.text_insert.is_some(),
            active_image: self.image_insert.is_some(),
            text_size: text.map_or_else(
                || self.insert_text_size(),
                |o| o.font_size.unwrap_or_default(),
            ),
            font: text.map_or_else(
                || self.insert_text_font.name().to_string_lossy().into_owned(),
                |o| o.font.clone().unwrap_or_else(|| "—".into()),
            ),
            text_color: text.map_or_else(
                || self.insert_text_color(),
                |o| {
                    o.color.map_or(
                        AnnotationColor {
                            red: 0,
                            green: 0,
                            blue: 0,
                            alpha: 0,
                        },
                        |c| AnnotationColor { alpha: 255, ..c },
                    )
                },
            ),
            current_color: text.and_then(|o| o.color),
            style_edits: text.map(|o| o.style_edits),
            can_undo: can_undo
                && self.pending_edit.is_none()
                && self.native
                && (self.capabilities.edit || self.capabilities.annotate),
            can_redo: can_redo
                && self.pending_edit.is_none()
                && self.native
                && (self.capabilities.edit || self.capabilities.annotate),
            can_edit_text: object.is_some_and(|o| o.text_editable),
            can_remove: object.is_some_and(|o| o.movable),
            can_move: object.is_some_and(|o| o.movable),
            can_scale: object.is_some_and(|o| o.kind != PageObjectKind::Text && o.resizable),
        }
    }

    fn layout(&self, r: [i32; 4], dpi: i32) -> chrome::Layout {
        chrome::Layout::with_bar(
            r,
            dpi,
            if self.native && self.frame.is_some() {
                self.rail_width()
            } else {
                0
            },
            self.bar_visible(),
        )
    }

    fn rail_width(&self) -> i32 {
        if self.view_preferences.rail_collapsed {
            0
        } else {
            self.view_preferences.rail_width
        }
    }

    fn bar_states(&self) -> annotationbar::States {
        let open = self.document_ready();
        let (can_undo, can_redo) = self
            .tabs
            .active
            .and_then(|id| self.tab_states.get(&id))
            .map_or((false, false), |state| (state.can_undo, state.can_redo));
        let has_selection = open
            && self.selection.is_some()
            && self
                .page_text
                .as_ref()
                .is_some_and(|text| text.page == self.view.page);
        annotationbar::States {
            open,
            annotate: open
                && self.native
                && self.capabilities.annotate
                && self.pending_edit.is_none(),
            has_selection,
            active_tool: self.annotation_tool,
            color: self.annotation_color.unwrap_or(AnnotationColor::YELLOW),
            width: self.stroke_width(),
            can_undo: can_undo
                && self.pending_edit.is_none()
                && self.native
                && (self.capabilities.edit || self.capabilities.annotate),
            can_redo: can_redo
                && self.pending_edit.is_none()
                && self.native
                && (self.capabilities.edit || self.capabilities.annotate),
        }
    }

    fn clear_objects(&mut self) {
        self.drag_layers = None;
        if let Some((_, _, cancel)) = self.pending_drag_layers.take() {
            cancel.cancel();
        }
        self.page_objects.clear();
        self.objects_owner = None;
        self.pending_objects = None;
        self.selected_object = None;
        self.object_drag = None;
    }

    fn edit_select_active(&self) -> bool {
        self.workspace_mode == WorkspaceMode::Edit
            && self.edit_select
            && self.document_ready()
            && self.capabilities.edit
    }

    /// True when the stored selection still matches the active document,
    /// renderer generation, page and object generation.
    fn object_is_current(&self, object: &PageObjectInfo) -> bool {
        let Some((doc, generation, page)) = self.objects_owner else {
            return false;
        };
        Some(doc) == self.tabs.active
            && generation == self.generation
            && page == self.view.page
            && page == object.page
            && self.page_objects.iter().any(|candidate| {
                candidate.index == object.index
                    && candidate.generation == object.generation
                    && candidate.kind == object.kind
            })
    }

    fn selected_text_ready(&self) -> bool {
        self.selected_object.as_ref().is_some_and(|object| {
            object.kind == PageObjectKind::Text
                && object.text_editable
                && self.object_is_current(object)
                && self.capabilities.edit
                && self.pending_edit.is_none()
        })
    }

    fn request_page_objects(&mut self) {
        self.clear_objects();
        if self.workspace_mode != WorkspaceMode::Edit
            || self.showing_home()
            || self.frame.is_none()
            || !self.capabilities.edit
        {
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let page = self.view.page;
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::ListPageObjects {
                id: ticket,
                path,
                page,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_objects = Some(ticket);
        }
    }

    fn object_summary(&self, object: &PageObjectInfo) -> String {
        let kind = if object.kind == PageObjectKind::Form && object.movable {
            if self.english {
                "Image watermark"
            } else {
                "Marca de agua de imagen"
            }
        } else {
            objects::kind_label(object.kind, self.english)
        };
        let detail = match object.kind {
            PageObjectKind::Text => object
                .text
                .as_deref()
                .filter(|text| !text.is_empty())
                .map(|text| {
                    let snippet: String = text.chars().take(32).collect();
                    format!(" «{snippet}»")
                })
                .unwrap_or_default(),
            PageObjectKind::Image => object
                .pixel_size
                .map(|(width, height)| format!(" · {width}×{height} px"))
                .unwrap_or_default(),
            _ => String::new(),
        };
        if self.english {
            format!("Selected: {kind}{detail}")
        } else {
            format!("Seleccionado: {kind}{detail}")
        }
    }

    fn drag_layer_key(&self, object: &PageObjectInfo) -> Option<DragLayerKey> {
        let frame = self
            .frame
            .as_ref()
            .filter(|frame| frame.page == object.page)?;
        Some(DragLayerKey {
            index: object.index,
            generation: object.generation,
            page: object.page,
            size: [frame.width, frame.height],
        })
    }

    fn annotation_layer_key(&self, item: &AnnotationInfo) -> Option<DragLayerKey> {
        let frame = self
            .frame
            .as_ref()
            .filter(|frame| frame.page == item.page)?;
        Some(DragLayerKey {
            index: ObjectLayers::ANNOTATION_INDEX | item.index,
            generation: self.generation,
            page: item.page,
            size: [frame.width, frame.height],
        })
    }

    fn request_drag_layers(&mut self) {
        let Some(key) = self
            .annotation_drag
            .as_ref()
            .and_then(|drag| self.annotation_layer_key(&drag.item))
            .or_else(|| {
                self.object_drag
                    .as_ref()
                    .and_then(|drag| self.drag_layer_key(&drag.object))
            })
        else {
            return;
        };
        if self
            .drag_layers
            .as_ref()
            .is_some_and(|layers| layers.key == key)
            || self
                .pending_drag_layers
                .as_ref()
                .is_some_and(|(_, pending, _)| *pending == key)
        {
            return;
        }
        self.drag_layers = None;
        if let Some((_, _, cancel)) = self.pending_drag_layers.take() {
            cancel.cancel();
        }
        let (Some(id), Some(path)) = (self.next_text_ticket(), self.tabs.path().map(PathBuf::from))
        else {
            return;
        };
        let cancel = Cancellation::default();
        if self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::ObjectLayers {
                id,
                path,
                page: key.page,
                index: key.index,
                generation: key.generation,
                size: key.size,
                cancel: cancel.clone(),
            })
            .is_ok()
        }) {
            self.pending_drag_layers = Some((id, key, cancel));
        }
    }

    fn drag_patch_rects(
        &self,
        page: [i32; 4],
        drag: &ObjectDrag,
        bounds: TextRect,
    ) -> Option<([i32; 4], [i32; 4])> {
        let key = self.drag_layer_key(&drag.object)?;
        let [x, y, w, h] = page;
        let [rw, rh] = key.size;
        let [l, t, r, b] = ObjectLayers::crop(drag.object.bounds, key.size);
        let source = [
            x + (f64::from(l) * f64::from(w) / f64::from(rw)).round() as i32,
            y + (f64::from(t) * f64::from(h) / f64::from(rh)).round() as i32,
            x + (f64::from(r) * f64::from(w) / f64::from(rw)).round() as i32,
            y + (f64::from(b) * f64::from(h) / f64::from(rh)).round() as i32,
        ];
        let [sx, sy, _, _] = objects::rect_screen(page, drag.object.bounds);
        let [dx, dy, _, _] = objects::rect_screen(page, bounds);
        let factor = if drag.mode == ObjectDragMode::Scale && bounds != drag.object.bounds {
            drag.scale()
        } else {
            1.0
        };
        let map_x = |value| dx + (f64::from(value - sx) * factor).round() as i32;
        let map_y = |value| dy + (f64::from(value - sy) * factor).round() as i32;
        Some((
            source,
            [
                map_x(source[0]),
                map_y(source[1]),
                map_x(source[2]),
                map_y(source[3]),
            ],
        ))
    }

    fn paint_object_drag(&self, dc: H, page: [i32; 4], drag: &ObjectDrag, bounds: TextRect) {
        let rect = objects::rect_screen(page, bounds);
        if bounds != drag.object.bounds
            && let Some(key) = self.drag_layer_key(&drag.object)
            && let Some(layers) = self.drag_layers.as_ref().filter(|layers| layers.key == key)
            && let Some((source, target)) = self.drag_patch_rects(page, drag, bounds)
        {
            layers.background.paint(dc, source, 255, false);
            // Restrict the moved antialiasing fringe to the page, even at its edges.
            let [x, y, w, h] = page;
            // SAFETY: the destination is a live paint DC and the clip is restored below.
            unsafe {
                let saved = SaveDC(dc);
                if saved != 0 {
                    IntersectClipRect(dc, x, y, x + w, y + h);
                    layers.foreground.paint(dc, target, 255, true);
                    RestoreDC(dc, saved);
                }
            }
        }
        let [l, t, r, b] = rect;
        for edge in [
            [l, t, r, t + 1],
            [l, b - 1, r, b],
            [l, t, l + 1, b],
            [r - 1, t, r, b],
        ] {
            chrome::fill(dc, edge, self.colors.selection_marker);
        }
    }

    fn annotation_visual(&self) -> Option<(&AnnotationDrag, Option<&DragLayers>)> {
        if let Some(drag) = &self.annotation_drag {
            let layers = self
                .drag_layers
                .as_ref()
                .filter(|layers| self.annotation_layer_key(&drag.item) == Some(layers.key));
            return Some((drag, layers));
        }
        let presentation = self.annotation_presentation.as_ref()?;
        (Some(presentation.edit.document) == self.tabs.active
            && presentation.edit.generation == self.generation
            && presentation.drag.item.page == self.view.page)
            .then_some((&presentation.drag, presentation.layers.as_ref()))
    }

    fn paint_annotation_drag(
        &self,
        dc: H,
        [x, y, w, h]: [i32; 4],
        dpi: i32,
        drag: &AnnotationDrag,
        layers: Option<&DragLayers>,
    ) {
        let page = [x, y, w, h];
        let rect = objects::rect_screen(page, drag.bounds);
        if drag.bounds != drag.item.rect
            && let Some(layers) = layers
        {
            let key = layers.key;
            let [l, t, r, b] = ObjectLayers::crop(drag.item.rect, key.size);
            let [rw, rh] = key.size;
            let source = [
                x + (f64::from(l) * f64::from(w) / f64::from(rw)).round() as i32,
                y + (f64::from(t) * f64::from(h) / f64::from(rh)).round() as i32,
                x + (f64::from(r) * f64::from(w) / f64::from(rw)).round() as i32,
                y + (f64::from(b) * f64::from(h) / f64::from(rh)).round() as i32,
            ];
            let old = objects::rect_screen(page, drag.item.rect);
            let remap = |coord: i32, axis: usize| {
                let scale = f64::from(rect[axis + 2] - rect[axis])
                    / f64::from((old[axis + 2] - old[axis]).max(1));
                rect[axis] + (f64::from(coord - old[axis]) * scale).round() as i32
            };
            let target = [
                remap(source[0], 0),
                remap(source[1], 1),
                remap(source[2], 0),
                remap(source[3], 1),
            ];
            layers.background.paint(dc, source, 255, false);
            // SAFETY: the saved paint DC clips the moved layer to the visible page.
            unsafe {
                let saved = SaveDC(dc);
                if saved != 0 {
                    IntersectClipRect(dc, x, y, x + w, y + h);
                    layers.foreground.paint(dc, target, 255, true);
                    RestoreDC(dc, saved);
                }
            }
        }
        if self.workspace_mode == WorkspaceMode::Annotate {
            self.paint_annotation_selection(dc, rect, drag.item.kind, dpi);
        }
    }

    fn paint_annotation_selection(&self, dc: H, rect: [i32; 4], kind: AnnotationKind, dpi: i32) {
        let [l, t, r, b] = rect;
        let marker = self.colors.selection_marker;
        for edge in [
            [l, t, r, t + 1],
            [l, b - 1, r, b],
            [l, t, l + 1, b],
            [r - 1, t, r, b],
        ] {
            chrome::fill(dc, edge, marker);
        }
        if matches!(kind, AnnotationKind::Rectangle | AnnotationKind::Circle) {
            let half = dip(dpi, 3).max(2);
            for (cx, cy) in [(r, b), (r, (t + b) / 2), ((l + r) / 2, b)] {
                chrome::fill(dc, [cx - half, cy - half, cx + half, cy + half], marker);
            }
        }
    }

    fn annotation_drag_damage(&self, client: [i32; 4], dpi: i32) -> Option<[i32; 4]> {
        let drag = self.annotation_drag.as_ref()?;
        let page @ [x, y, w, h] = self.page_rect(client, dpi)?;
        let old = objects::rect_screen(page, drag.item.rect);
        let target = objects::rect_screen(page, drag.bounds);
        let [l, t, r, b] = self.layout(client, dpi).canvas;
        let margin = dip(dpi, 6).max(4);
        Some([
            (old[0].min(target[0]) - margin).max(x).max(l),
            (old[1].min(target[1]) - margin).max(y).max(t),
            (old[2].max(target[2]) + margin).min(x + w).min(r),
            (old[3].max(target[3]) + margin).min(y + h).min(b),
        ])
    }

    fn paint_drag_damage(&self, dc: H, client: [i32; 4], dirty: [i32; 4], dpi: i32) -> bool {
        let annotation = self.annotation_visual();
        if self.object_drag.is_none() && annotation.is_none() {
            return false;
        }
        let (Some(frame), Some(page)) = (self.frame.as_ref(), self.page_rect(client, dpi)) else {
            return false;
        };
        let [x, y, w, h] = page;
        let [l, t, r, b] = self.layout(client, dpi).canvas;
        if dirty[0] < x.max(l)
            || dirty[1] < y.max(t)
            || dirty[2] > (x + w).min(r)
            || dirty[3] > (y + h).min(b)
        {
            return false;
        }
        if !chrome::bitmap_rows(dc, frame, page, dirty) {
            return false;
        }
        paint_text_overlays(
            dc,
            self.page_text.as_deref(),
            self.view.page,
            &self.search_matches,
            self.search_active,
            self.selection,
            page,
            self.colors,
        );
        if let Some((drag, layers)) = annotation {
            self.paint_annotation_drag(dc, page, dpi, drag, layers);
        } else if let Some(drag) = &self.object_drag {
            self.paint_object_drag(
                dc,
                page,
                drag,
                self.object_preview().unwrap_or(drag.object.bounds),
            );
        }
        if self.search_open {
            searchbar::paint(
                dc,
                searchbar::rect(self.layout(client, dpi).canvas, dpi),
                self.colors,
            );
        }
        true
    }

    fn object_drag_damage(&self, client: [i32; 4], dpi: i32) -> Option<[i32; 4]> {
        let drag = self.object_drag.as_ref()?;
        let page @ [x, y, w, h] = self.page_rect(client, dpi)?;
        let [l, t, r, b] = self.layout(client, dpi).canvas;
        let bounds = self.object_preview().unwrap_or(drag.object.bounds);
        let (_, target) = self.drag_patch_rects(page, drag, bounds)?;
        let margin = dip(dpi, 5).max(3);
        Some([
            (target[0] - margin).max(x).max(l),
            (target[1] - margin).max(y).max(t),
            (target[2] + margin).min(x + w).min(r),
            (target[3] + margin).min(y + h).min(b),
        ])
    }

    fn begin_object(&mut self, px: i32, py: i32, r: [i32; 4], dpi: i32) -> bool {
        if !self.edit_select_active() {
            return false;
        }
        let Some((nx, ny)) = self.page_point(px, py, r, dpi) else {
            self.selected_object = None;
            self.object_drag = None;
            return false;
        };
        if self.pending_edit.is_some() || !self.capabilities.edit {
            return true;
        }
        if !matches!(self.objects_owner, Some((doc, generation, page))
            if Some(doc) == self.tabs.active
                && generation == self.generation
                && page == self.view.page)
        {
            self.selected_object = None;
            self.object_drag = None;
            return true;
        }
        if let Some(selected) = self.selected_object.clone()
            && selected.resizable
            && self.object_is_current(&selected)
            && let Some([x, y, w, h]) = self.page_rect(r, dpi)
        {
            let rect = objects::rect_screen([x, y, w, h], selected.bounds);
            if objects::handle_at(rect, px, py, objects::resize_handle_half(dpi)).is_some() {
                self.object_drag = Some(ObjectDrag {
                    object: selected,
                    mode: ObjectDragMode::Scale,
                    start: (nx, ny),
                    current: (nx, ny),
                });
                self.request_drag_layers();
                return true;
            }
        }
        match objects::hit_test(&self.page_objects, (nx, ny)) {
            Some(index) => {
                let object = self.page_objects[index].clone();
                self.home_notice = Some(self.object_summary(&object));
                let movable = object.movable && self.object_is_current(&object);
                self.object_drag = movable.then(|| ObjectDrag {
                    object: object.clone(),
                    mode: ObjectDragMode::Move,
                    start: (nx, ny),
                    current: (nx, ny),
                });
                self.selected_object = Some(object);
            }
            None => {
                self.selected_object = None;
                self.object_drag = None;
                self.home_notice = None;
            }
        }
        self.request_drag_layers();
        true
    }

    /// Selects the topmost object under a point for a double-click. Returns
    /// true when the object is a text object that may be edited.
    fn open_object_on_click(&mut self, px: i32, py: i32, r: [i32; 4], dpi: i32) -> bool {
        if !self.edit_select_active() {
            return false;
        }
        let Some((nx, ny)) = self.page_point(px, py, r, dpi) else {
            return false;
        };
        if !matches!(self.objects_owner, Some((doc, generation, page))
            if Some(doc) == self.tabs.active
                && generation == self.generation
                && page == self.view.page)
        {
            return false;
        }
        let Some(index) = objects::hit_test(&self.page_objects, (nx, ny)) else {
            return false;
        };
        let object = self.page_objects[index].clone();
        let editable = object.kind == PageObjectKind::Text
            && object.text_editable
            && self.object_is_current(&object);
        self.home_notice = Some(self.object_summary(&object));
        self.selected_object = Some(object);
        self.object_drag = None;
        editable
    }

    fn update_object_drag(&mut self, px: i32, py: i32, r: [i32; 4], dpi: i32) {
        if self.object_drag.is_none() {
            return;
        }
        let Some([x, y, w, h]) = self.page_rect(r, dpi) else {
            return;
        };
        if w <= 0 || h <= 0 {
            return;
        }
        let nx = (f64::from(px - x) / f64::from(w)).clamp(0.0, 1.0);
        let ny = (f64::from(py - y) / f64::from(h)).clamp(0.0, 1.0);
        if let Some(drag) = self.object_drag.as_mut() {
            drag.current = (nx, ny);
        }
    }

    /// Preview bounds for the active drag, if it changes the geometry.
    fn object_preview(&self) -> Option<TextRect> {
        let drag = self.object_drag.as_ref()?;
        if drag.mode == ObjectDragMode::Scale {
            let factor = drag.scale();
            if (factor - 1.0).abs() < 0.01 {
                return None;
            }
            return Some(objects::preview_bounds(
                &drag.object,
                (0.0, 0.0),
                Some(factor),
            ));
        }
        let (dx, dy) = drag.delta();
        if dx.abs() < 0.002 && dy.abs() < 0.002 {
            return None;
        }
        Some(objects::preview_bounds(&drag.object, (dx, dy), None))
    }

    fn finish_object_drag(&mut self) {
        let Some(drag) = self.object_drag.take() else {
            return;
        };
        if !self.object_is_current(&drag.object) {
            self.selected_object = None;
            return;
        }
        let move_delta = drag.delta();
        let scale = drag.scale();
        let noop = match drag.mode {
            ObjectDragMode::Move => move_delta.0.abs() < 0.002 && move_delta.1.abs() < 0.002,
            ObjectDragMode::Scale => (scale - 1.0).abs() < 0.01,
        };
        if noop {
            return;
        }
        if !self.content_edit_ready() {
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let page = self.view.page;
        let object = &drag.object;
        let (request, pending, label) = match drag.mode {
            ObjectDragMode::Move => (
                Request::MoveObject {
                    id: ticket,
                    path,
                    page,
                    index: object.index,
                    generation: object.generation,
                    dx: move_delta.0,
                    dy: move_delta.1,
                    rotation: 0.0,
                    cancel: Cancellation::default(),
                },
                PendingEdit::MoveObject,
                if self.english {
                    "Moving object…"
                } else {
                    "Moviendo objeto…"
                },
            ),
            ObjectDragMode::Scale => (
                Request::ScaleObject {
                    id: ticket,
                    path,
                    page,
                    index: object.index,
                    generation: object.generation,
                    sx: scale,
                    sy: scale,
                    cancel: Cancellation::default(),
                },
                PendingEdit::ScaleObject,
                if self.english {
                    "Scaling object…"
                } else {
                    "Escalando objeto…"
                },
            ),
        };
        let sent = self
            .jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send(request).is_ok());
        if sent {
            self.pending_edit = Some((ticket, pending));
            self.home_notice = Some(label.into());
        }
    }

    fn delete_selected_object(&mut self) {
        let Some(object) = self.selected_object.clone() else {
            return;
        };
        if !self.object_is_current(&object) {
            self.clear_objects();
            return;
        }
        if !object.movable {
            self.home_notice = Some(if self.english {
                "This object type cannot be deleted".into()
            } else {
                "Este tipo de objeto no se puede eliminar".into()
            });
            return;
        }
        if !self.content_edit_ready() {
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::RemoveObject {
                id: ticket,
                path,
                page,
                index: object.index,
                generation: object.generation,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_edit = Some((ticket, PendingEdit::RemoveObject));
            self.home_notice = Some(if self.english {
                "Removing object…".into()
            } else {
                "Eliminando objeto…".into()
            });
        }
    }

    fn apply_text_style(&mut self, edit: TextStyleEdit) {
        let Some(object) = self
            .selected_object
            .clone()
            .filter(|object| object.kind == PageObjectKind::Text && self.object_is_current(object))
        else {
            match edit {
                TextStyleEdit::Font(font) => self.insert_text_font = font,
                TextStyleEdit::Size(size) => self.insert_text_size = size,
                TextStyleEdit::Color(color) => self.insert_text_color = Some(color),
            }
            return;
        };
        if object.style_edits & edit.flag() == 0 || !self.content_edit_ready() {
            return;
        }
        let unchanged = match edit {
            TextStyleEdit::Font(font) => object.font.as_deref() == font.name().to_str().ok(),
            TextStyleEdit::Size(size) => object.font_size == Some(size),
            TextStyleEdit::Color(color) => object.color.is_some_and(|old| {
                color
                    == AnnotationColor {
                        alpha: color.alpha,
                        ..old
                    }
            }),
        };
        if unchanged {
            return;
        }
        let (Some(id), Some(path)) = (self.next_text_ticket(), self.tabs.path().map(PathBuf::from))
        else {
            return;
        };
        if self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::EditTextStyle {
                id,
                path,
                page: object.page,
                index: object.index,
                generation: object.generation,
                edit,
                cancel: Cancellation::default(),
            })
            .is_ok()
        }) {
            self.pending_edit = Some((id, PendingEdit::EditObjectText));
            self.reselect_object = Some((object.index, object.kind));
        }
    }

    fn apply_object_text(&mut self, text: String) {
        let Some(object) = self.selected_object.clone() else {
            return;
        };
        if !self.object_is_current(&object) || object.kind != PageObjectKind::Text {
            self.clear_objects();
            return;
        }
        if !object.text_editable {
            self.home_notice = Some(if self.english {
                "This text object cannot be edited safely (multi-line, missing font or unsupported encoding)".into()
            } else {
                "Este objeto de texto no se puede editar con seguridad (varias líneas, fuente ausente o codificación no admitida)".into()
            });
            return;
        }
        let clean: String = text
            .chars()
            .filter(|ch| *ch != '\0' && *ch != '\r' && *ch != '\n' && !ch.is_control())
            .take(1024)
            .collect();
        if clean.trim().is_empty() {
            self.home_notice = Some(if self.english {
                "Enter text to replace the object content".into()
            } else {
                "Escribe un texto para reemplazar el contenido del objeto".into()
            });
            return;
        }
        if clean == object.text.as_deref().unwrap_or_default() {
            return;
        }
        if !self.content_edit_ready() {
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::SetObjectText {
                id: ticket,
                path,
                page,
                index: object.index,
                generation: object.generation,
                text: clean.clone(),
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_edit = Some((ticket, PendingEdit::EditObjectText));
            self.home_notice = Some(if self.english {
                "Editing object text…".into()
            } else {
                "Editando texto del objeto…".into()
            });
        }
    }

    fn nudge_selected_object(&mut self, dx: f64, dy: f64) {
        let Some(object) = self.selected_object.clone() else {
            return;
        };
        if !self.object_is_current(&object)
            || !object.movable
            || !dx.is_finite()
            || !dy.is_finite()
            || !self.edit_select_active()
        {
            return;
        }
        if !self.content_edit_ready() {
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::MoveObject {
                id: ticket,
                path,
                page,
                index: object.index,
                generation: object.generation,
                dx: dx.clamp(-1.0, 1.0),
                dy: dy.clamp(-1.0, 1.0),
                rotation: 0.0,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            // Keep the object selected after a keyboard nudge so repeated arrows
            // can continue moving it once the refreshed descriptors arrive.
            self.reselect_object = Some((object.index, object.kind));
            self.pending_edit = Some((ticket, PendingEdit::MoveObject));
            self.home_notice = Some(if self.english {
                "Moving object…".into()
            } else {
                "Moviendo objeto…".into()
            });
        }
    }

    fn apply_object_position(&mut self, x_percent: f64, y_percent: f64, rotation: f64) {
        let Some(object) = self.selected_object.clone() else {
            return;
        };
        if !self.object_is_current(&object) || !object.movable {
            self.clear_objects();
            return;
        }
        if !x_percent.is_finite()
            || !y_percent.is_finite()
            || !(0.0..=100.0).contains(&x_percent)
            || !(0.0..=100.0).contains(&y_percent)
            || !(-180.0..=180.0).contains(&rotation)
        {
            self.home_notice = Some(if self.english {
                "Position: 0–100 %. Additional rotation: −180 to 180°".into()
            } else {
                "Posición: 0–100 %. Giro adicional: −180 a 180°".into()
            });
            return;
        }
        let dx = x_percent / 100.0 - object.bounds.left;
        let dy = y_percent / 100.0 - object.bounds.top;
        if !dx.is_finite()
            || !dy.is_finite()
            || (dx.abs() < 1e-6 && dy.abs() < 1e-6 && rotation == 0.0)
        {
            return;
        }
        if !self.content_edit_ready() {
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::MoveObject {
                id: ticket,
                path,
                page,
                index: object.index,
                generation: object.generation,
                dx: dx.clamp(-1.0, 1.0),
                dy: dy.clamp(-1.0, 1.0),
                rotation,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.reselect_object = Some((object.index, object.kind));
            self.pending_edit = Some((ticket, PendingEdit::MoveObject));
            self.home_notice = Some(if self.english {
                "Moving object…".into()
            } else {
                "Moviendo objeto…".into()
            });
        }
    }

    fn apply_object_size(&mut self, width_percent: f64, height_percent: f64) {
        let Some(object) = self.selected_object.clone() else {
            return;
        };
        if !self.object_is_current(&object) || !object.resizable {
            self.home_notice = Some(if self.english {
                "Only simple images can be resized".into()
            } else {
                "Solo las imágenes sencillas se pueden escalar".into()
            });
            return;
        }
        let old_width = (object.bounds.right - object.bounds.left) * 100.0;
        let old_height = (object.bounds.bottom - object.bounds.top) * 100.0;
        if !width_percent.is_finite()
            || !height_percent.is_finite()
            || !(0.1..=100.0).contains(&width_percent)
            || !(0.1..=100.0).contains(&height_percent)
            || old_width <= 0.0
            || old_height <= 0.0
        {
            self.home_notice = Some(if self.english {
                "Size must be between 0.1 and 100 % of the page".into()
            } else {
                "El tamaño debe estar entre 0,1 y 100 % de la página".into()
            });
            return;
        }
        let width_changed = (width_percent - old_width).abs() > 0.05;
        let height_changed = (height_percent - old_height).abs() > 0.05;
        let (sx, sy) = match (width_changed, height_changed) {
            (true, false) => {
                let factor = width_percent / old_width;
                (factor, factor)
            }
            (false, true) => {
                let factor = height_percent / old_height;
                (factor, factor)
            }
            (true, true) => (width_percent / old_width, height_percent / old_height),
            (false, false) => return,
        };
        if !sx.is_finite()
            || !sy.is_finite()
            || !(0.05..=20.0).contains(&sx)
            || !(0.05..=20.0).contains(&sy)
        {
            self.home_notice = Some(if self.english {
                "Scale must be between 0.05 and 20 times the current size".into()
            } else {
                "La escala debe estar entre 0,05 y 20 veces el tamaño actual".into()
            });
            return;
        }
        if !self.content_edit_ready() {
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::ScaleObject {
                id: ticket,
                path,
                page,
                index: object.index,
                generation: object.generation,
                sx,
                sy,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_edit = Some((ticket, PendingEdit::ScaleObject));
            self.home_notice = Some(if self.english {
                "Scaling image…".into()
            } else {
                "Escalando imagen…".into()
            });
        }
    }

    fn cancel_tool(&mut self) {
        if self.annotation_tool.is_some()
            || self.shape_start.is_some()
            || self.text_insert.is_some()
            || self.image_insert.is_some()
            || self.object_drag.is_some()
            || self.selected_object.is_some()
            || self.selected_annotation.is_some()
            || self.annotation_drag.is_some()
        {
            self.annotation_drag = None;
            self.selected_annotation = None;
            self.annotation_tool = None;
            self.shape_start = None;
            self.shape_current = None;
            self.shape_points.clear();
            self.text_insert = None;
            self.image_insert = None;
            self.insert_cursor = None;
            self.object_drag = None;
            self.selected_object = None;
            self.home_notice = Some(if self.english {
                "Tool cancelled".into()
            } else {
                "Herramienta cancelada".into()
            });
        }
    }

    fn insert_text_size(&self) -> f32 {
        if self.insert_text_size > 0.0 {
            self.insert_text_size
        } else {
            18.0
        }
    }

    fn insert_text_color(&self) -> AnnotationColor {
        self.insert_text_color.unwrap_or(AnnotationColor {
            red: 20,
            green: 20,
            blue: 20,
            alpha: 255,
        })
    }

    fn content_edit_ready(&mut self) -> bool {
        if let Some(message) = self.editing_unavailable(false) {
            self.home_notice = Some(message);
            return false;
        }
        if self.pending_edit.is_some() {
            self.home_notice = Some(if self.english {
                "Another change is still in progress".into()
            } else {
                "Hay otro cambio en curso".into()
            });
            return false;
        }
        true
    }

    fn editing_unavailable(&self, annotation: bool) -> Option<String> {
        let label = |es, en| if self.english { en } else { es };
        let reason = if self.showing_home() || self.tabs.active.is_none() {
            label("Abre un PDF primero", "Open a PDF first")
        } else if let Some(error) = &self.view.error {
            return Some(error.clone());
        } else if self.frame.is_none() {
            label("El PDF se está cargando", "The PDF is still loading")
        } else if !self.native {
            return self.backend_fallback_message().or_else(|| {
                Some(
                    label(
                        "El documento está abierto en modo de solo lectura.",
                        "The document is open in read-only mode.",
                    )
                    .into(),
                )
            });
        } else if annotation && !self.capabilities.annotate {
            label(
                "El PDF restringe las anotaciones",
                "The PDF disallows annotations",
            )
        } else if !annotation && !self.capabilities.edit {
            label(
                "El PDF restringe las modificaciones",
                "The PDF disallows modifications",
            )
        } else {
            return None;
        };
        Some(reason.into())
    }

    fn backend_fallback_message(&self) -> Option<String> {
        self.backend_fallback.as_ref().map(|_| {
            if self.english {
                "Read-only mode"
            } else {
                "Modo de solo lectura"
            }
            .into()
        })
    }

    fn accept_insert_text(&mut self, text: String) {
        let clean: String = text
            .chars()
            .filter(|ch| *ch != '\0' && *ch != '\r' && *ch != '\n')
            .take(512)
            .collect();
        self.begin_text_placement(clean.trim().to_owned(), false);
    }

    fn begin_text_placement(&mut self, text: String, signature: bool) {
        if text.trim().is_empty() {
            self.home_notice = Some(if self.english {
                "Enter some text to insert".into()
            } else {
                "Escribe un texto para insertar".into()
            });
            return;
        }
        if !self.content_edit_ready() {
            return;
        }
        self.workspace_mode = WorkspaceMode::Edit;
        self.edit_select = false;
        self.annotation_tool = None;
        self.shape_start = None;
        self.shape_current = None;
        self.shape_points.clear();
        self.insert_cursor = None;
        if signature {
            self.image_insert = None;
        }
        self.text_insert = Some(text);
        self.signature_text_pending = signature;
        self.home_notice = Some(if self.english {
            "Click on the page to place the text (Esc to cancel)".into()
        } else {
            "Haz clic en la página para colocar el texto (Esc para cancelar)".into()
        });
    }

    fn send_watermark(&mut self, settings: watermark_dialog::Settings) {
        if !self.content_edit_ready() {
            return;
        }
        self.send_marks(
            |id, path, cancel| Request::AddWatermark {
                id,
                path,
                pages: settings.pages,
                placement: settings.placement,
                content: settings.content,
                cancel,
            },
            PendingEdit::Watermark,
            "Marca de agua",
            "Watermark",
        );
        if self
            .pending_edit
            .as_ref()
            .is_some_and(|(_, edit)| matches!(edit, PendingEdit::Watermark))
        {
            self.watermark_progress = Some((0, 0));
        }
    }

    fn start_ocr(&mut self, pages: Vec<u32>, language: &str) {
        if !self.command_available(380) {
            return;
        }
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        if OCR_CANCEL.with(|slot| slot.borrow().is_some()) {
            self.home_notice = Some(if self.english {
                "OCR is already running".into()
            } else {
                "El OCR ya está en curso".into()
            });
            return;
        }
        let cancel = Cancellation::default();
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::RunOcr {
                id: ticket,
                path,
                pages,
                language: language.to_string(),
                cancel: cancel.clone(),
            })
            .is_ok()
        });
        if sent {
            OCR_CANCEL.with(|slot| *slot.borrow_mut() = Some(cancel));
            OCR_RUNNING.with(|slot| *slot.borrow_mut() = true);
            OCR_PROGRESS.with(|slot| *slot.borrow_mut() = None);
            OCR_ERROR.with(|slot| *slot.borrow_mut() = None);
            self.home_notice = Some(if self.english {
                "Running local OCR… (OCR menu: cancel)".into()
            } else {
                "Ejecutando OCR local… (menú OCR: cancelar)".into()
            });
        } else {
            self.home_notice = Some(if self.english {
                "OCR is unavailable".into()
            } else {
                "El OCR no está disponible".into()
            });
        }
    }

    fn cancel_ocr(&mut self) {
        let cancelled = OCR_CANCEL.with(|slot| slot.borrow_mut().take());
        if let Some(cancel) = cancelled {
            cancel.cancel();
            self.home_notice = Some(if self.english {
                "Cancelling OCR…".into()
            } else {
                "Cancelando OCR…".into()
            });
        }
    }

    fn apply_ocr_layer_now(&mut self) {
        if self.showing_home() || self.tabs.active.is_none() || !self.content_edit_ready() {
            return;
        }
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let pages = OCR_PAGES.with(|slot| slot.borrow().clone());
        if pages.is_empty() {
            self.home_notice = Some(if self.english {
                "Run OCR first, then create the searchable PDF".into()
            } else {
                "Ejecute OCR primero y luego cree el PDF buscable".into()
            });
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let cancel = Cancellation::default();
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::ApplyOcrLayer {
                id: ticket,
                path,
                pages,
                cancel: cancel.clone(),
            })
            .is_ok()
        });
        if sent {
            OCR_CANCEL.with(|slot| *slot.borrow_mut() = Some(cancel));
            OCR_RUNNING.with(|slot| *slot.borrow_mut() = true);
            OCR_LAYER.with(|slot| *slot.borrow_mut() = None);
            self.home_notice = Some(if self.english {
                "Adding invisible OCR text layer…".into()
            } else {
                "Añadiendo capa de texto OCR invisible…".into()
            });
        }
    }

    fn export_ocr_to(&mut self, destination: PathBuf) {
        let text = OCR_PAGES.with(|pages| ocr_full_text(&pages.borrow()));
        if text.trim().is_empty() {
            self.home_notice = Some(if self.english {
                "There is no OCR text to export".into()
            } else {
                "No hay texto OCR para exportar".into()
            });
            return;
        }
        let result = std::fs::write(&destination, text.as_bytes());
        self.home_notice = Some(match result {
            Ok(()) => {
                if self.english {
                    format!("OCR text saved: {}", destination.display())
                } else {
                    format!("Texto OCR guardado: {}", destination.display())
                }
            }
            Err(error) => {
                if self.english {
                    format!("Could not save OCR text: {error}")
                } else {
                    format!("No se pudo guardar el texto OCR: {error}")
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn send_numbering(&mut self, format: NumberFormat) {
        if !self.content_edit_ready() {
            return;
        }
        let Some(frame) = &self.frame else {
            return;
        };
        let pages: Vec<u32> = (0..frame.count).collect();
        let position = self
            .numbering_position
            .unwrap_or(MarkPosition::BottomCenter);
        let spanish = !self.english;
        self.send_marks(
            |id, path, cancel| Request::AddNumbering {
                id,
                path,
                pages,
                format,
                start: 1,
                position,
                size: 12.0,
                font: rspdf::engine::TextFont::Helvetica,
                color: AnnotationColor {
                    red: 20,
                    green: 20,
                    blue: 20,
                    alpha: 255,
                },
                spanish,
                cancel,
            },
            PendingEdit::Numbering,
            "Page numbers",
            "Números de página",
        );
    }

    fn send_page_furniture(&mut self, settings: header_dialog::Settings) {
        if !self.content_edit_ready() || settings.pages.is_empty() || settings.entries.is_empty() {
            return;
        }
        self.send_marks(
            |id, path, cancel| Request::AddPageFurniture {
                id,
                path,
                pages: settings.pages,
                entries: settings.entries,
                font: settings.font,
                size: settings.size,
                color: settings.color,
                margin: settings.margin,
                start: settings.start,
                relative: settings.relative,
                cancel,
            },
            PendingEdit::HeaderFooter,
            "Headers, footers and numbering",
            "Encabezados, pies y numeración",
        );
    }

    fn list_form_fields(&mut self) {
        if !self.content_edit_ready() {
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::ListFormFields {
                id: ticket,
                path,
                page,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        self.home_notice = Some(if sent {
            if self.english {
                "Reading form fields…".into()
            } else {
                "Leyendo campos de formulario…".into()
            }
        } else if self.english {
            "Edit is unavailable".into()
        } else {
            "La edición no está disponible".into()
        });
    }

    fn form_fields_current(&self) -> bool {
        let Some(document) = self.tabs.active else {
            return false;
        };
        self.form_fill && self.form_owner == Some((document, self.generation, self.view.page))
    }

    fn request_form_fields(&mut self) {
        self.form_fields.clear();
        self.form_hover = None;
        self.form_focus = None;
        self.form_ticket = None;
        self.form_owner = None;
        if !self.form_fill
            || self.showing_home()
            || self.frame.is_none()
            || !self.native
            || !self.capabilities.edit
            || self.pending_edit.is_some()
        {
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::ListFormFields {
                id: ticket,
                path,
                page,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.form_ticket = Some(ticket);
            self.form_owner = Some((ticket.document, ticket.generation, page));
        }
    }

    fn form_field_at(&self, x: i32, y: i32, r: [i32; 4], dpi: i32) -> Option<u32> {
        if !self.form_fields_current() {
            return None;
        }
        let page = self.page_rect(r, dpi)?;
        self.form_fields
            .iter()
            .rev()
            .find(|field| {
                let rect = form_screen_rect(field.rect, page);
                x >= rect[0] && x < rect[2] && y >= rect[1] && y < rect[3]
            })
            .map(|field| field.index)
    }

    fn form_field(&self, index: u32) -> Option<&rspdf::engine::FormField> {
        self.form_fields.iter().find(|field| field.index == index)
    }

    fn update_form_hover(&mut self, x: i32, y: i32, r: [i32; 4], dpi: i32) -> Option<[i32; 4]> {
        if !self.form_fields_current() {
            return None;
        }
        let next = self.form_field_at(x, y, r, dpi);
        if next == self.form_hover {
            return None;
        }
        let page = self.page_rect(r, dpi)?;
        let mut dirty: Option<[i32; 4]> = None;
        for index in [self.form_hover, next].into_iter().flatten() {
            if let Some(field) = self.form_field(index) {
                let mut rect = form_screen_rect(field.rect, page);
                rect[0] -= 4;
                rect[1] -= 4;
                rect[2] += 4;
                rect[3] += 4;
                dirty = Some(match dirty {
                    None => rect,
                    Some(old) => [
                        old[0].min(rect[0]),
                        old[1].min(rect[1]),
                        old[2].max(rect[2]),
                        old[3].max(rect[3]),
                    ],
                });
            }
        }
        self.form_hover = next;
        dirty
    }

    fn cycle_form_focus(&mut self, reverse: bool, r: [i32; 4], dpi: i32) {
        if !self.form_fields_current() || self.form_fields.is_empty() {
            return;
        }
        let count = self.form_fields.len();
        let current = self.form_focus.and_then(|index| {
            self.form_fields
                .iter()
                .position(|field| field.index == index)
        });
        let next = match (current, reverse) {
            (Some(index), false) => (index + 1) % count,
            (Some(index), true) => (index + count - 1) % count,
            (None, false) => 0,
            (None, true) => count - 1,
        };
        let index = self.form_fields[next].index;
        self.form_focus = Some(index);
        // Scroll the focused field into the canvas when needed.
        let page = self.page_rect(r, dpi);
        if let (Some(page), Some(field)) = (page, self.form_field(index)) {
            let layout = self.layout(r, dpi);
            let [x0, y0, x1, y1] = layout.canvas;
            let rect = form_screen_rect(field.rect, page);
            if rect[1] < y0 + 8 {
                self.view.offset = (self.view.offset - (y0 + 8 - rect[1])).max(0);
            } else if rect[3] > y1 - 8 {
                self.view.offset += rect[3] - (y1 - 8);
            }
            if rect[0] < x0 + 8 {
                self.view.left = (self.view.left - (x0 + 8 - rect[0])).max(0);
            } else if rect[2] > x1 - 8 {
                self.view.left += rect[2] - (x1 - 8);
            }
        }
    }

    fn focused_form_action(&mut self, r: [i32; 4], dpi: i32) -> FormClick {
        let Some(index) = self.form_focus else {
            return FormClick::None;
        };
        self.form_action_for(index, None, r, dpi)
    }

    fn form_action_for(
        &mut self,
        index: u32,
        point: Option<(i32, i32)>,
        r: [i32; 4],
        dpi: i32,
    ) -> FormClick {
        if !self.form_fields_current() {
            return FormClick::None;
        }
        let Some(field) = self.form_field(index).cloned() else {
            return FormClick::Handled;
        };
        self.form_focus = Some(index);
        if field.read_only {
            self.home_notice = Some(if self.english {
                format!("Field \"{}\" is read-only", field.name)
            } else {
                format!("El campo \"{}\" es de solo lectura", field.name)
            });
            return FormClick::Handled;
        }
        match field.kind {
            rspdf::engine::FormFieldKind::Text => FormClick::Edit {
                field: field.index,
                name: field.name,
                value: field.value,
            },
            rspdf::engine::FormFieldKind::Checkbox | rspdf::engine::FormFieldKind::Radio => {
                FormClick::Toggle(index)
            }
            rspdf::engine::FormFieldKind::Combo | rspdf::engine::FormFieldKind::List => {
                if field.options.is_empty() {
                    self.home_notice = Some(if self.english {
                        "This field has no options".into()
                    } else {
                        "Este campo no tiene opciones".into()
                    });
                    return FormClick::Handled;
                }
                let at = if let Some(at) = point {
                    [at.0, at.1]
                } else {
                    let page = self.page_rect(r, dpi).unwrap_or([0, 0, 1, 1]);
                    let rect = form_screen_rect(field.rect, page);
                    [rect[0], rect[3] + 2]
                };
                FormClick::Options { field: index, at }
            }
            rspdf::engine::FormFieldKind::Other => FormClick::Handled,
        }
    }

    fn form_click_action(&mut self, x: i32, y: i32, r: [i32; 4], dpi: i32) -> FormClick {
        if !self.form_fields_current() {
            return FormClick::None;
        }
        if self.page_point(x, y, r, dpi).is_none() {
            return FormClick::None;
        }
        let Some(index) = self.form_field_at(x, y, r, dpi) else {
            let changed = self.form_focus.take().is_some();
            return if changed {
                FormClick::Handled
            } else {
                FormClick::None
            };
        };
        self.form_action_for(index, Some((x, y)), r, dpi)
    }

    fn set_form_text(&mut self, field: u32, text: String) {
        let clean: String = text.chars().filter(|ch| *ch != '\0').take(1024).collect();
        if !self.content_edit_ready() {
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::SetFormText {
                id: ticket,
                path,
                page,
                field,
                text: clean,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_edit = Some((ticket, PendingEdit::FormText));
            self.home_notice = Some(if self.english {
                "Updating form field…".into()
            } else {
                "Actualizando campo de formulario…".into()
            });
        }
    }

    fn toggle_form_field(&mut self, field: u32) {
        if !self.content_edit_ready() {
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::ToggleFormField {
                id: ticket,
                path,
                page,
                field,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_edit = Some((ticket, PendingEdit::FormText));
            self.home_notice = Some(if self.english {
                "Updating form field…".into()
            } else {
                "Actualizando campo de formulario…".into()
            });
        }
    }

    fn select_form_option(&mut self, field: u32, option: u32) {
        if !self.content_edit_ready() {
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::SelectFormOption {
                id: ticket,
                path,
                page,
                field,
                option,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_edit = Some((ticket, PendingEdit::FormText));
            self.home_notice = Some(if self.english {
                "Updating form option…".into()
            } else {
                "Actualizando opción de formulario…".into()
            });
        }
    }

    fn send_marks(
        &mut self,
        build: impl FnOnce(Ticket, PathBuf, Cancellation) -> Request,
        pending: PendingEdit,
        es: &str,
        en: &str,
    ) {
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let cancel = Cancellation::default();
        let sent = self
            .jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send(build(ticket, path, cancel.clone())).is_ok());
        if sent {
            if matches!(pending, PendingEdit::Watermark) {
                self.watermark_cancel = Some(cancel);
            }
            self.pending_edit = Some((ticket, pending));
            self.home_notice = Some(if self.english {
                format!("Adding {en}…")
            } else {
                format!("Añadiendo {es}…")
            });
        } else {
            self.home_notice = Some(if self.english {
                "Edit is unavailable".into()
            } else {
                "La edición no está disponible".into()
            });
        }
    }

    fn image_normalized_size(&self) -> (f64, f64) {
        let Some(image) = &self.image_insert else {
            return (0.0, 0.0);
        };
        let page_aspect = self
            .frame
            .as_ref()
            .map(|frame| frame.width as f64 / f64::from(frame.height.max(1)))
            .unwrap_or(1.0);
        let image_ratio = f64::from(image.pixel_h) / f64::from(image.pixel_w.max(1));
        let fraction = if (0.05..=0.9).contains(&self.insert_image_scale) {
            self.insert_image_scale
        } else {
            0.3
        };
        let mut width = fraction;
        let mut height = width * page_aspect * image_ratio;
        if height > 0.7 {
            let scale = 0.7 / height;
            width *= scale;
            height = 0.7;
        }
        if width > 0.8 {
            let scale = 0.8 / width;
            width = 0.8;
            height *= scale;
        }
        (width, height)
    }

    fn image_placement(&self, (nx, ny): (f64, f64)) -> TextRect {
        let (width, height) = self.image_normalized_size();
        let left = nx.clamp(0.0, 1.0 - width);
        let top = ny.clamp(0.0, 1.0 - height);
        TextRect {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    fn accept_insert_image(&mut self, data: Vec<u8>, pixel_w: u32, pixel_h: u32) {
        if !self.content_edit_ready() {
            return;
        }
        let Some(preview) = chrome::PreviewBitmap::from_image(&data, pixel_w, pixel_h) else {
            self.home_notice = Some(if self.english {
                "Could not decode image preview".into()
            } else {
                "No se pudo decodificar la vista previa de la imagen".into()
            });
            return;
        };
        self.workspace_mode = WorkspaceMode::Edit;
        self.edit_select = false;
        self.annotation_tool = None;
        self.shape_start = None;
        self.shape_current = None;
        self.shape_points.clear();
        self.text_insert = None;
        self.insert_cursor = None;
        self.image_insert = Some(ImageInsert {
            preview: std::rc::Rc::new(preview),
            data,
            pixel_w,
            pixel_h,
        });
        self.home_notice = Some(if self.english {
            "Click on the page to place the image (Esc to cancel)".into()
        } else {
            "Haz clic en la página para colocar la imagen (Esc para cancelar)".into()
        });
    }

    fn place_image(&mut self, px: i32, py: i32, r: [i32; 4], dpi: i32) {
        let Some(image) = self.image_insert.clone() else {
            return;
        };
        let Some((nx, ny)) = self.page_point(px, py, r, dpi) else {
            self.home_notice = Some(if self.english {
                "Click inside the page to place the image".into()
            } else {
                "Haz clic dentro de la página para colocar la imagen".into()
            });
            return;
        };
        if !self.content_edit_ready() {
            self.image_insert = None;
            self.insert_cursor = None;
            return;
        }
        let bounds = self.image_placement((nx, ny));
        let (x, y) = (bounds.left, bounds.top);
        let (width, height) = (bounds.right - x, bounds.bottom - y);
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::InsertImage {
                id: ticket,
                path,
                page,
                data: image.data.clone(),
                x,
                y,
                width,
                height,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.image_insert = None;
            self.insert_cursor = None;
            self.pending_edit = Some((ticket, PendingEdit::InsertImage(image)));
            self.home_notice = Some(if self.english {
                "Inserting image…".into()
            } else {
                "Insertando imagen…".into()
            });
        }
    }

    fn signature_placement(&self, text: &str, (x, y): (f64, f64)) -> Option<(f32, (f64, f64))> {
        let (page, geometry) = self.raster_geometry?;
        if page != self.view.page
            || !text
                .chars()
                .all(|ch| matches!(ch, ' '..='~' | '\u{00a0}'..='\u{00ff}'))
        {
            return None;
        }
        let (width, height) = (geometry.width_points, geometry.height_points);
        // Conservative bounds for the PDF Base 14 fonts, including glyph
        // overhangs and descenders. The Windows preview metrics aren't used
        // as exact PDF metrics.
        let advance = match self.insert_text_font {
            rspdf::engine::TextFont::Courier => 0.6,
            _ => 1.1,
        };
        let run = text.chars().count() as f64 * advance;
        let size = f64::from(self.insert_text_size())
            .min(width * 0.96 / (run + 0.5))
            .min(height * 0.96 / 1.6);
        if !size.is_finite() || size < 4.0 {
            return None;
        }
        let x = x.clamp(0.25 * size / width, 1.0 - (run + 0.25) * size / width);
        let y = y.clamp(1.2 * size / height, 1.0 - 0.4 * size / height);
        Some((size as f32, (x, y)))
    }

    fn place_text(&mut self, px: i32, py: i32, r: [i32; 4], dpi: i32) {
        let Some(text) = self.text_insert.clone() else {
            return;
        };
        let point = self.page_point(px, py, r, dpi);
        let (nx, ny) = match point {
            Some(point) => point,
            None => {
                self.home_notice = Some(if self.english {
                    "Click inside the page to place the text".into()
                } else {
                    "Haz clic dentro de la página para colocar el texto".into()
                });
                return;
            }
        };
        if !self.content_edit_ready() {
            self.text_insert = None;
            self.insert_cursor = None;
            return;
        }
        let (size, (nx, ny)) = if self.signature_text_pending {
            if let Some(placement) = self.signature_placement(&text, (nx, ny)) {
                placement
            } else {
                let color = self.insert_text_color();
                let colorref = u32::from(color.red)
                    | (u32::from(color.green) << 8)
                    | (u32::from(color.blue) << 16);
                let image = chrome::signature_text_pixels(
                    &text,
                    colorref,
                    self.insert_text_font,
                    self.insert_text_size().round() as i32,
                )
                .ok_or_else(|| {
                    if self.english {
                        "Could not render the complete signature".to_string()
                    } else {
                        "No se pudo renderizar la firma completa".to_string()
                    }
                })
                .and_then(|(pixels, width, height)| signature_png(width, height, &pixels));
                match image {
                    Ok((data, width, height)) => {
                        self.accept_insert_image(data, width, height);
                        self.place_image(px, py, r, dpi);
                    }
                    Err(reason) => self.home_notice = Some(reason),
                }
                return;
            }
        } else {
            (self.insert_text_size(), (nx, ny))
        };
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let color = self.insert_text_color();
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::InsertText {
                id: ticket,
                path,
                page,
                text: text.clone(),
                x: nx.clamp(0.0, 1.0),
                y: ny.clamp(0.0, 1.0),
                size,
                font: self.insert_text_font,
                color,
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.text_insert = None;
            self.insert_cursor = None;
            self.pending_edit = Some((ticket, PendingEdit::InsertText(text)));
            self.home_notice = Some(if self.english {
                "Inserting text…".into()
            } else {
                "Insertando texto…".into()
            });
        }
    }

    fn stroke_width(&self) -> f32 {
        if self.annotation_width > 0.0 {
            self.annotation_width
        } else {
            3.0
        }
    }

    fn activate_tool(&mut self, kind: AnnotationKind, es: &str, en: &str) {
        if !self.annotation_ready(false) {
            return;
        }
        self.selected_annotation = None;
        self.annotation_drag = None;
        self.annotation_tool = Some(kind);
        self.shape_start = None;
        self.shape_current = None;
        self.shape_points.clear();
        self.home_notice = Some(if self.english {
            format!("{en}: drag on the page (Esc to cancel)")
        } else {
            format!("{es}: arrastra sobre la página (Esc para cancelar)")
        });
    }

    fn begin_shape(&mut self, px: i32, py: i32, r: [i32; 4], dpi: i32) -> bool {
        let Some(tool) = self.annotation_tool else {
            return false;
        };
        if !self.annotation_ready(false) {
            self.annotation_tool = None;
            return false;
        }
        let Some((nx, ny)) = self.page_point(px, py, r, dpi) else {
            return false;
        };
        self.shape_start = Some((nx, ny));
        self.shape_current = Some((nx, ny));
        self.shape_points.clear();
        if tool == AnnotationKind::Ink {
            self.shape_points.push((nx, ny));
        }
        true
    }

    fn update_shape(&mut self, px: i32, py: i32, r: [i32; 4], dpi: i32) {
        if self.shape_start.is_none() {
            return;
        }
        let Some(point) = self.page_point(px, py, r, dpi) else {
            return;
        };
        self.shape_current = Some(point);
        if self.annotation_tool == Some(AnnotationKind::Ink) {
            let last = self.shape_points.last().copied();
            let far = last.is_none_or(|(x, y)| (point.0 - x).hypot(point.1 - y) >= 0.0025);
            if far && self.shape_points.len() < MAX_STROKE_POINTS {
                self.shape_points.push(point);
            }
        }
    }

    fn stroke_paths(
        &self,
        kind: AnnotationKind,
        start: (f64, f64),
        end: (f64, f64),
    ) -> Option<Vec<Vec<(f64, f64)>>> {
        let (w, h) = self
            .frame
            .as_ref()
            .map(|f| (f.width as f64, f.height as f64))?;
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let dx = (end.0 - start.0) * w;
        let dy = (end.1 - start.1) * h;
        let length = dx.hypot(dy);
        if length < 4.0 {
            return None;
        }
        if kind == AnnotationKind::Line {
            return Some(vec![vec![start, end]]);
        }
        let head = (length * 0.28).min(w.min(h) * 0.05).max(8.0);
        let ux = dx / length;
        let uy = dy / length;
        let back_x = end.0 - ux * head / w;
        let back_y = end.1 - uy * head / h;
        let spread = head * 0.45;
        let wing1 = (back_x - uy * spread / w, back_y + ux * spread / h);
        let wing2 = (back_x + uy * spread / w, back_y - ux * spread / h);
        let clamp = |p: (f64, f64)| (p.0.clamp(0.0, 1.0), p.1.clamp(0.0, 1.0));
        Some(vec![
            vec![start, end],
            vec![clamp(wing1), end],
            vec![clamp(wing2), end],
        ])
    }

    fn send_stroke(&mut self, kind: AnnotationKind, stroke: AnnotationStroke) {
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let color = self.annotation_color.unwrap_or(AnnotationColor::YELLOW);
        let page = self.view.page;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::AddAnnotation {
                id: ticket,
                path,
                page,
                kind,
                color,
                rects: Vec::new(),
                contents: None,
                stroke: Some(stroke),
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_edit = Some((ticket, PendingEdit::Annotation(kind)));
            self.home_notice = Some(match kind {
                AnnotationKind::Line => {
                    if self.english {
                        "Adding line…".into()
                    } else {
                        "Añadiendo línea…".into()
                    }
                }
                AnnotationKind::Arrow => {
                    if self.english {
                        "Adding arrow…".into()
                    } else {
                        "Añadiendo flecha…".into()
                    }
                }
                _ => {
                    if self.english {
                        "Adding ink stroke…".into()
                    } else {
                        "Añadiendo trazo libre…".into()
                    }
                }
            });
        }
    }

    fn finish_shape(&mut self) {
        let kind = match self.annotation_tool.take() {
            Some(kind) => kind,
            None => {
                self.shape_start = None;
                self.shape_current = None;
                self.shape_points.clear();
                return;
            }
        };
        let start = self.shape_start.take();
        let end = self.shape_current.take();
        if kind == AnnotationKind::Ink {
            let points = std::mem::take(&mut self.shape_points);
            if points.len() < 2 {
                self.home_notice = Some(if self.english {
                    "Drag on the page to draw a freehand stroke".into()
                } else {
                    "Arrastra sobre la página para dibujar un trazo libre".into()
                });
                return;
            }
            self.send_stroke(
                kind,
                AnnotationStroke {
                    width: self.stroke_width(),
                    paths: vec![points],
                },
            );
            return;
        }
        let (Some(start), Some(end)) = (start, end) else {
            self.shape_points.clear();
            return;
        };
        if matches!(kind, AnnotationKind::Line | AnnotationKind::Arrow) {
            let Some(paths) = self.stroke_paths(kind, start, end) else {
                self.home_notice = Some(if self.english {
                    "Drag on the page to draw the stroke".into()
                } else {
                    "Arrastra sobre la página para dibujar el trazo".into()
                });
                return;
            };
            self.send_stroke(
                kind,
                AnnotationStroke {
                    width: self.stroke_width(),
                    paths,
                },
            );
            return;
        }
        let rect = TextRect {
            left: start.0.min(end.0),
            top: start.1.min(end.1),
            right: start.0.max(end.0),
            bottom: start.1.max(end.1),
        };
        if !rect.is_valid() || rect.right - rect.left < 0.01 || rect.bottom - rect.top < 0.01 {
            self.home_notice = Some(if self.english {
                "Drag on the page to draw the shape".into()
            } else {
                "Arrastra sobre la página para dibujar la forma".into()
            });
            return;
        }
        let Some(ticket) = self.next_text_ticket() else {
            return;
        };
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let color = self.annotation_color.unwrap_or(AnnotationColor::YELLOW);
        let page = self.view.page;
        let width = self.stroke_width();
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::AddAnnotation {
                id: ticket,
                path,
                page,
                kind,
                color,
                rects: vec![rect],
                contents: None,
                stroke: Some(AnnotationStroke {
                    width,
                    paths: Vec::new(),
                }),
                cancel: Cancellation::default(),
            })
            .is_ok()
        });
        if sent {
            self.pending_edit = Some((ticket, PendingEdit::Annotation(kind)));
            self.home_notice = Some(if self.english {
                "Adding shape…".into()
            } else {
                "Añadiendo forma…".into()
            });
        }
    }

    fn begin_selection(&mut self, px: i32, py: i32, r: [i32; 4], dpi: i32) -> bool {
        if !self.capabilities.text || !self.capabilities.copy || self.showing_home() {
            return false;
        }
        let Some((nx, ny)) = self.page_point(px, py, r, dpi) else {
            self.selection = None;
            return false;
        };
        let Some(text) = self.page_text.as_ref() else {
            return false;
        };
        if self
            .frame
            .as_ref()
            .is_none_or(|frame| frame.page != text.page)
        {
            return false;
        }
        let Some(hit) = text.char_at(nx, ny, 0.008) else {
            self.selection = None;
            return false;
        };
        self.selecting = true;
        self.select_anchor = Some(hit);
        self.selection = selection_range(hit, hit, text.char_count());
        true
    }

    fn update_selection(&mut self, px: i32, py: i32, r: [i32; 4], dpi: i32) {
        if !self.selecting {
            return;
        }
        let Some(anchor) = self.select_anchor else {
            return;
        };
        let Some([x, y, w, h]) = self.page_rect(r, dpi) else {
            return;
        };
        if w <= 0 || h <= 0 {
            return;
        }
        let nx = (f64::from(px - x) / f64::from(w)).clamp(0.0, 1.0);
        let ny = (f64::from(py - y) / f64::from(h)).clamp(0.0, 1.0);
        let Some(text) = self.page_text.as_ref() else {
            return;
        };
        let Some(focus) = text
            .char_at(nx, ny, 0.008)
            .or_else(|| text.nearest_char(nx, ny))
        else {
            return;
        };
        self.selection = selection_range(anchor, focus, text.char_count());
    }

    fn select_word_at(&mut self, px: i32, py: i32, r: [i32; 4], dpi: i32) {
        if !self.capabilities.text || !self.capabilities.copy || self.showing_home() {
            return;
        }
        let Some((nx, ny)) = self.page_point(px, py, r, dpi) else {
            return;
        };
        let Some(text) = self.page_text.as_ref() else {
            return;
        };
        let hit = text
            .char_at(nx, ny, 0.008)
            .or_else(|| text.nearest_char(nx, ny));
        if let Some(hit) = hit
            && let Some((start, end)) = word_at(text, hit)
        {
            self.selection = Some((start, end));
            self.selecting = false;
            self.select_anchor = None;
        }
    }

    fn export_text(&mut self, output: PathBuf, page: Option<u32>) {
        if !self.capabilities.text || !self.capabilities.copy {
            self.home_notice = Some(if !self.capabilities.text {
                if self.english {
                    "Text export is unavailable for this PDF".into()
                } else {
                    "La exportación de texto no está disponible para este PDF".into()
                }
            } else if self.english {
                "PDF restricts text copy".into()
            } else {
                "El PDF restringe la copia de texto".into()
            });
            return;
        }
        let total = {
            let Some(frame) = &self.frame else {
                return;
            };
            if page.is_some_and(|page| page >= frame.count) {
                self.home_notice = Some(if self.english {
                    "Invalid page for export".into()
                } else {
                    "Página no válida para exportar".into()
                });
                return;
            }
            if page.is_some() { 1 } else { frame.count }
        };
        if let Some(cancel) = self.export_cancel.take() {
            cancel.cancel();
        }
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let Some(id) = self.next_text_ticket() else {
            return;
        };
        let cancel = Cancellation::default();
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::Export {
                id,
                path,
                output,
                overwrite: true,
                page,
                cancel: cancel.clone(),
            })
            .is_ok()
        });
        if sent {
            self.export_ticket = Some(id);
            self.export_cancel = Some(cancel);
            self.export_progress = Some((0, total));
            self.export_images = false;
            self.home_notice = Some(if self.english {
                "Exporting text…".into()
            } else {
                "Exportando texto…".into()
            });
        } else {
            self.home_notice = Some(if self.english {
                "Export is unavailable".into()
            } else {
                "La exportación no está disponible".into()
            });
        }
    }

    fn start_unified_image_export(
        &mut self,
        output: PathBuf,
        pages: Vec<u32>,
        format: ImageFormat,
        dpi: u32,
        quality: u8,
        overwrite: bool,
    ) -> Result<Ticket, String> {
        if !self.command_available(390) {
            return Err(if self.english {
                "Image export is unavailable".into()
            } else {
                "La exportación de imágenes no está disponible".into()
            });
        }
        let count = self.frame.as_ref().map_or(0, |frame| frame.count);
        if pages.is_empty() || pages.len() > 10_000 || pages.iter().any(|page| *page >= count) {
            return Err(if self.english {
                "Invalid page range for export".into()
            } else {
                "Rango de páginas no válido para exportar".into()
            });
        }
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return Err(if self.english {
                "Open a document before exporting images".into()
            } else {
                "Abre un documento antes de exportar imágenes".into()
            });
        };
        let Some(id) = self.next_text_ticket() else {
            return Err(if self.english {
                "Export is unavailable".into()
            } else {
                "La exportación no está disponible".into()
            });
        };
        let cancel = Cancellation::default();
        let total = pages.len() as u32;
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::ExportImages {
                id,
                path,
                output,
                pages,
                dpi,
                format,
                quality,
                batch: false,
                overwrite,
                cancel: cancel.clone(),
            })
            .is_ok()
        });
        if !sent {
            return Err(if self.english {
                "Export is unavailable".into()
            } else {
                "La exportación no está disponible".into()
            });
        }
        self.export_ticket = Some(id);
        self.export_cancel = Some(cancel);
        self.export_progress = Some((0, total));
        self.export_images = true;
        self.home_notice = Some(if self.english {
            format!("Exporting images at {dpi} DPI…")
        } else {
            format!("Exportando imágenes a {dpi} DPI…")
        });
        Ok(id)
    }

    fn effective_image_dpi(&self) -> u32 {
        if self.image_export_dpi == 0 {
            150
        } else {
            self.image_export_dpi
        }
    }

    fn start_image_export(
        &mut self,
        output: PathBuf,
        pages: Vec<u32>,
        format: ImageFormat,
        quality: u8,
    ) {
        if !self.command_available(300) {
            return;
        }
        let Some(frame) = &self.frame else {
            self.home_notice = Some(if self.english {
                "Open a document before exporting images".into()
            } else {
                "Abre un documento antes de exportar imágenes".into()
            });
            return;
        };
        if pages.is_empty() || pages.iter().any(|page| *page >= frame.count) {
            self.home_notice = Some(if self.english {
                "Invalid page range for export".into()
            } else {
                "Rango de páginas no válido para exportar".into()
            });
            return;
        }
        let total = pages.len() as u32;
        if let Some(cancel) = self.export_cancel.take() {
            cancel.cancel();
        }
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let Some(id) = self.next_text_ticket() else {
            return;
        };
        let cancel = Cancellation::default();
        let dpi = self.effective_image_dpi();
        let sent = self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send(Request::ExportImages {
                id,
                path,
                output,
                pages,
                dpi,
                format,
                quality,
                overwrite: true,
                batch: false,
                cancel: cancel.clone(),
            })
            .is_ok()
        });
        if sent {
            self.export_ticket = Some(id);
            self.export_cancel = Some(cancel);
            self.export_progress = Some((0, total));
            self.export_images = true;
            self.home_notice = Some(if self.english {
                format!("Exporting images at {dpi} DPI…")
            } else {
                format!("Exportando imágenes a {dpi} DPI…")
            });
        } else {
            self.home_notice = Some(if self.english {
                "Export is unavailable".into()
            } else {
                "La exportación no está disponible".into()
            });
        }
    }

    fn send_io(&self, request: io_worker::Request) -> bool {
        self.io_jobs
            .as_ref()
            .is_some_and(|jobs| jobs.try_send(request).is_ok())
    }

    fn next_request(&mut self) -> u64 {
        self.next_io_request = self.next_io_request.wrapping_add(1);
        self.next_io_request
    }

    fn cancel_pending_checks(&mut self) {
        let had_pending = self.pending_recent.take().is_some() | self.pending_drop.take().is_some();
        if had_pending && self.home_notice.as_deref() == Some(opening_label(self.english)) {
            self.home_notice = None;
        }
    }

    fn remember_pending(list: &mut Vec<(PathBuf, u32, i32)>, path: PathBuf, page: u32, zoom: i32) {
        if let Some(entry) = list
            .iter_mut()
            .find(|(seen, _, _)| same_document(seen, &path))
        {
            *entry = (path, page, zoom);
        } else {
            if list.len() >= PENDING_HISTORY_LIMIT {
                list.remove(0);
            }
            list.push((path, page, zoom));
        }
    }

    fn forget_pending(&mut self, path: Option<&std::path::Path>) {
        let keep = |pending: &(PathBuf, u32, i32)| {
            path.is_none_or(|removed| !same_document(&pending.0, removed))
        };
        self.pending_opens.retain(&keep);
        self.pending_progress.retain(&keep);
    }

    /// Retries queued history writes without blocking the UI thread.
    fn retry_history(&mut self) {
        while let Some((path, page, zoom)) = self.pending_opens.first().cloned() {
            let Some(jobs) = self.io_jobs.as_ref() else {
                self.pending_opens.clear();
                self.pending_progress.clear();
                return;
            };
            match jobs.try_send(io_worker::Request::RecordOpen { path, page, zoom }) {
                Ok(()) => {
                    self.pending_opens.remove(0);
                }
                Err(mpsc::TrySendError::Full(_)) => break,
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    self.pending_opens.clear();
                    self.pending_progress.clear();
                    return;
                }
            }
        }
        if self.progress_in_flight {
            return;
        }
        let Some((path, page, zoom)) = self.pending_progress.first().cloned() else {
            return;
        };
        let Some(jobs) = self.io_jobs.as_ref() else {
            self.pending_progress.clear();
            return;
        };
        match jobs.try_send(io_worker::Request::UpdateProgress { path, page, zoom }) {
            Ok(()) => {
                self.pending_progress.remove(0);
                self.progress_in_flight = true;
            }
            Err(mpsc::TrySendError::Full(_)) => {}
            Err(mpsc::TrySendError::Disconnected(_)) => self.pending_progress.clear(),
        }
    }

    fn record_progress(&mut self) {
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        if !self.history.enabled() {
            return;
        }
        let page = if self.pending {
            self.requested_page
        } else {
            self.view.page
        };
        Self::remember_pending(&mut self.pending_progress, path, page, self.view.zoom);
        self.retry_history();
    }

    fn record_open(&mut self) {
        let Some(path) = self.tabs.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        if !self.history.enabled() {
            return;
        }
        let page = if self.pending {
            self.requested_page
        } else {
            self.view.page
        };
        Self::remember_pending(&mut self.pending_opens, path, page, self.view.zoom);
        self.retry_history();
    }

    /// Sends the latest pending progress update immediately before shutdown.
    fn flush_final_progress(&mut self) {
        for (path, page, zoom) in std::mem::take(&mut self.pending_progress) {
            let Some(jobs) = self.io_jobs.as_ref() else {
                break;
            };
            if !matches!(
                jobs.try_send(io_worker::Request::UpdateProgress { path, page, zoom }),
                Ok(())
            ) {
                eprintln!("RSPDF: Could not save history: worker unavailable");
                break;
            }
        }
    }

    fn open(&mut self, path: PathBuf) {
        self.open_document(path, None);
    }

    fn open_document(&mut self, path: PathBuf, restore: Option<(u32, i32)>) {
        self.cancel_pending_checks();
        let path = std::path::absolute(&path).unwrap_or(path);
        let old_count = self.tabs.items.len();
        let id = self.tabs.find_or_insert(path);
        self.tabs_dirty = true;
        if restore.is_some() {
            self.tabs.mark_record(id);
        }
        self.home = false;
        self.home_notice = None;
        let was_active = self.tabs.active == Some(id);
        if !was_active {
            self.record_progress();
            self.tabs.activate(id, &mut self.view);
            if self.tabs.items.len() != old_count {
                self.view.zoom = self.view_preferences.zoom;
            }
            self.reset_renderer();
        }
        if let Some((page, zoom)) = restore {
            self.view.page = page;
            self.view.zoom = history::sanitize_zoom(zoom);
            self.view.offset = 0;
            self.view.left = 0;
            self.view.count = None;
            self.view.error = None;
            self.tabs.mark_record(id);
            self.load(self.view.page);
            return;
        }
        self.tabs.mark_record(id);
        if was_active {
            if self.view.error.is_some() {
                self.load(self.view.page);
            } else if self.frame.is_some() {
                self.record_open();
                self.tabs.take_record(id);
            }
        } else {
            self.load(self.view.page);
        }
    }

    fn open_recent(&mut self, index: usize) {
        let Some(entry) = self.history.entries.get(index).cloned() else {
            return;
        };
        let name = entry.name();
        self.cancel_pending_checks();
        let request = self.next_request();
        self.pending_recent = Some(request);
        if self.send_io(io_worker::Request::CheckRecent { request, entry }) {
            self.home_notice = Some(opening_label(self.english).into());
        } else {
            self.pending_recent = None;
            self.home_notice = Some(access_failed(self.english, &name));
        }
    }

    fn remove_recent(&mut self, index: usize) {
        let Some(path) = self
            .history
            .entries
            .get(index)
            .map(|entry| entry.path.clone())
        else {
            return;
        };
        let request = self.next_request();
        if self.send_io(io_worker::Request::Remove {
            request,
            path: path.clone(),
        }) {
            self.history_pending = self.history_pending.saturating_add(1);
            self.forget_pending(Some(&path));
            self.home_notice = Some(history_updating_label(self.english).into());
        } else {
            self.home_notice = Some(history_save_failed(self.english).into());
        }
    }

    fn clear_history(&mut self) {
        let request = self.next_request();
        if self.send_io(io_worker::Request::Clear { request }) {
            self.history_pending = self.history_pending.saturating_add(1);
            self.forget_pending(None);
            self.home_notice = Some(history_updating_label(self.english).into());
        } else {
            self.home_notice = Some(history_save_failed(self.english).into());
        }
    }

    fn open_dropped(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.cancel_pending_checks();
        let request = self.next_request();
        self.pending_drop = Some(request);
        if !self.send_io(io_worker::Request::CheckDropped {
            request,
            paths,
            english: self.english,
        }) {
            self.pending_drop = None;
            self.home_notice = Some(
                if self.english {
                    "Could not access the file"
                } else {
                    "No se pudo acceder al archivo"
                }
                .into(),
            );
        } else {
            self.home_notice = Some(opening_label(self.english).into());
        }
    }

    fn go_home(&mut self) {
        self.cancel_pending_checks();
        self.tabs_dirty = true;
        self.close_search();
        if self.tabs.active.is_none() {
            self.home = true;
            self.home_notice = None;
            return;
        }
        self.record_progress();
        self.tabs.park(&mut self.view);
        self.reset_renderer();
        self.home = true;
        self.home_notice = None;
    }

    fn activate(&mut self, id: DocId) -> bool {
        self.cancel_pending_checks();
        if self.tabs.active == Some(id) {
            if self.home {
                self.home = false;
                self.home_notice = None;
                self.reset_renderer();
                self.load(self.view.page);
                return true;
            }
            return false;
        }
        self.record_progress();
        if !self.tabs.activate(id, &mut self.view) {
            return false;
        }
        self.tabs_dirty = true;
        self.home = false;
        self.home_notice = None;
        self.reset_renderer();
        if self.view.error.is_none() || self.view.count.is_some() {
            self.load(self.view.page);
        }
        true
    }

    fn reset_renderer(&mut self) {
        self.annotation_presentation = None;
        self.password_prompt = None;
        self.password_open = false;
        let notice = self.home_notice.take();
        self.cancel_tool();
        self.home_notice = notice;
        if let Some(cancel) = OCR_CANCEL.with(|slot| slot.borrow_mut().take()) {
            cancel.cancel();
        }
        OCR_PAGES.with(|slot| slot.borrow_mut().clear());
        if let Ok(mut fields) = FORM_FIELDS.lock() {
            fields.clear();
        }
        self.obsolete();
        self.generation = self.generation.wrapping_add(1);
        self.rail_first = 0;
        self.pending_document_state = None;
        self.invalidate_document_previews();
        self.refresh_comments();
        self.rail_focus = false;
        self.frame = None;
        self.raster_geometry = None;
        self.cancel_search();
        self.cancel_export();
        self.clear_page_text();
        self.capabilities = Capabilities::default();
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(Request::Close);
        }
    }

    fn close_tab(&mut self, id: DocId) {
        self.cancel_pending_checks();
        if self.tabs.active == Some(id) {
            self.record_progress();
        }
        let closed = self.tabs.close(id, &mut self.view);
        self.tab_states.remove(&id);
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(Request::ForgetDocument { document: id });
        }
        if closed {
            self.tabs_dirty = true;
            self.reset_renderer();
            if self.tabs.active.is_none() {
                self.home = true;
                self.workspace_mode = WorkspaceMode::default();
                self.edit_select = false;
                self.home_notice = None;
                self.close_search();
            } else {
                self.home = false;
                if (self.view.error.is_none() || self.view.count.is_some())
                    && self.tabs.active.is_some()
                {
                    self.load(self.view.page);
                }
            }
        }
    }

    fn load(&mut self, page: u32) {
        if self.pending && self.requested_page == page {
            return;
        }
        if self
            .annotation_presentation
            .as_ref()
            .is_some_and(|presentation| presentation.drag.item.page != page)
        {
            self.annotation_presentation = None;
        }
        self.wheel_edge = 0;
        self.obsolete();
        self.annotation_drag = None;
        self.thumbs.retain(|(_, frame)| frame.is_some());
        self.clear_page_text();
        let viewport = if self.window != 0 {
            let mut rect = [0; 4];
            // SAFETY: the reader owns the live HWND and the rectangle is writable.
            (unsafe { GetClientRect(self.window, &mut rect) } != 0)
                .then(|| self.viewport(rect, dpi_of(self.window)))
        } else {
            None
        };
        self.queue_page(page, viewport);
    }

    fn invalidate_document_previews(&mut self) {
        self.cancel_thumbnail();
        self.thumbs.clear();
        self.pending_list = None;
        self.annotations.clear();
        self.annotations_owner = None;
        self.annotation_drag = None;
        self.selected_annotation = None;
    }

    fn rail_pages(&self, layout: &chrome::Layout) -> std::ops::Range<u32> {
        if !layout.shows_thumbnails() || self.showing_home() {
            return 0..0;
        }
        let count = self.frame.as_ref().map_or(0, |frame| frame.count);
        let start = self.rail_first.min(count);
        let mut end = start;
        while end < count && layout.thumbnail((end - start) as usize)[3] <= layout.canvas[3] {
            end += 1;
        }
        start..end
    }

    fn reveal_page_in_rail(&mut self, page: u32) {
        let mut bounds = [0; 4];
        // SAFETY: the reader owns the HWND and the rectangle is writable.
        if self.window == 0 || unsafe { GetClientRect(self.window, &mut bounds) } == 0 {
            return;
        }
        let layout = self.layout(bounds, dpi_of(self.window));
        let pages = self.rail_pages(&layout);
        if !pages.contains(&page) {
            self.rail_first = if page < pages.start {
                page
            } else {
                page.saturating_sub(pages.len().saturating_sub(1) as u32)
            };
        }
    }

    fn cancel_thumbnail(&mut self) {
        if let Some((_, _, cancel)) = self.pending_thumb.take() {
            cancel.cancel();
        }
    }

    fn request_thumbnail(&mut self, layout: &chrome::Layout) {
        let visible = self.rail_pages(layout);
        let Some(frame) = self.frame.as_ref() else {
            self.cancel_thumbnail();
            return;
        };
        if (self.pending && !self.refining_raster) || self.view.error.is_some() {
            self.cancel_thumbnail();
            return;
        }
        if self.pending_edit.is_some() || visible.is_empty() {
            self.cancel_thumbnail();
            self.request_visible_text();
            return;
        }
        let count = frame.count;
        let visible = visible.start..visible.end.min(visible.start.saturating_add(62));
        let active = visible.contains(&frame.page).then_some(frame.page);
        if let Some(page) = active
            && !self
                .thumbs
                .iter()
                .any(|(cached, thumb)| *cached == page && thumb.is_some())
            && let Some(thumb) = reader_worker::thumbnail_from_raster(frame)
        {
            self.cache_thumbnail(page, Some(thumb));
        }
        let previous = visible.start.checked_sub(1);
        let next_page = (visible.end < count).then_some(visible.end);
        let mut next = None;
        for page in active
            .into_iter()
            .chain(visible.clone().filter(|&page| active != Some(page)))
            .chain(previous)
            .chain(next_page)
        {
            if let Some(index) = self.thumbs.iter().position(|(cached, _)| *cached == page) {
                let entry = self.thumbs.remove(index).expect("cached index");
                self.thumbs.push_back(entry);
            } else if next.is_none() {
                next = Some(page);
            }
        }
        let Some(page) = next else {
            self.cancel_thumbnail();
            self.request_visible_text();
            return;
        };
        if !visible.contains(&page) {
            self.request_visible_text();
        }
        if let Some((_, pending, _)) = self.pending_thumb {
            if page == pending
                || (active != Some(page) && visible.contains(&pending))
                || (!visible.contains(&page)
                    && (previous == Some(pending) || next_page == Some(pending)))
            {
                return;
            }
            self.cancel_thumbnail();
        }
        let Some(id) = self.next_text_ticket() else {
            return;
        };
        let (Some(path), Some(jobs)) = (self.tabs.path(), &self.jobs) else {
            return;
        };
        let source = self
            .frame
            .as_ref()
            .filter(|frame| frame.page == page)
            .cloned();
        let cancel = Cancellation::default();
        if jobs
            .send(Request::Thumbnail {
                id,
                path: path.to_owned(),
                page,
                source,
                cancel: cancel.clone(),
            })
            .is_ok()
        {
            self.pending_thumb = Some((id, page, cancel));
        }
    }

    fn request_visible_text(&mut self) {
        if let Some((id, page)) = self.visible_text.take()
            && self.accepts(id)
            && let (Some(path), Some(jobs), Some(cancel)) =
                (self.tabs.path(), &self.jobs, &self.cancel)
        {
            let _ = jobs.send(Request::VisibleText {
                id,
                path: path.to_owned(),
                page,
                cancel: cancel.clone(),
            });
        }
    }

    fn accept_thumbnail(&mut self, id: Ticket, page: u32, frame: Option<Frame>) {
        if !self
            .pending_thumb
            .as_ref()
            .is_some_and(|(ticket, target, _)| *ticket == id && *target == page)
        {
            return;
        }
        self.pending_thumb = None;
        self.cache_thumbnail(page, frame);
    }

    fn cache_thumbnail(&mut self, page: u32, frame: Option<Frame>) {
        self.thumbs.retain(|(cached, _)| *cached != page);
        const MAX_BYTES: usize = 12 * 1024 * 1024;
        let frame = frame.filter(|frame| frame.pixels.len() <= MAX_BYTES);
        let repaint = frame.is_some();
        self.thumbs.push_back((page, frame));
        while self.thumbs.len() > 64
            || self
                .thumbs
                .iter()
                .filter_map(|(_, frame)| frame.as_ref())
                .map(|frame| frame.pixels.len())
                .sum::<usize>()
                > MAX_BYTES
        {
            self.thumbs.pop_front();
        }
        if repaint && self.window != 0 {
            let mut bounds = [0; 4];
            // SAFETY: the reader owns this HWND and bounds is writable.
            if unsafe { GetClientRect(self.window, &mut bounds) } != 0 {
                let layout = self.layout(bounds, dpi_of(self.window));
                if self.rail_pages(&layout).contains(&page) {
                    let tile = layout.thumbnail((page - self.rail_first) as usize);
                    // SAFETY: the tile belongs to the window's client area.
                    unsafe { InvalidateRect(self.window, &tile, 0) };
                }
            }
        }
    }

    fn refresh_raster(&mut self, r: [i32; 4], dpi: i32) {
        if !self.native || self.pending || self.frame.is_none() || self.view.error.is_some() {
            return;
        }
        let viewport @ [width, height, zoom] = self.viewport(r, dpi);
        if self.raster_viewport == Some(viewport) {
            return;
        }
        if let Some((page, size)) = self.raster_geometry
            && page == self.view.page
            && let Some(frame) = &self.frame
            && let Some((w, h)) = rspdf::engine::raster::dimensions(
                display_raster(size.width_points, size.height_points, width, height, zoom),
                size.width_points,
                size.height_points,
            )
            && frame.width == w as i32
            && frame.height == h as i32
        {
            self.raster_viewport = Some(viewport);
            return;
        }
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        self.request = self.request.wrapping_add(1);
        self.queue_page(self.view.page, Some(viewport));
        self.refining_raster = self.pending;
    }

    fn queue_page(&mut self, page: u32, viewport: Option<[i32; 3]>) {
        let (Some(document), Some(path), Some(jobs)) =
            (self.tabs.active, self.tabs.path(), &self.jobs)
        else {
            return;
        };
        let cancel = Cancellation::default();
        let id = Ticket {
            document,
            generation: self.generation,
            request: self.request,
        };
        mark("render_requested");
        self.pending = jobs
            .send(Request::Render {
                id,
                path: path.to_owned(),
                page,
                viewport,
                cancel: cancel.clone(),
            })
            .is_ok();
        if let Some(presentation) = self.annotation_presentation.as_mut()
            && presentation.raster.is_some()
            && presentation.drag.item.page == page
        {
            presentation.raster = self.pending.then_some(id);
            if !self.pending {
                self.annotation_presentation = None;
                self.frame = None;
            }
        }
        self.requested_page = page;
        self.raster_viewport = viewport;
        self.cancel = Some(cancel);
        self.view.error = if self.pending {
            None
        } else {
            Some("Render worker unavailable".into())
        };
    }

    fn accepts(&self, id: Ticket) -> bool {
        id.matches(self.tabs.active, self.generation, self.request)
    }

    fn receive(&mut self) -> bool {
        let messages: Vec<_> = self
            .results
            .as_ref()
            .map(|results| results.try_iter().collect())
            .unwrap_or_default();
        let mut full_update = false;
        for message in messages {
            if !matches!(&message,
                ResultMessage::Thumbnail(id, ..) | ResultMessage::ThumbnailFailed { id, .. }
                    if id.generation < organizer::GENERATION_BASE)
            {
                full_update = true;
            }
            if let Some(ticket) = tools::ticket_of(&message)
                && ticket.generation == tools::GENERATION
            {
                tools::receive(self, message);
                continue;
            }
            let org_id = match &message {
                ResultMessage::Edited { id, .. }
                | ResultMessage::Thumbnail(id, ..)
                | ResultMessage::ThumbnailFailed { id, .. }
                | ResultMessage::PageInfo { id, .. } => Some(*id),
                _ => None,
            };
            if let Some(ticket) = org_id.filter(|id| id.generation >= organizer::GENERATION_BASE) {
                if let Some(org) = self
                    .organizer
                    .as_mut()
                    .filter(|org| org.document == ticket.document)
                {
                    let jobs = self.jobs.clone();
                    org.receive(message, jobs.as_ref());
                    self.tab_states.insert(org.document, org.state);
                    self.tabs_dirty = true;
                    let title = org.title();
                    // SAFETY: both windows belong to this UI thread and are live.
                    unsafe {
                        InvalidateRect(org.hwnd, null(), 0);
                        SetWindowTextW(org.hwnd, wide(&title).as_ptr());
                    }
                }
                continue;
            }
            match message {
                ResultMessage::RasterGeometry(id, page, size) if self.accepts(id) => {
                    self.raster_geometry = Some((page, size));
                }
                ResultMessage::BackendSelected { pdfium, fallback } => {
                    self.native = pdfium;
                    if let Some(detail) = &fallback {
                        eprintln!("RSPDF: PDFium unavailable: {detail}");
                    }
                    self.backend_fallback = fallback;
                }
                ResultMessage::Unlocked(id, result) if self.accepts(id) => {
                    self.pending = false;
                    match result {
                        Ok(()) => {
                            self.password_open = true;
                            self.load(self.requested_page);
                        }
                        Err(PdfError::PasswordProtected) => {
                            self.view.error = Some(
                                if self.english {
                                    "Incorrect password"
                                } else {
                                    "Contraseña incorrecta"
                                }
                                .into(),
                            );
                            self.password_prompt = Some((id, true));
                        }
                        Err(error) => self.view.error = Some(visible_error(error, self.english)),
                    }
                }
                ResultMessage::Page(id, page, result) if self.accepts(id) => {
                    self.pending = false;
                    let refining = std::mem::take(&mut self.refining_raster);
                    if self.home_notice.as_deref() == Some(opening_label(self.english)) {
                        self.home_notice = None;
                    }
                    let mut result = result;
                    if let Some(presentation) = self.annotation_presentation.as_mut()
                        && presentation.raster == Some(id)
                    {
                        if page != presentation.drag.item.page {
                            result = Err("Unexpected annotation raster page".into());
                        }
                        if result.is_err() {
                            if !presentation.retried {
                                presentation.retried = true;
                                // Retry only the read. Keep masking the pre-edit raster until it arrives.
                                self.load(self.requested_page);
                                continue;
                            }
                            // The old frame cannot represent the already-confirmed edit.
                            self.frame = None;
                        }
                        self.annotation_presentation = None;
                    }
                    match result {
                        Ok(frame) => {
                            let first = self.frame.is_none();
                            let changed = self.view.page != page;
                            if changed {
                                self.view.offset = 0;
                                self.view.left = 0;
                            }
                            self.view.page = page;
                            self.view.count = Some(frame.count);
                            self.frame = Some(frame);
                            self.view.error = None;
                            if self.capabilities.text
                                && self.capabilities.copy
                                && self.page_text.is_none()
                            {
                                self.visible_text = Some((id, page));
                            }
                            if first
                                && let (Some(path), Some(jobs)) = (self.tabs.path(), &self.jobs)
                                && jobs
                                    .send(Request::DocumentState {
                                        id,
                                        path: path.to_owned(),
                                        cancel: Cancellation::default(),
                                    })
                                    .is_ok()
                            {
                                self.pending_document_state = Some(id);
                            }
                            if first || changed {
                                self.reveal_page_in_rail(page);
                            }
                            if self.form_fill && !self.form_fields_current() {
                                self.request_form_fields();
                            }
                            if self.tabs.take_record(id.document) {
                                self.record_open();
                            } else {
                                self.record_progress();
                            }
                            mark("frame_received");
                            static RECEIVED: std::sync::Once = std::sync::Once::new();
                            RECEIVED.call_once(|| mark("first_frame_received"));
                            if self.workspace_mode == WorkspaceMode::Edit
                                && self.edit_select
                                && self.pending_objects.is_none()
                            {
                                self.request_page_objects();
                            }
                        }
                        Err(error) if refining && !matches!(error, PdfError::PasswordProtected) => {
                            // This frame was already presented. Keep it usable if refinement fails.
                            eprintln!("RSPDF: Could not refine page raster: {error}");
                        }
                        Err(error) => {
                            if self.native && matches!(error, PdfError::PasswordProtected) {
                                self.password_prompt = Some((id, false));
                            }
                            self.view.error = Some(visible_error(error, self.english));
                        }
                    }
                }
                ResultMessage::Page(..) => mark("render_stale"),
                ResultMessage::Thumbnail(id, page, frame) => {
                    self.accept_thumbnail(id, page, Some(frame));
                }
                ResultMessage::ThumbnailFailed { id, page, error } => {
                    if self
                        .pending_thumb
                        .as_ref()
                        .is_some_and(|(ticket, _, _)| *ticket == id)
                    {
                        eprintln!("RSPDF: Could not render thumbnail {}: {error}", page + 1);
                        self.accept_thumbnail(id, page, None);
                    }
                }
                ResultMessage::Capabilities(document, generation, capabilities)
                    if Some(document) == self.tabs.active
                        && generation == self.generation
                        && !self.showing_home() =>
                {
                    self.capabilities = capabilities;
                    // After a tab switch the renderer resets capabilities to the
                    // default, so the annotation request made by `load` is
                    // skipped. Ask again once the new document reports them.
                    if self.comments_requested()
                        && capabilities.annotate
                        && self.pending_list.is_none()
                        && self.annotations_owner
                            != self.tabs.active.map(|doc| (doc, self.generation))
                    {
                        self.request_annotations();
                    }
                    if self.workspace_mode == WorkspaceMode::Edit
                        && self.edit_select
                        && capabilities.edit
                        && self.pending_objects.is_none()
                        && self.objects_owner
                            != self
                                .tabs
                                .active
                                .map(|doc| (doc, self.generation, self.view.page))
                    {
                        self.request_page_objects();
                    }
                    if self.search_open
                        && !self.search_query.is_empty()
                        && self.search_ticket.is_none()
                    {
                        if capabilities.text && capabilities.copy {
                            self.start_search();
                        } else {
                            self.update_search_status();
                        }
                    } else {
                        self.update_search_status();
                    }
                }
                ResultMessage::Text(id, page, result) if self.accepts(id) => {
                    if self.frame.as_ref().is_some_and(|frame| frame.page == page) {
                        match result {
                            Ok(text) => {
                                self.page_text = Some(text);
                                self.text_error = None;
                            }
                            Err(error) => {
                                self.page_text = None;
                                self.text_error = Some(self.describe_text_error(&error));
                                self.selection = None;
                                self.selecting = false;
                                self.select_anchor = None;
                            }
                        }
                        self.update_search_status();
                    }
                }
                ResultMessage::Search {
                    id,
                    page,
                    matches,
                    complete,
                    truncated,
                } if self.search_ticket == Some(id) => {
                    self.search_matches.extend(matches);
                    if self.search_active.is_none() && !self.search_matches.is_empty() {
                        self.search_active = Some(0);
                        let target = self.search_matches[0].page;
                        if target != self.view.page {
                            self.load(target);
                        }
                    }
                    self.search_complete = complete;
                    self.search_truncated = truncated;
                    if complete {
                        self.search_ticket = None;
                        self.search_cancel = None;
                    }
                    let _ = page;
                    self.update_search_status();
                }
                ResultMessage::SearchFailed { id, error } if self.search_ticket == Some(id) => {
                    self.search_ticket = None;
                    self.search_cancel = None;
                    self.search_complete = true;
                    self.search_matches.clear();
                    self.search_active = None;
                    self.search_error = Some(self.describe_text_error(&error));
                    self.update_search_status();
                }
                ResultMessage::ExportProgress { id, done, total }
                    if batch_dialog::progress(id, 0, done, total) => {}
                ResultMessage::ExportDone { id, ref result }
                    if batch_dialog::complete_images(id, result) => {}
                ResultMessage::ExportProgress { id, done, total }
                    if self.export_ticket == Some(id) =>
                {
                    self.export_progress = Some((done, total));
                }
                ResultMessage::ExportDone { id, result } if self.export_ticket == Some(id) => {
                    self.export_ticket = None;
                    self.export_cancel = None;
                    self.export_progress = None;
                    let images = self.export_images;
                    self.export_images = false;
                    if images {
                        let outcome = match &result {
                            Ok(path) => Ok(path.clone()),
                            Err(PdfError::Cancelled) => Err("__rspdf_cancelled__".into()),
                            Err(error) => Err(self.describe_text_error(error)),
                        };
                        export_dialog::report_result(outcome);
                    }
                    self.home_notice = Some(match result {
                        Ok(path) => {
                            let name = path.file_name().map_or_else(String::new, |name| {
                                name.to_string_lossy().into_owned()
                            });
                            if images && path.is_dir() {
                                if self.english {
                                    format!("Images exported to: {name}")
                                } else {
                                    format!("Imágenes exportadas en: {name}")
                                }
                            } else if images {
                                if self.english {
                                    format!("Image exported: {name}")
                                } else {
                                    format!("Imagen exportada: {name}")
                                }
                            } else if self.english {
                                format!("Text exported: {name}")
                            } else {
                                format!("Texto exportado: {name}")
                            }
                        }
                        Err(PdfError::Cancelled) => {
                            if self.english {
                                "Export cancelled".into()
                            } else {
                                "Exportación cancelada".into()
                            }
                        }
                        Err(error) => {
                            let reason = self.describe_text_error(&error);
                            if self.english {
                                format!("Could not export: {reason}")
                            } else {
                                format!("No se pudo exportar: {reason}")
                            }
                        }
                    });
                }
                ResultMessage::OcrProgress {
                    id,
                    completed,
                    total,
                } => {
                    if Some(id.document) != self.tabs.active || id.generation != self.generation {
                        continue;
                    }
                    OCR_PROGRESS.with(|slot| *slot.borrow_mut() = Some((completed, total)));
                    self.home_notice = Some(if self.english {
                        format!("OCR page {completed}/{total}…")
                    } else {
                        format!("OCR página {completed}/{total}…")
                    });
                }
                ResultMessage::Ocr { id, result } => {
                    if Some(id.document) != self.tabs.active || id.generation != self.generation {
                        continue;
                    }
                    OCR_CANCEL.with(|slot| *slot.borrow_mut() = None);
                    OCR_RUNNING.with(|slot| *slot.borrow_mut() = false);
                    OCR_PROGRESS.with(|slot| *slot.borrow_mut() = None);
                    match result {
                        Ok(pages) => {
                            let text = ocr_full_text(&pages);
                            let empty = text.trim().is_empty();
                            OCR_ERROR.with(|slot| *slot.borrow_mut() = None);
                            OCR_PAGES.with(|slot| *slot.borrow_mut() = pages);
                            self.home_notice = Some(if empty {
                                if self.english {
                                    "OCR finished with no recognized text".into()
                                } else {
                                    "OCR finalizado sin texto reconocido".into()
                                }
                            } else if self.english {
                                "OCR finished — show or export the text from the Local OCR menu"
                                    .into()
                            } else {
                                "OCR finalizado: muestre o exporte el texto desde el menú OCR local"
                                    .into()
                            });
                        }
                        Err(error) => {
                            let message = if matches!(error, PdfError::Cancelled) {
                                "cancelled".to_owned()
                            } else {
                                self.describe_text_error(&error)
                            };
                            OCR_ERROR.with(|slot| *slot.borrow_mut() = Some(message));
                            self.home_notice = Some(if matches!(error, PdfError::Cancelled) {
                                if self.english {
                                    "OCR cancelled".into()
                                } else {
                                    "OCR cancelado".into()
                                }
                            } else {
                                let reason = self.describe_text_error(&error);
                                if self.english {
                                    format!("OCR failed: {reason}")
                                } else {
                                    format!("El OCR falló: {reason}")
                                }
                            });
                        }
                    }
                }
                ResultMessage::OcrLayer { id, result } => {
                    if Some(id.document) != self.tabs.active || id.generation != self.generation {
                        continue;
                    }
                    OCR_CANCEL.with(|slot| *slot.borrow_mut() = None);
                    OCR_RUNNING.with(|slot| *slot.borrow_mut() = false);
                    OCR_LAYER.with(|slot| {
                        *slot.borrow_mut() = Some(match &result {
                            Ok(stats) => Ok((
                                stats.added,
                                stats.skipped,
                                stats
                                    .omitted
                                    .iter()
                                    .map(|item| (item.page, item.reason))
                                    .collect(),
                                stats.unrepresentable_words,
                            )),
                            Err(PdfError::Cancelled) => Err("cancelled".into()),
                            Err(error) => Err(self.describe_text_error(error)),
                        });
                    });
                    self.home_notice = Some(match result {
                        Ok(stats) => {
                            if self.english {
                                format!(
                                    "Searchable OCR layer added: {} pages ({} skipped)",
                                    stats.added, stats.skipped
                                )
                            } else {
                                format!(
                                    "Capa OCR buscable añadida: {} páginas ({} omitidas)",
                                    stats.added, stats.skipped
                                )
                            }
                        }
                        Err(PdfError::Cancelled) => {
                            if self.english {
                                "OCR layer cancelled".into()
                            } else {
                                "Capa OCR cancelada".into()
                            }
                        }
                        Err(error) => {
                            let reason = self.describe_text_error(&error);
                            if self.english {
                                format!("Could not add the OCR layer: {reason}")
                            } else {
                                format!("No se pudo añadir la capa OCR: {reason}")
                            }
                        }
                    });
                }
                ResultMessage::PrintProgress { id, done, total } => {
                    if let Some(job) = self.print_job.as_mut().filter(|job| job.ticket == id) {
                        job.done = done;
                        job.total = total;
                    }
                }
                ResultMessage::PrintPreview { id, page, result } => {
                    if let Some(preview) = self
                        .print_preview
                        .as_mut()
                        .filter(|preview| preview.ticket == id)
                    {
                        preview.page = page;
                        preview.result = Some(result);
                    }
                }
                ResultMessage::PrintDone { id, sent, result } => {
                    if let Some(job) = self.print_job.as_mut().filter(|job| job.ticket == id) {
                        job.sent = sent;
                        job.result = Some(result);
                    }
                }
                ResultMessage::CompressProgress {
                    id,
                    phase,
                    done,
                    total,
                } => {
                    if batch_dialog::progress(id, phase, done, total) {
                        continue;
                    }
                    if let Some(job) = self.compress.as_mut().filter(|job| job.ticket == id) {
                        job.phase = phase;
                        job.done = done;
                        job.total = total;
                    }
                }
                ResultMessage::Compressed { id, result } => {
                    let result = match batch_dialog::complete(id, result) {
                        Ok(()) => continue,
                        Err(result) => result,
                    };
                    if let Some(job) = self.compress.as_mut().filter(|job| job.ticket == id) {
                        job.result = Some(result);
                        job.phase = 2;
                        continue;
                    }
                    if Some(id.document) != self.tabs.active || id.generation != self.generation {
                        continue;
                    }
                    match result {
                        Ok(stats) => {
                            let saved = stats.original_bytes.saturating_sub(stats.output_bytes);
                            let percent = if stats.original_bytes > 0 {
                                (saved as f64 * 100.0 / stats.original_bytes as f64).round() as i64
                            } else {
                                0
                            };
                            self.home_notice = Some(if stats.output_bytes > stats.original_bytes {
                                if self.english {
                                    format!(
                                        "Compressed copy is larger: {} -> {} bytes ({} images)",
                                        stats.original_bytes, stats.output_bytes, stats.images
                                    )
                                } else {
                                    format!(
                                        "La copia comprimida pesa más: {} -> {} bytes ({} imágenes)",
                                        stats.original_bytes, stats.output_bytes, stats.images
                                    )
                                }
                            } else if self.english {
                                format!(
                                    "Compressed copy saved: {} -> {} bytes ({}%, {} images)",
                                    stats.original_bytes, stats.output_bytes, percent, stats.images
                                )
                            } else {
                                format!(
                                    "Copia comprimida guardada: {} -> {} bytes ({}%, {} imágenes)",
                                    stats.original_bytes, stats.output_bytes, percent, stats.images
                                )
                            });
                        }
                        Err(error) => {
                            let reason = self.describe_text_error(&error);
                            self.home_notice = Some(if self.english {
                                format!("Could not compress the PDF: {reason}")
                            } else {
                                format!("No se pudo comprimir el PDF: {reason}")
                            });
                        }
                    }
                }
                ResultMessage::FormFields { id, page, result } => {
                    if Some(id.document) != self.tabs.active || id.generation != self.generation {
                        continue;
                    }
                    if Some(id) == self.form_ticket {
                        self.form_ticket = None;
                        if self.form_fill && page == self.view.page {
                            match result {
                                Ok(fields) => {
                                    self.form_fields = fields;
                                    self.form_owner = Some((id.document, id.generation, page));
                                    self.form_hover = None;
                                    if self.form_focus.is_some_and(|index| {
                                        !self.form_fields.iter().any(|field| field.index == index)
                                    }) {
                                        self.form_focus = None;
                                    }
                                }
                                Err(error) => {
                                    self.form_fields.clear();
                                    let reason = self.describe_text_error(&error);
                                    self.home_notice = Some(if self.english {
                                        format!("Could not read form fields: {reason}")
                                    } else {
                                        format!("No se pudieron leer los campos: {reason}")
                                    });
                                }
                            }
                        }
                        if self.window != 0 {
                            // SAFETY: live main window; repaint field indicators.
                            unsafe {
                                InvalidateRect(self.window, null(), 0);
                            }
                        }
                        continue;
                    }
                    match result {
                        Ok(fields) => {
                            let count = fields.len();
                            if let Ok(mut guard) = FORM_FIELDS.lock() {
                                *guard = fields;
                            }
                            self.home_notice = Some(if self.english {
                                if count == 0 {
                                    "This page has no form fields".into()
                                } else {
                                    format!("{count} form fields found; use Edit text field")
                                }
                            } else if count == 0 {
                                "Esta página no tiene campos de formulario".into()
                            } else {
                                format!("{count} campos encontrados; usa Editar campo de texto")
                            });
                        }
                        Err(error) => {
                            let reason = self.describe_text_error(&error);
                            self.home_notice = Some(if self.english {
                                format!("Could not read form fields: {reason}")
                            } else {
                                format!("No se pudieron leer los campos: {reason}")
                            });
                        }
                    }
                }
                ResultMessage::ObjectLayers { id, result }
                    if self
                        .pending_drag_layers
                        .as_ref()
                        .is_some_and(|pending| pending.0 == id) =>
                {
                    if let Some((_, key, _)) = self.pending_drag_layers.take()
                        && Some(id.document) == self.tabs.active
                        && id.generation == self.generation
                        && (if key.index & ObjectLayers::ANNOTATION_INDEX != 0 {
                            self.annotation_drag
                                .as_ref()
                                .or_else(|| {
                                    self.annotation_presentation
                                        .as_ref()
                                        .map(|presentation| &presentation.drag)
                                })
                                .and_then(|drag| self.annotation_layer_key(&drag.item))
                        } else {
                            self.selected_object
                                .as_ref()
                                .and_then(|object| self.drag_layer_key(object))
                        }) == Some(key)
                        && let Ok(layers) = result
                        && let (Some(background), Some(foreground)) = (
                            chrome::PreviewBitmap::from_bgra(
                                layers.width,
                                layers.height,
                                &layers.background,
                                false,
                            ),
                            chrome::PreviewBitmap::from_bgra(
                                layers.width,
                                layers.height,
                                &layers.foreground,
                                true,
                            ),
                        )
                    {
                        let layers = DragLayers {
                            key,
                            background,
                            foreground,
                        };
                        if key.index & ObjectLayers::ANNOTATION_INDEX != 0
                            && let Some(presentation) = self.annotation_presentation.as_mut()
                        {
                            presentation.layers = Some(layers);
                        } else {
                            self.drag_layers = Some(layers);
                        }
                        if key.index & ObjectLayers::ANNOTATION_INDEX != 0 {
                            // SAFETY: window is live on its owning thread.
                            unsafe {
                                InvalidateRect(self.window, null(), 0);
                            }
                        }
                    }
                }
                ResultMessage::PageObjects { id, result } if self.pending_objects == Some(id) => {
                    self.pending_objects = None;
                    if Some(id.document) != self.tabs.active
                        || id.generation != self.generation
                        || self.workspace_mode != WorkspaceMode::Edit
                    {
                        continue;
                    }
                    match result {
                        Ok(items) => {
                            if items.iter().any(|item| item.page != self.view.page) {
                                continue;
                            }
                            self.objects_owner = Some((id.document, id.generation, self.view.page));
                            self.page_objects = items;
                            self.object_drag = None;
                            self.selected_object =
                                self.reselect_object.take().and_then(|(index, kind)| {
                                    self.page_objects
                                        .iter()
                                        .find(|object| object.index == index && object.kind == kind)
                                        .cloned()
                                });
                        }
                        Err(error) => {
                            self.reselect_object = None;
                            self.clear_objects();
                            let reason = self.describe_text_error(&error);
                            self.home_notice = Some(if self.english {
                                format!("Could not list page objects: {reason}")
                            } else {
                                format!("No se pudieron listar los objetos de la página: {reason}")
                            });
                        }
                    }
                }
                ResultMessage::Annotations { id, result } if self.pending_list == Some(id) => {
                    self.pending_list = None;
                    match result {
                        Ok(items) => {
                            self.annotations = items;
                            self.annotations_owner = Some((id.document, id.generation));
                            if let Some((page, index)) = self.selected_annotation
                                && !self
                                    .annotations
                                    .iter()
                                    .any(|item| item.page == page && item.index == index)
                            {
                                self.selected_annotation = None;
                            }
                            self.refresh_comments();
                        }
                        Err(error) => {
                            let error = visible_error(error, self.english);
                            self.home_notice = Some(format!(
                                "{}: {error}",
                                if self.english {
                                    "Could not list annotations"
                                } else {
                                    "No se pudieron listar las anotaciones"
                                }
                            ));
                        }
                    }
                }
                ResultMessage::WatermarkProgress { id, done, total }
                    if batch_dialog::progress(id, 0, done as u32, total as u32) => {}
                ResultMessage::WatermarkProgress { id, done, total }
                    if self
                        .pending_edit
                        .as_ref()
                        .is_some_and(|(ticket, _)| *ticket == id) =>
                {
                    self.watermark_progress = Some((done, total));
                }
                ResultMessage::Edited { id, result, state }
                    if self
                        .pending_edit
                        .as_ref()
                        .is_some_and(|(ticket, _)| *ticket == id) =>
                {
                    let Some((_, kind)) = self.pending_edit.take() else {
                        continue;
                    };
                    if matches!(kind, PendingEdit::Watermark) {
                        self.watermark_progress = None;
                        self.watermark_cancel = None;
                    }
                    self.tab_states.insert(id.document, state);
                    self.tabs_dirty = true;
                    let presenting_annotation =
                        self.annotation_presentation
                            .as_ref()
                            .is_some_and(|presentation| {
                                presentation.edit == id
                                    && self.tabs.active == Some(id.document)
                                    && self.generation == id.generation
                                    && self.requested_page == presentation.drag.item.page
                            });
                    if presenting_annotation {
                        if result.is_ok() {
                            // Retire any pre-edit request before assigning the presentation's raster ticket.
                            self.pending = false;
                            if let Some(presentation) = self.annotation_presentation.as_mut() {
                                presentation.raster = Some(id);
                            }
                        } else {
                            self.annotation_presentation = None;
                        }
                    }
                    let changed = result.is_ok() && !matches!(kind, PendingEdit::Save(_));
                    if changed {
                        self.invalidate_document_previews();
                        self.form_owner = None;
                    }
                    match result {
                        Ok(()) => match kind {
                            PendingEdit::Annotation(annotation) => {
                                let label = match annotation {
                                    AnnotationKind::Highlight => {
                                        if self.english {
                                            "Highlight added"
                                        } else {
                                            "Resaltado añadido"
                                        }
                                    }
                                    AnnotationKind::Underline => {
                                        if self.english {
                                            "Underline added"
                                        } else {
                                            "Subrayado añadido"
                                        }
                                    }
                                    AnnotationKind::Strikeout => {
                                        if self.english {
                                            "Strikeout added"
                                        } else {
                                            "Tachado añadido"
                                        }
                                    }
                                    AnnotationKind::Text => {
                                        if self.english {
                                            "Note added"
                                        } else {
                                            "Nota añadida"
                                        }
                                    }
                                    AnnotationKind::Rectangle => {
                                        if self.english {
                                            "Rectangle added"
                                        } else {
                                            "Rectángulo añadido"
                                        }
                                    }
                                    AnnotationKind::Circle => {
                                        if self.english {
                                            "Ellipse added"
                                        } else {
                                            "Elipse añadida"
                                        }
                                    }
                                    AnnotationKind::Line => {
                                        if self.english {
                                            "Line added"
                                        } else {
                                            "Línea añadida"
                                        }
                                    }
                                    AnnotationKind::Arrow => {
                                        if self.english {
                                            "Arrow added"
                                        } else {
                                            "Flecha añadida"
                                        }
                                    }
                                    AnnotationKind::Ink => {
                                        if self.english {
                                            "Freehand stroke added"
                                        } else {
                                            "Trazo libre añadido"
                                        }
                                    }
                                };
                                self.home_notice = Some(label.into());
                                self.load(self.view.page);
                            }
                            PendingEdit::UpdateAnnotation => {
                                self.home_notice = Some(if self.english {
                                    "Annotation updated".into()
                                } else {
                                    "Anotación actualizada".into()
                                });
                                self.load(self.view.page);
                            }
                            PendingEdit::RemoveAnnotation => {
                                self.home_notice = Some(if self.english {
                                    "Annotation removed".into()
                                } else {
                                    "Anotación eliminada".into()
                                });
                                self.selected_annotation = None;
                                self.load(self.view.page);
                            }
                            PendingEdit::InsertText(_) => {
                                self.edit_select = true;
                                self.home_notice = Some(if self.english {
                                    "Text inserted".into()
                                } else {
                                    "Texto insertado".into()
                                });
                                self.load(self.view.page);
                            }
                            PendingEdit::InsertImage(_) => {
                                self.edit_select = true;
                                self.home_notice = Some(if self.english {
                                    "Image inserted".into()
                                } else {
                                    "Imagen insertada".into()
                                });
                                self.load(self.view.page);
                            }
                            PendingEdit::HeaderFooter => {
                                self.home_notice = Some(if self.english {
                                    "Header or footer added".into()
                                } else {
                                    "Encabezado o pie añadido".into()
                                });
                                self.load(self.view.page);
                            }
                            PendingEdit::Watermark => {
                                self.workspace_mode = WorkspaceMode::Edit;
                                self.edit_select = true;
                                self.annotation_tool = None;
                                self.home_notice = Some(if self.english {
                                    "Watermark added".into()
                                } else {
                                    "Marca de agua añadida".into()
                                });
                                self.load(self.view.page);
                            }
                            PendingEdit::Numbering => {
                                self.home_notice = Some(if self.english {
                                    "Page numbers added".into()
                                } else {
                                    "Números de página añadidos".into()
                                });
                                self.load(self.view.page);
                            }
                            PendingEdit::MoveObject => {
                                self.home_notice = Some(if self.english {
                                    "Object moved".into()
                                } else {
                                    "Objeto movido".into()
                                });
                                self.load(self.view.page);
                            }
                            PendingEdit::ScaleObject => {
                                self.home_notice = Some(if self.english {
                                    "Object resized".into()
                                } else {
                                    "Objeto redimensionado".into()
                                });
                                self.load(self.view.page);
                            }
                            PendingEdit::RemoveObject => {
                                self.home_notice = Some(if self.english {
                                    "Object removed".into()
                                } else {
                                    "Objeto eliminado".into()
                                });
                                self.load(self.view.page);
                            }
                            PendingEdit::EditObjectText => {
                                self.home_notice = Some(if self.english {
                                    "Object text updated".into()
                                } else {
                                    "Texto del objeto actualizado".into()
                                });
                                self.load(self.view.page);
                            }
                            PendingEdit::FormText => {
                                self.home_notice = Some(if self.english {
                                    "Form field updated".into()
                                } else {
                                    "Campo de formulario actualizado".into()
                                });
                                self.load(self.view.page);
                            }
                            PendingEdit::Undo => {
                                self.home_notice = Some(if self.english {
                                    "Undone".into()
                                } else {
                                    "Deshecho".into()
                                });
                                self.load(self.view.page);
                            }
                            PendingEdit::Redo => {
                                self.home_notice = Some(if self.english {
                                    "Redone".into()
                                } else {
                                    "Rehecho".into()
                                });
                                self.load(self.view.page);
                            }
                            PendingEdit::Save(destination) => {
                                let name = destination
                                    .file_name()
                                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                                self.home_notice = Some(if self.english {
                                    format!("Saved copy: {name}")
                                } else {
                                    format!("Copia guardada: {name}")
                                });
                            }
                        },
                        Err(error) => {
                            match kind {
                                PendingEdit::InsertText(text) => self.text_insert = Some(text),
                                PendingEdit::InsertImage(image) => self.image_insert = Some(image),
                                PendingEdit::MoveObject
                                | PendingEdit::ScaleObject
                                | PendingEdit::RemoveObject
                                | PendingEdit::EditObjectText => {
                                    self.clear_objects();
                                }
                                _ => {}
                            }
                            let reason = self.describe_text_error(&error);
                            self.home_notice = Some(if self.english {
                                format!("Could not complete the edit: {reason}")
                            } else {
                                format!("No se pudo completar la edición: {reason}")
                            });
                        }
                    }
                    if changed && self.comments_requested() {
                        self.request_annotations();
                    }
                }
                ResultMessage::Edited { id, result, state }
                    if self
                        .pending_save
                        .as_ref()
                        .is_some_and(|(ticket, _)| *ticket == id) =>
                {
                    let Some((_, close)) = self.pending_save.take() else {
                        continue;
                    };
                    match result {
                        Ok(()) => {
                            self.tab_states.insert(id.document, state);
                            self.tabs_dirty = true;
                            match close {
                                PendingClose::Tab(tab) => self.close_tab(tab),
                                PendingClose::App => {
                                    // Re-evaluate closing; remaining dirty tabs prompt again.
                                    if self.window != 0 {
                                        // SAFETY: posts to the live main window.
                                        if unsafe { PostMessageW(self.window, 0x10, 0, 0) } == 0 {
                                            updater_ui::abort_install();
                                        }
                                    }
                                }
                            }
                        }
                        Err(error) => {
                            updater_ui::abort_install();
                            // Keep the document dirty when saving for a close fails.
                            self.tab_states.insert(id.document, state);
                            self.tabs_dirty = true;
                            let reason = self.describe_text_error(&error);
                            let message = if self.english {
                                format!("Could not save the copy: {reason}")
                            } else {
                                format!("No se pudo guardar la copia: {reason}")
                            };
                            self.home_notice = Some(message.clone());
                            self.close_save_error = Some(message);
                        }
                    }
                }
                ResultMessage::Edited { id, result, state }
                    if self.pending_document_state == Some(id) || self.accepts(id) =>
                {
                    if self.pending_document_state == Some(id) {
                        self.pending_document_state = None;
                    }
                    self.tab_states.insert(id.document, state);
                    self.tabs_dirty = true;
                    if let Err(error) = result {
                        let reason = self.describe_text_error(&error);
                        self.home_notice = Some(if self.english {
                            format!("Could not edit the document: {reason}")
                        } else {
                            format!("No se pudo editar el documento: {reason}")
                        });
                    }
                }
                _ => {}
            }
        }
        self.receive_io() || full_update
    }

    fn receive_io(&mut self) -> bool {
        let events: Vec<_> = self
            .io_events
            .as_ref()
            .map(|events| events.try_iter().collect())
            .unwrap_or_default();
        let changed = !events.is_empty();
        for event in events {
            match event {
                io_worker::Event::HistoryLoaded(entries) | io_worker::Event::Entries(entries) => {
                    self.history.entries = entries;
                    if self.home_notice.as_deref() == Some(history_save_failed(self.english)) {
                        self.home_notice = None;
                    }
                }
                io_worker::Event::HistorySaveFailed => {
                    self.home_notice = Some(history_save_failed(self.english).into());
                }
                io_worker::Event::ProgressDone => {
                    self.progress_in_flight = false;
                }
                io_worker::Event::RecentChecked {
                    request,
                    name,
                    outcome,
                } => {
                    if self.pending_recent != Some(request) {
                        continue;
                    }
                    self.pending_recent = None;
                    let english = self.english;
                    let label = |es: &'static str, en: &'static str| if english { en } else { es };
                    match outcome {
                        io_worker::RecentOutcome::Missing => {
                            self.home_notice = Some(format!(
                                "{}: {name}",
                                label(
                                    "El archivo ya no está disponible",
                                    "The file is no longer available"
                                )
                            ));
                        }
                        io_worker::RecentOutcome::NotPdf => {
                            self.home_notice = Some(format!(
                                "{}: {name}",
                                label("El archivo no es un PDF", "The file is not a PDF")
                            ));
                        }
                        io_worker::RecentOutcome::AccessError => {
                            self.home_notice = Some(access_failed(self.english, &name));
                        }
                        io_worker::RecentOutcome::Ready {
                            path,
                            page,
                            zoom,
                            changed,
                        } => {
                            self.open_document(path, Some((page, zoom)));
                            if changed {
                                self.home_notice = Some(format!(
                                    "{}: {name}",
                                    label(
                                        "El archivo cambió desde la última lectura. Se abrirá en la primera página",
                                        "The file changed since it was last read. It will open on the first page"
                                    )
                                ));
                            }
                        }
                    }
                }
                io_worker::Event::DroppedChecked {
                    request,
                    accepted,
                    errors,
                } => {
                    if self.pending_drop != Some(request) {
                        continue;
                    }
                    self.pending_drop = None;
                    if self.home_notice.as_deref() == Some(opening_label(self.english)) {
                        self.home_notice = None;
                    }
                    for path in accepted {
                        self.open_document(path, None);
                    }
                    if !errors.is_empty() {
                        self.home_notice = Some(errors.join(" · "));
                    }
                }
                io_worker::Event::HistoryOp {
                    request,
                    ok,
                    entries,
                } => {
                    if request <= self.last_history_request {
                        continue;
                    }
                    self.last_history_request = request;
                    self.history_pending = self.history_pending.saturating_sub(1);
                    self.history.entries = entries;
                    if ok {
                        if self.history_pending == 0 {
                            self.home_notice = None;
                        }
                    } else {
                        self.home_notice = Some(history_save_failed(self.english).into());
                    }
                }
            }
        }
        self.retry_history();
        changed
    }
    fn title(&self) -> String {
        let label = |es, en| if self.english { en } else { es };
        if self.showing_home() {
            return if self.tabs.items.is_empty() {
                label(
                    "RSPDF   •   Abra o arrastre un PDF",
                    "RSPDF   •   Open or drop a PDF",
                )
                .into()
            } else {
                label("RSPDF   •   Inicio", "RSPDF   •   Home").into()
            };
        }
        let state = if self.pending && !self.refining_raster {
            if self.frame.is_some() {
                label("Renderizando…", "Rendering…")
            } else {
                opening_label(self.english)
            }
        } else if self.view.error.is_some() {
            label("No se pudo leer el PDF", "Cannot read PDF")
        } else {
            ""
        };
        let state = match self.backend_fallback_message() {
            Some(fallback) if !state.is_empty() => format!("{state} · {fallback}"),
            Some(fallback) => fallback,
            None => state.into(),
        };
        let state = self.watermark_progress.map_or(state, |(done, total)| {
            let applying = label("Aplicando marca de agua", "Applying watermark");
            if total == 0 {
                format!("{applying}…")
            } else {
                format!("{applying} {done}/{total}")
            }
        });
        if let Some(f) = &self.frame {
            let z = match self.view.zoom {
                0 => label("Página", "Page").into(),
                -1 => label("Ancho", "Width").into(),
                n => format!("{n}%"),
            };
            format!(
                "RSPDF   •   {}    {}/{}    {z}   {state}",
                self.tabs
                    .path()
                    .and_then(std::path::Path::file_name)
                    .unwrap_or_default()
                    .to_string_lossy(),
                self.view.page + 1,
                f.count
            )
        } else if state.is_empty() {
            label(
                "RSPDF   •   Abra o arrastre un PDF",
                "RSPDF   •   Open or drop a PDF",
            )
            .into()
        } else {
            format!("RSPDF   •   {state}")
        }
    }
    fn zoom_at(&mut self, id: usize, r: [i32; 4], dpi: i32, anchor: Option<(i32, i32)>) {
        let Some([old_x, old_y, old_w, old_h]) = self.page_rect(r, dpi) else {
            return;
        };
        let Some(frame) = self.frame.as_ref() else {
            return;
        };
        let [left, top, right, bottom] = self.layout(r, dpi).canvas;
        let center = (left + (right - left) / 2, top + (bottom - top) / 2);
        let (x, y) = anchor
            .filter(|&(x, y)| (left..right).contains(&x) && (top..bottom).contains(&y))
            .unwrap_or(center);
        let current = old_w.saturating_mul(100) / self.zoom_base(frame);
        let zoom = match id {
            4 => (current * 4 / 5).clamp(5, 400),
            5 => (current * 5 / 4 + 1).clamp(5, 400),
            6 => 0,
            7 => -1,
            _ => return,
        };
        self.view_preferences.zoom = zoom;
        if zoom == self.view.zoom {
            return;
        }
        self.view.zoom = zoom;
        self.view.offset = 0;
        self.view.left = 0;
        if zoom > 0
            && let Some([new_x, new_y, new_w, new_h]) = self.page_rect(r, dpi)
        {
            let offset = |anchor: i32, old: i32, old_size: i32, new: i32, new_size: i32| {
                let fraction = f64::from((anchor - old).clamp(0, old_size)) / f64::from(old_size);
                (new + (fraction * f64::from(new_size)).round() as i32 - anchor).max(0)
            };
            self.view.left = offset(x, old_x, old_w, new_x, new_w);
            self.view.offset = offset(y, old_y, old_h, new_y, new_h);
        }
        self.record_progress();
    }

    fn command(&mut self, id: usize) {
        if !self.command_available(id) {
            return;
        }
        if matches!(id, 51..=53) {
            let mode = match id {
                51 => WorkspaceMode::Reading,
                52 => WorkspaceMode::Annotate,
                _ => WorkspaceMode::Edit,
            };
            if self.workspace_mode != mode {
                self.workspace_mode = mode;
                self.cancel_tool();
                self.form_fill = false;
                self.form_fields.clear();
                self.form_owner = None;
                self.form_ticket = None;
                self.form_hover = None;
                self.form_focus = None;
                self.edit_select = mode == WorkspaceMode::Edit;
                if self.edit_select {
                    self.request_page_objects();
                } else {
                    self.clear_objects();
                    if mode == WorkspaceMode::Annotate
                        && self.pending_list.is_none()
                        && self.annotations_owner
                            != self.tabs.active.map(|doc| (doc, self.generation))
                    {
                        self.request_annotations();
                    }
                }
            }
            self.home_notice = if mode == WorkspaceMode::Reading {
                None
            } else {
                self.editing_unavailable(mode == WorkspaceMode::Annotate)
            };
            return;
        }
        if matches!(id, 60..=63 | 67 | 68 | 70..=74 | 75..=77 | 81..=83)
            && self.workspace_mode != WorkspaceMode::Annotate
        {
            self.workspace_mode = WorkspaceMode::Annotate;
            self.text_insert = None;
            self.image_insert = None;
            self.insert_cursor = None;
        }
        if matches!(id, 90..=99) && self.workspace_mode != WorkspaceMode::Edit {
            self.workspace_mode = WorkspaceMode::Edit;
        }
        if id == 33 {
            self.view_preferences.rail_collapsed = !self.view_preferences.rail_collapsed;
            return;
        }
        if id == 20 {
            self.go_home();
            return;
        }
        if id == 9 {
            if let Some(id) = self.tabs.active {
                self.close_tab(id);
            }
            return;
        }
        if matches!(id, 16 | 17) {
            if let Some(target) = self.tabs.adjacent(id == 17) {
                self.activate(target);
            }
            return;
        }
        match id {
            60 => {
                self.add_annotation(AnnotationKind::Highlight);
                return;
            }
            61 => {
                self.add_annotation(AnnotationKind::Underline);
                return;
            }
            62 => {
                self.add_annotation(AnnotationKind::Strikeout);
                return;
            }
            63 => return,
            64 => {
                self.reader_history(false);
                return;
            }
            65 => {
                self.reader_history(true);
                return;
            }
            66 => return,
            67 | 68 | 75..=77 => {
                let (kind, es, en) = match id {
                    67 => (AnnotationKind::Rectangle, "Rectángulo", "Rectangle"),
                    68 => (AnnotationKind::Circle, "Elipse", "Ellipse"),
                    75 => (AnnotationKind::Line, "Línea", "Line"),
                    76 => (AnnotationKind::Arrow, "Flecha", "Arrow"),
                    _ => (AnnotationKind::Ink, "Dibujo libre", "Freehand"),
                };
                self.activate_tool(kind, es, en);
                return;
            }
            69 => return,
            78 => {
                self.cancel_tool();
                return;
            }
            97..=99 => {
                self.insert_image_scale = match id {
                    97 => 0.15,
                    98 => 0.3,
                    _ => 0.45,
                };
                self.home_notice = Some(if self.english {
                    match id {
                        97 => "Image size: small".into(),
                        98 => "Image size: medium".into(),
                        _ => "Image size: large".into(),
                    }
                } else {
                    match id {
                        97 => "Tamaño de imagen: pequeño".into(),
                        98 => "Tamaño de imagen: mediano".into(),
                        _ => "Tamaño de imagen: grande".into(),
                    }
                });
                return;
            }
            90..=92 => {
                let size = match id {
                    90 => 12.0,
                    91 => 18.0,
                    _ => 24.0,
                };
                self.apply_text_style(TextStyleEdit::Size(size));
                self.home_notice = Some(if self.english {
                    format!("Text size: {:.0} pt", size)
                } else {
                    format!("Tamaño de texto: {:.0} pt", size)
                });
                return;
            }
            93..=96 => {
                let (color, es, en) = match id {
                    93 => (
                        AnnotationColor {
                            red: 20,
                            green: 20,
                            blue: 20,
                            alpha: 255,
                        },
                        "negro",
                        "black",
                    ),
                    94 => (
                        AnnotationColor {
                            red: 0,
                            green: 90,
                            blue: 200,
                            alpha: 255,
                        },
                        "azul",
                        "blue",
                    ),
                    95 => (
                        AnnotationColor {
                            red: 190,
                            green: 40,
                            blue: 40,
                            alpha: 255,
                        },
                        "rojo",
                        "red",
                    ),
                    _ => (
                        AnnotationColor {
                            red: 0,
                            green: 130,
                            blue: 70,
                            alpha: 255,
                        },
                        "verde",
                        "green",
                    ),
                };
                self.apply_text_style(TextStyleEdit::Color(color));
                self.home_notice = Some(if self.english {
                    format!("Text color: {en}")
                } else {
                    format!("Color de texto: {es}")
                });
                return;
            }
            350 => {
                self.list_form_fields();
                return;
            }
            354 => {
                if !self.form_fill && !self.content_edit_ready() {
                    return;
                }
                self.form_fill = !self.form_fill;
                self.edit_select = false;
                self.cancel_tool();
                self.form_fields.clear();
                self.form_owner = None;
                self.form_ticket = None;
                self.form_hover = None;
                self.form_focus = None;
                if self.form_fill {
                    self.request_form_fields();
                    self.home_notice = Some(if self.english {
                        "Form filling: click a field. Tab moves between fields; Esc leaves the field.".into()
                    } else {
                        "Relleno de formulario: haz clic en un campo. Tab cambia de campo; Esc sale del campo.".into()
                    });
                } else {
                    self.home_notice = Some(if self.english {
                        "Form filling off".into()
                    } else {
                        "Relleno de formulario desactivado".into()
                    });
                }
                if self.window != 0 {
                    // SAFETY: live main window; repaint cached page and overlays.
                    unsafe {
                        InvalidateRect(self.window, null(), 0);
                    }
                }
                return;
            }
            351..=353 => return,
            360 | 361 => return,
            370..=372 => return,
            320 => return,
            331 => return,
            380..=387 => return,
            321..=324 => {
                let format = match id {
                    321 => NumberFormat::Number,
                    322 => NumberFormat::PageNumber,
                    323 => NumberFormat::NumberOfTotal,
                    _ => NumberFormat::PageOfTotal,
                };
                self.send_numbering(format);
                return;
            }
            325..=330 => {
                self.numbering_position = Some(match id {
                    325 => MarkPosition::TopLeft,
                    326 => MarkPosition::TopCenter,
                    327 => MarkPosition::TopRight,
                    328 => MarkPosition::BottomLeft,
                    329 => MarkPosition::BottomCenter,
                    _ => MarkPosition::BottomRight,
                });
                self.home_notice = Some(if self.english {
                    "Page number position selected".into()
                } else {
                    "Posición de numeración seleccionada".into()
                });
                return;
            }
            310..=314 => {
                self.image_export_dpi = match id {
                    310 => 72,
                    311 => 96,
                    312 => 150,
                    313 => 300,
                    _ => 600,
                };
                self.home_notice = Some(if self.english {
                    format!("Image export DPI: {}", self.image_export_dpi)
                } else {
                    format!("DPI de exportación de imágenes: {}", self.image_export_dpi)
                });
                return;
            }
            84 => {
                self.annotation_bar = !self.annotation_bar;
                let visible = self.annotation_bar;
                self.home_notice = Some(if self.english {
                    if visible {
                        "Annotation bar shown".into()
                    } else {
                        "Annotation bar hidden".into()
                    }
                } else if visible {
                    "Barra de anotaciones visible".into()
                } else {
                    "Barra de anotaciones oculta".into()
                });
                return;
            }
            85 => {
                self.cancel_tool();
                if self.workspace_mode == WorkspaceMode::Edit {
                    self.edit_select = true;
                    self.text_insert = None;
                    self.image_insert = None;
                    self.insert_cursor = None;
                    if self.pending_objects.is_none() {
                        self.request_page_objects();
                    }
                    self.home_notice = Some(if self.english {
                        "Select object: click an object on the page".into()
                    } else {
                        "Seleccionar objeto: haz clic en un objeto de la página".into()
                    });
                } else {
                    self.home_notice = Some(if self.english {
                        "Select tool".into()
                    } else {
                        "Herramienta Seleccionar".into()
                    });
                }
                return;
            }
            205 => {
                if self.workspace_mode == WorkspaceMode::Annotate
                    && let Some(item) = self.selected_page_annotation()
                {
                    self.send_remove_annotation(item.page, item.index);
                } else {
                    self.delete_selected_object();
                }
                return;
            }
            81 => {
                self.annotation_width = 1.0;
                if let Some(item) = self.selected_page_annotation()
                    && (item.kind.is_stroke()
                        || matches!(
                            item.kind,
                            AnnotationKind::Rectangle | AnnotationKind::Circle
                        ))
                {
                    self.send_update_annotation(item.page, item.index, None, None, Some(1.0));
                    return;
                }
                self.home_notice = Some(if self.english {
                    "Stroke width: thin".into()
                } else {
                    "Grosor del trazo: fino".into()
                });
                return;
            }
            82 => {
                self.annotation_width = 3.0;
                if let Some(item) = self.selected_page_annotation()
                    && (item.kind.is_stroke()
                        || matches!(
                            item.kind,
                            AnnotationKind::Rectangle | AnnotationKind::Circle
                        ))
                {
                    self.send_update_annotation(item.page, item.index, None, None, Some(3.0));
                    return;
                }
                self.home_notice = Some(if self.english {
                    "Stroke width: medium".into()
                } else {
                    "Grosor del trazo: medio".into()
                });
                return;
            }
            83 => {
                self.annotation_width = 6.0;
                if let Some(item) = self.selected_page_annotation()
                    && (item.kind.is_stroke()
                        || matches!(
                            item.kind,
                            AnnotationKind::Rectangle | AnnotationKind::Circle
                        ))
                {
                    self.send_update_annotation(item.page, item.index, None, None, Some(6.0));
                    return;
                }
                self.home_notice = Some(if self.english {
                    "Stroke width: thick".into()
                } else {
                    "Grosor del trazo: grueso".into()
                });
                return;
            }
            70 => {
                self.set_annotation_color(AnnotationColor::YELLOW, "amarillo", "yellow");
                return;
            }
            71 => {
                self.set_annotation_color(AnnotationColor::GREEN, "verde", "green");
                return;
            }
            72 => {
                self.set_annotation_color(AnnotationColor::BLUE, "azul", "blue");
                return;
            }
            73 => {
                self.set_annotation_color(AnnotationColor::PINK, "rosa", "pink");
                return;
            }
            74 => {
                self.set_annotation_color(AnnotationColor::ORANGE, "naranja", "orange");
                return;
            }
            _ => {}
        }
        let Some(f) = &self.frame else { return };
        let page = if self.pending {
            self.requested_page
        } else {
            self.view.page
        };
        match id {
            2 if page > 0 && page < f.count => self.load(page - 1),
            3 if page + 1 < f.count => self.load(page + 1),
            1000.. if id - 1000 < f.count as usize => self.load((id - 1000) as u32),
            10 => self.view.offset = self.view.offset.saturating_sub(80),
            11 => self.view.offset = self.view.offset.saturating_add(80),
            12 => self.view.left = self.view.left.saturating_sub(80),
            13 => self.view.left = self.view.left.saturating_add(80),
            _ => {}
        }
    }
    fn tool_active(&self) -> bool {
        self.annotation_tool.is_some()
            || self.shape_start.is_some()
            || self.object_drag.is_some()
            || self.text_insert.is_some()
            || self.image_insert.is_some()
            || self.selecting
    }

    fn scroll_wheel(&mut self, command: usize, delta: i16, bounds: [i32; 4], dpi: i32) {
        let Some([_, _, _, height]) = self.page_rect(bounds, dpi) else {
            return;
        };
        let layout = self.layout(bounds, dpi);
        let max = (height + 2 * layout.dip(metrics::PAGE_PADDING)
            - (layout.canvas[3] - layout.canvas[1]))
            .max(0);
        let offset = self.view.offset.clamp(0, max);
        if !self.pending
            && !self.tool_active()
            && ((command == 10 && offset == 0) || (command == 11 && offset == max))
        {
            if self.wheel_edge.signum() != delta.signum() {
                self.wheel_edge = 0;
            }
            self.wheel_edge = self.wheel_edge.saturating_add(delta);
            if self.wheel_edge.unsigned_abs() >= 120 {
                self.wheel_edge = 0;
                self.command(if command == 10 { 2 } else { 3 });
            }
        } else {
            self.wheel_edge = 0;
            let distance = i32::from(delta) * layout.dip(64) / 120;
            let distance = if distance == 0 {
                i32::from(delta.signum())
            } else {
                distance
            };
            self.view.offset = (offset - distance).clamp(0, max);
        }
    }

    fn paint_thumbnail_rail(
        &self,
        dc: H,
        layout: &chrome::Layout,
        pane_focused: bool,
        dirty_y: std::ops::Range<i32>,
    ) {
        let [right, top, _, bottom] = layout.canvas;
        let colors = self.colors;
        let gap = layout.dip(metrics::PAGE_PADDING);
        chrome::fill(dc, [0, top, right, bottom], colors.panel);
        chrome::fill(dc, [right - 1, top, right, bottom], colors.border);
        let pages = self.rail_pages(layout);
        let heading_bottom = top + layout.dip(metrics::PANEL_HEADING);
        if dirty_y.start < heading_bottom {
            chrome::label(
                dc,
                [gap, top, right - gap, heading_bottom],
                if self.english { "Pages" } else { "Páginas" },
                colors.text,
                0x24,
            );
            if pane_focused && self.rail_focus && !pages.contains(&self.view.page) {
                let focus = [gap, top + 2, right - gap, heading_bottom - 2];
                // SAFETY: the DC and focus rectangle are valid during painting.
                unsafe { DrawFocusRect(dc, &focus) };
            }
        }
        for page in pages {
            let rect = layout.thumbnail((page - self.rail_first) as usize);
            if rect[3] <= dirty_y.start || rect[1] >= dirty_y.end {
                continue;
            }
            let selected = page == self.view.page;
            if selected {
                chrome::fill(dc, rect, colors.selection);
                chrome::fill(
                    dc,
                    [
                        rect[0],
                        rect[1],
                        rect[0] + layout.dip(metrics::GRID),
                        rect[3],
                    ],
                    colors.accent,
                );
            }
            let inset = layout.dip(metrics::THUMB_PADDING);
            let label_height = layout.dip(metrics::THUMB_LABEL_HEIGHT);
            let preview = [
                rect[0] + inset,
                rect[1] + inset,
                rect[2] - inset,
                rect[3] - label_height,
            ];
            if let Some((_, Some(frame))) = self.thumbs.iter().find(|(cached, _)| *cached == page) {
                let (w, h) = scale(
                    frame.width,
                    frame.height,
                    preview[2] - preview[0],
                    preview[3] - preview[1],
                    0,
                );
                chrome::bitmap(dc, frame, (rect[0] + rect[2] - w) / 2, preview[1], w, h);
            } else {
                chrome::fill(dc, preview, colors.canvas);
            }
            chrome::label(
                dc,
                [rect[0], rect[3] - label_height, rect[2], rect[3]],
                &(page + 1).to_string(),
                if selected {
                    colors.selection_text
                } else {
                    colors.text
                },
                0x25,
            );
            if pane_focused && self.rail_focus && selected {
                let focus = [
                    rect[0] + layout.dip(metrics::GRID),
                    rect[1] + 2,
                    rect[2] - 2,
                    rect[3] - 2,
                ];
                // SAFETY: the DC and focus rectangle are valid during painting.
                unsafe { DrawFocusRect(dc, &focus) };
            }
        }
    }

    fn paint(&mut self, dc: H, r: [i32; 4], dirty: [i32; 4], dpi: i32, pane_focused: bool) -> bool {
        let mut painted = false;
        let layout = self.layout(r, dpi);
        let [x0, y0, x1, y1] = layout.canvas;
        if self.frame.is_some()
            && !self.showing_home()
            && x0 > 0
            && dirty[0] >= 0
            && dirty[1] >= y0
            && dirty[2] <= x0
            && dirty[3] <= y1
        {
            self.paint_thumbnail_rail(dc, &layout, pane_focused, dirty[1]..dirty[3]);
            return false;
        }
        let colors = self.colors;
        chrome::fill(dc, r, colors.surface);
        if self.showing_home() || self.effective == Effective::HighContrast {
            chrome::fill(dc, layout.canvas, colors.canvas);
        } else {
            chrome::dotted_canvas(dc, layout.canvas, colors, dpi);
        }
        toolbar::separators(dc, &self.controls, r[2], dpi, colors.border);
        if let Some(frame) = &self.frame {
            let start =
                toolbar::end(&self.controls, r[2], dpi) + layout.dip(metrics::TOOLBAR_STATUS_GAP);
            let end = start + layout.dip(metrics::TOOLBAR_STATUS_WIDTH);
            if end <= r[2] {
                let zoom = (self
                    .page_size(
                        frame,
                        x1 - x0 - 2 * layout.dip(metrics::PAGE_PADDING),
                        y1 - y0 - 2 * layout.dip(metrics::PAGE_PADDING),
                    )
                    .0
                    * 100)
                    / self.zoom_base(frame);
                chrome::label(
                    dc,
                    [start, 0, end, layout.dip(metrics::TOOLBAR_HEIGHT)],
                    &format!("{}/{}   {:>2}%", self.view.page + 1, frame.count, zoom),
                    colors.secondary_text,
                    0x25,
                );
            }
        }
        if self.bar_visible() {
            let bar_top = chrome::Layout::context_top(r[3], dpi, true);
            let bar_bottom = chrome::Layout::context_top(r[3], dpi, false);
            chrome::fill(dc, [0, bar_top, x1, bar_bottom], colors.canvas);
            let width = if self.workspace_mode == WorkspaceMode::Edit {
                editbar::preferred_width(&self.edit_controls, dpi)
            } else {
                annotationbar::preferred_width(&self.annotation_controls, dpi)
            }
            .min(x1);
            let left = (x1 - width) / 2;
            let radius = layout.dip(20);
            chrome::rounded(
                dc,
                [left, bar_top, left + width, bar_bottom],
                colors.border,
                radius,
            );
            chrome::rounded(
                dc,
                [left + 1, bar_top + 1, left + width - 1, bar_bottom - 1],
                colors.panel,
                radius,
            );

            match self.workspace_mode {
                WorkspaceMode::Annotate => annotationbar::separators(
                    dc,
                    &self.annotation_controls,
                    r[2],
                    bar_top,
                    dpi,
                    colors.border,
                ),
                WorkspaceMode::Edit => {
                    editbar::separators(dc, &self.edit_controls, r[2], bar_top, dpi, colors.border)
                }
                WorkspaceMode::Reading => {}
            }
        }
        chrome::fill(dc, [0, y0.saturating_sub(1), x1, y0], colors.border);
        chrome::fill(dc, [0, y1, x1, (y1 + 1).min(r[3])], colors.border);
        let gap = layout.dip(metrics::PAGE_PADDING);
        if self.showing_home() {
            home::paint(
                dc,
                layout.canvas,
                dpi,
                colors,
                self.english,
                self.history.entries.len(),
                self.home_notice.as_deref(),
            );
        } else if let Some(f) = &self.frame {
            let (w, h) = self.page_size(f, x1 - x0 - 2 * gap, y1 - y0 - 2 * gap);
            self.view.offset = self.view.offset.clamp(0, (h + 2 * gap - (y1 - y0)).max(0));
            self.view.left = self.view.left.clamp(0, (w + 2 * gap - (x1 - x0)).max(0));
            let x = x0 + ((x1 - x0 - w) / 2).max(gap) - self.view.left;
            let y = y0 + ((y1 - y0 - h) / 2).max(gap) - self.view.offset;
            // SAFETY: painting DC is live and SaveDC/RestoreDC bound the clip.
            unsafe {
                let saved = SaveDC(dc);
                if saved != 0 {
                    IntersectClipRect(dc, x0, y0, x1, y1);
                    chrome::fill(dc, [x - 1, y - 1, x + w + 1, y + h + 1], colors.border);
                    painted = chrome::bitmap(dc, f, x, y, w, h);
                    if painted {
                        if self.form_fields_current() {
                            paint_form_fields(
                                dc,
                                [x, y, w, h],
                                &self.form_fields,
                                self.form_hover,
                                self.form_focus,
                                colors,
                                dpi,
                            );
                        }
                        paint_text_overlays(
                            dc,
                            self.page_text.as_deref(),
                            self.view.page,
                            &self.search_matches,
                            self.search_active,
                            self.selection,
                            [x, y, w, h],
                            colors,
                        );
                        if self.shape_start.is_some() {
                            paint_annotation_preview(
                                dc,
                                self.annotation_tool,
                                self.shape_start,
                                self.shape_current,
                                &self.shape_points,
                                self.stroke_width(),
                                self.annotation_color.unwrap_or(AnnotationColor::YELLOW),
                                [x, y, w, h],
                                dpi,
                            );
                        }
                        if let (Some(text), Some(cursor)) =
                            (self.text_insert.as_deref(), self.insert_cursor)
                        {
                            let (size, cursor) = if self.signature_text_pending {
                                self.signature_placement(text, cursor)
                                    .unwrap_or((self.insert_text_size(), cursor))
                            } else {
                                (self.insert_text_size(), cursor)
                            };
                            paint_text_insert_preview(
                                dc,
                                text,
                                (
                                    self.insert_text_font,
                                    (f64::from(size) * f64::from(h) / self.document_size(f).1)
                                        .round()
                                        .clamp(1.0, 512.0)
                                        as i32,
                                ),
                                self.insert_text_color(),
                                cursor,
                                [x, y, w, h],
                            );
                        }
                        if let (Some(image), Some(cursor)) =
                            (&self.image_insert, self.insert_cursor)
                        {
                            paint_image_insert_preview(
                                dc,
                                image,
                                self.image_placement(cursor),
                                [x, y, w, h],
                                colors.selection_marker,
                            );
                        }
                        let page = [x, y, w, h];
                        if let Some((drag, layers)) = self.annotation_visual() {
                            self.paint_annotation_drag(dc, page, dpi, drag, layers);
                        } else if self.workspace_mode == WorkspaceMode::Annotate
                            && self.annotation_tool.is_none()
                            && let Some(item) = self.selected_page_annotation()
                        {
                            self.paint_annotation_selection(
                                dc,
                                objects::rect_screen(page, item.rect),
                                item.kind,
                                dpi,
                            );
                        }
                        if self.edit_select_active() {
                            let preview = self.object_preview();
                            let selected = self
                                .selected_object
                                .as_ref()
                                .filter(|object| self.object_is_current(object));
                            if let Some(object) = selected {
                                let scaling = self
                                    .object_drag
                                    .as_ref()
                                    .is_some_and(|drag| drag.mode == ObjectDragMode::Scale);
                                let dragging = self.object_drag.is_some();
                                let label = objects::selection_label(
                                    object,
                                    preview,
                                    scaling,
                                    dragging,
                                    self.english,
                                );
                                if let Some(drag) = &self.object_drag {
                                    self.paint_object_drag(
                                        dc,
                                        [x, y, w, h],
                                        drag,
                                        preview.unwrap_or(object.bounds),
                                    );
                                } else {
                                    objects::paint_selection(
                                        dc,
                                        [x, y, w, h],
                                        object,
                                        preview,
                                        colors,
                                        dpi,
                                        &label,
                                        dragging,
                                    );
                                    let lines =
                                        objects::property_lines(object, preview, self.english);
                                    objects::paint_properties(
                                        dc,
                                        layout.canvas,
                                        &lines,
                                        colors,
                                        dpi,
                                        self.english,
                                    );
                                }
                            }
                        }
                    }
                    RestoreDC(dc, saved);
                }
            }
            if self.search_open {
                let bar = searchbar::rect(layout.canvas, dpi);
                searchbar::paint(dc, bar, colors);
            }
            if x0 > 0 {
                self.paint_thumbnail_rail(dc, &layout, pane_focused, y0..y1);
            }
        }
        let workspace_notice = (!self.showing_home()
            && self.workspace_mode != WorkspaceMode::Reading
            && self.home_notice.is_none())
        .then(|| self.editing_unavailable(self.workspace_mode == WorkspaceMode::Annotate))
        .flatten();
        let message = if self.showing_home() {
            if self.english {
                "Local processing"
            } else {
                "Procesamiento local"
            }
            .into()
        } else if let Some((done, total)) = self.export_progress {
            if self.export_images {
                if self.english {
                    format!("Exporting images… {done}/{total}")
                } else {
                    format!("Exportando imágenes… {done}/{total}")
                }
            } else if self.english {
                format!("Exporting text… {done}/{total}")
            } else {
                format!("Exportando texto… {done}/{total}")
            }
        } else if let Some(notice) = &self.home_notice {
            notice.clone()
        } else if self.pending && !self.refining_raster {
            if self.english {
                "Rendering…".into()
            } else {
                "Renderizando…".into()
            }
        } else if let Some(error) = &self.view.error {
            format!(
                "{} · {error}",
                if self.english {
                    "Error opening PDF"
                } else {
                    "Error al abrir PDF"
                }
            )
        } else if let Some(notice) = workspace_notice.or_else(|| self.backend_fallback_message()) {
            notice
        } else if let Some(frame) = &self.frame {
            format!(
                "{} {} / {}   ·   {} %",
                if self.english { "Page" } else { "Página" },
                self.view.page + 1,
                frame.count,
                self.page_size(frame, x1 - x0 - 2 * gap, y1 - y0 - 2 * gap)
                    .0
                    .saturating_mul(100)
                    / self.zoom_base(frame)
            )
        } else {
            String::new()
        };
        chrome::label(
            dc,
            [
                gap,
                chrome::Layout::context_top(r[3], dpi, false),
                r[2] - gap,
                r[3],
            ],
            &message,
            colors.secondary_text,
            0x8024,
        );
        painted
    }
}
fn select(h: H) -> Option<PathBuf> {
    let mut buf = vec![0u16; 32768];
    let filter = wide("PDF\0*.pdf\0");
    // SAFETY: the dialog receives the actual writable capacity in UTF-16 units.
    unsafe {
        let mut o = Open {
            size: size_of::<Open>() as u32,
            owner: h,
            file: buf.as_mut_ptr(),
            max: buf.len() as u32,
            filter: filter.as_ptr(),
            flags: 0x180c,
            ..Default::default()
        };
        if GetOpenFileNameW(&mut o) == 0 {
            return None;
        }
    }
    Some(OsString::from_wide(&buf[..buf.iter().position(|x| *x == 0)?]).into())
}

fn take_dropped(drop: H) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    // SAFETY: HDROP is valid for this WM_DROPFILES dispatch and DragFinish releases it.
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
        for index in 0..count {
            let length = DragQueryFileW(drop, index, null_mut(), 0);
            if length == 0 {
                continue;
            }
            let mut buf = vec![0u16; length as usize + 1];
            let written = DragQueryFileW(drop, index, buf.as_mut_ptr(), buf.len() as u32);
            if written > 0 {
                paths.push(PathBuf::from(OsString::from_wide(&buf[..written as usize])));
            }
        }
        DragFinish(drop);
    }
    paths
}

fn sync_home(window: H, r: [i32; 4], dpi: i32) {
    let (visible, english, entries) =
        APP.with_borrow(|a| (a.showing_home(), a.english, a.history.entries.clone()));
    home::sync(window, r[2], r[3], dpi, visible, &entries, english);
}
fn sync_tabbar(window: H, width: i32, dpi: i32) {
    let (items, active, english) = APP.with_borrow(|a| {
        (
            a.tabs
                .items
                .iter()
                .map(|tab| {
                    let dirty = a.tab_states.get(&tab.id).is_some_and(|state| state.dirty);
                    (tab.id, tab.path.clone(), dirty)
                })
                .collect::<Vec<_>>(),
            a.tabs.active,
            a.english,
        )
    });
    let old_tip = tabbar::tip_handle();
    tabbar::sync(window, width, dpi, items, active, english);
    let tip = tabbar::tip_handle();
    if tip != old_tip {
        theme::tooltip(tip, APP.with_borrow(|a| a.colors));
    }
}

fn apply_theme(window: H, force: bool) {
    let (preference, menu, toolbar_tip, annotation_tip, edit_tip) = APP.with_borrow(|a| {
        (
            a.preference,
            a.theme_menu,
            a.toolbar_tooltip,
            a.annotation_tooltip,
            a.edit_tooltip,
        )
    });
    let (effective, colors) = theme::current(preference);
    let changed = APP.with_borrow_mut(|a| {
        let changed = a.effective != effective || a.colors != colors;
        a.effective = effective;
        a.colors = colors;
        changed
    });
    PALETTE.set(colors);
    // SAFETY: the handle belongs to our menu; commands are defined in Preference.
    unsafe {
        if menu != 0 {
            CheckMenuRadioItem(menu, 30, 32, preference.command(), 0);
        }
    }
    if force || changed {
        theme::caption(window, effective, colors);
        let mut brush = APP.with_borrow_mut(|a| std::mem::take(&mut a.menu_brush));
        chrome::theme_menu_bar(window, colors.surface, &mut brush);
        APP.with_borrow_mut(|a| a.menu_brush = brush);
        theme::tooltip(toolbar_tip, colors);
        theme::tooltip(annotation_tip, colors);
        theme::tooltip(edit_tip, colors);
        theme::tooltip(tabbar::tip_handle(), colors);
        let panels = APP.with_borrow(|a| {
            [
                a.organizer.as_ref().map(|org| org.hwnd),
                a.comments_hwnd,
                a.combine.as_ref().map(|tool| tool.hwnd),
                a.divide.as_ref().map(|tool| tool.hwnd),
            ]
        });
        for panel in panels.into_iter().flatten().filter(|&panel| panel != 0) {
            theme::caption(panel, effective, colors);
            // SAFETY: each panel belongs to this UI thread.
            unsafe {
                RedrawWindow(panel, null(), 0, 0x81);
            }
        }
        // SAFETY: invalidate the live window and its children without altering focus or layout.
        unsafe {
            RedrawWindow(window, null(), 0, 0x81);
        }
    }
}

fn more_tools_label(english: bool) -> &'static str {
    if english {
        "More tools"
    } else {
        "Más herramientas"
    }
}

fn apply_language(window: H, preference: language::Preference) -> std::io::Result<()> {
    let english = preference.english();
    if APP.with_borrow(|a| a.language == preference && a.english == english) {
        return Ok(());
    }
    let (menu, theme_menu) = chrome::menu(english, preference)?;
    chrome::replace_menu(window, menu)?;
    let changed = APP.with_borrow_mut(|a| {
        a.language = preference;
        a.theme_menu = theme_menu;
        let changed = a.english != english;
        if changed {
            if a.home_notice.as_deref() == Some(opening_label(a.english)) {
                a.home_notice = Some(opening_label(english).into());
            } else {
                a.home_notice = None;
            }
            a.english = english;
        }
        changed
    });
    if !changed {
        apply_theme(window, true);
        // SAFETY: query geometry of the live reader window.
        let mut rect = [0; 4];
        unsafe {
            GetClientRect(window, &mut rect);
        }
        sync_annotation_bar(window, rect, dpi_of(window));
        return Ok(());
    }

    let (controls, annotations, edits, search, annotation_overflow, edit_overflow, old_tips) = APP
        .with_borrow(|a| {
            (
                a.controls.clone(),
                a.annotation_controls.clone(),
                a.edit_controls.clone(),
                a.search_controls,
                a.annotation_overflow,
                a.edit_overflow,
                [a.toolbar_tooltip, a.annotation_tooltip, a.edit_tooltip],
            )
        });
    toolbar::localize(&controls, english);
    annotationbar::localize(&annotations, english);
    editbar::localize(&edits, english);
    searchbar::localize(&search, english);
    let labels = if english {
        ["Read", "Annotate", "Edit PDF"]
    } else {
        ["Lectura", "Anotaciones", "Editar PDF"]
    };
    let mut rect = [0; 4];
    // SAFETY: all handles belong to this UI thread and window texts are copied.
    let instance = unsafe {
        for (command, label) in (51..=53).zip(labels) {
            SetWindowTextW(GetDlgItem(window, command), wide(label).as_ptr());
        }
        for tip in old_tips.into_iter().filter(|&tip| tip != 0) {
            DestroyWindow(tip);
        }
        GetClientRect(window, &mut rect);
        GetModuleHandleW(null())
    };
    let toolbar_tip = toolbar::attach_tooltips(window, instance, &controls, english);
    let annotation_tip = annotationbar::attach_tooltips(
        window,
        instance,
        &annotations,
        annotation_overflow,
        english,
    );
    let edit_tip = editbar::attach_tooltips(window, instance, &edits, english);
    let more = more_tools_label(english);
    toolbar::set_caption(annotation_overflow, more);
    toolbar::set_caption(edit_overflow, more);
    overflow::attach_tooltip(window, edit_tip, edit_overflow, more);
    let (comments, organizer, title) = APP.with_borrow_mut(|a| {
        a.toolbar_tooltip = toolbar_tip;
        a.annotation_tooltip = annotation_tip;
        a.edit_tooltip = edit_tip;
        a.update_search_status();
        let organizer = a.organizer.as_mut().map(|organizer| {
            organizer.english = english;
            organizer.notice = None;
            (organizer.hwnd, organizer.title())
        });
        (a.comments_hwnd, organizer, a.title())
    });
    apply_theme(window, true);
    let dpi = dpi_of(window);
    sync_tabbar(window, rect[2], dpi);
    sync_home(window, rect, dpi);
    sync_searchbar(window, rect, dpi);
    sync_annotation_bar(window, rect, dpi);
    // SAFETY: the reader and its modeless panels are owned by this UI thread.
    unsafe {
        SetWindowTextW(window, wide(&title).as_ptr());
        if let Some((panel, title)) = organizer {
            SetWindowTextW(panel, wide(&title).as_ptr());
            InvalidateRect(panel, null(), 0);
        }
        if let Some(panel) = comments {
            SetWindowTextW(panel, wide(comments_title(english)).as_ptr());
            for (command, label) in comments_button_labels(english) {
                SetWindowTextW(GetDlgItem(panel, command), wide(label).as_ptr());
            }
        }
    }
    APP.with_borrow_mut(|a| a.refresh_comments());
    Ok(())
}

fn choose_pdf_save_path(
    window: H,
    english: bool,
    default_name: &str,
    initial_dir: Option<&std::path::Path>,
) -> Option<PathBuf> {
    let mut buffer = vec![0u16; 1024];
    for (slot, unit) in buffer.iter_mut().zip(default_name.encode_utf16()) {
        *slot = unit;
    }
    let filter = wide("PDF (*.pdf)\0*.pdf\0All files (*.*)\0*.*\0\0");
    let extension = wide("pdf");
    let title = wide(if english {
        "Save PDF copy"
    } else {
        "Guardar copia PDF"
    });
    let directory = initial_dir
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| wide(&dir.to_string_lossy()));
    // SAFETY: all strings are NUL-terminated and buffer is writable for its declared capacity.
    let mut dialog = Open {
        size: size_of::<Open>() as u32,
        owner: window,
        file: buffer.as_mut_ptr(),
        max: buffer.len() as u32,
        filter: filter.as_ptr(),
        dir: directory.as_ref().map_or(0, |dir| dir.as_ptr() as H),
        title: title.as_ptr() as H,
        ext: 1,
        default_ext: extension.as_ptr() as H,
        flags: 0x80A06,
        ..Default::default()
    };
    let accepted = unsafe { GetSaveFileNameW(&mut dialog) != 0 };
    if !accepted {
        return None;
    }
    let length = buffer.iter().position(|unit| *unit == 0)?;
    Some(OsString::from_wide(&buffer[..length]).into())
}

fn start_save_for_close(window: H, id: DocId, close: PendingClose) {
    let Some((english, path)) = APP.with_borrow(|a| {
        a.tabs
            .items
            .iter()
            .find(|tab| tab.id == id)
            .map(|tab| (a.english, tab.path.clone()))
    }) else {
        return;
    };
    let stem = path
        .file_stem()
        .map_or_else(|| "documento".into(), |s| s.to_string_lossy().into_owned());
    let name = format!("{stem}-editado.pdf");
    let Some(destination) = choose_pdf_save_path(window, english, &name, path.parent()) else {
        return;
    };
    APP.with_borrow_mut(|a| {
        let protected: Vec<PathBuf> = a.tabs.items.iter().map(|tab| tab.path.clone()).collect();
        let generation = a.generation;
        let request = a.next_request();
        let ticket = Ticket {
            document: id,
            generation,
            request,
        };
        if let Some(jobs) = &a.jobs {
            let sent = jobs
                .send(Request::SaveAsCopy {
                    id: ticket,
                    path,
                    destination,
                    overwrite: true,
                    protected,
                    cancel: Cancellation::default(),
                })
                .is_ok();
            if sent {
                a.pending_save = Some((ticket, close));
            } else {
                a.home_notice = Some(if english {
                    "Could not start the save: worker unavailable".into()
                } else {
                    "No se pudo iniciar el guardado: trabajador no disponible".into()
                });
            }
        }
    });
}

fn request_close_tab(window: H, id: DocId) {
    let (dirty, english) = APP.with_borrow(|a| {
        (
            a.tab_states.get(&id).is_some_and(|state| state.dirty),
            a.english,
        )
    });
    if !dirty {
        APP.with_borrow_mut(|a| a.close_tab(id));
        return;
    }
    let name = APP.with_borrow(|a| {
        a.tabs
            .items
            .iter()
            .find(|tab| tab.id == id)
            .and_then(|tab| tab.path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
    });
    let message = if english {
        format!(
            "Unsaved changes in {}",
            name.as_deref().unwrap_or("this document")
        )
    } else {
        format!(
            "Cambios sin guardar en {}",
            name.as_deref().unwrap_or("este documento")
        )
    };
    let answer = confirm_changes(window, &message, english);
    match answer {
        6 => start_save_for_close(window, id, PendingClose::Tab(id)),
        7 => APP.with_borrow_mut(|a| a.close_tab(id)),
        _ => {}
    }
}

fn open_organizer_window(main_window: H) {
    let existing = APP.with_borrow(|a| a.organizer.as_ref().map(|o| (o.hwnd, o.document)));
    let info = APP.with_borrow(|a| {
        let id = a.tabs.active?;
        let path = a.tabs.path()?.to_path_buf();
        if !a.command_available(22) {
            return None;
        }
        Some((id, path, a.english, a.jobs.clone()))
    });
    let Some((document, path, english, jobs)) = info else {
        return;
    };
    if let Some((hwnd, doc)) = existing {
        if doc == document {
            // SAFETY: organizer window belongs to this UI thread.
            unsafe {
                // SAFETY: accept PDF files dropped onto the organizer window.
                DragAcceptFiles(hwnd, 1);
                ShowWindow(hwnd, 5);
                SetFocus(hwnd);
            }
            return;
        }
        // SAFETY: owned organizer window of this thread; closing keeps its edits.
        unsafe {
            DestroyWindow(hwnd);
        }
    }
    // SAFETY: the class was registered at startup and lives for the process.
    let bounds = fit_window(main_window, 0x00CF0000, 0, 1024, 720, None);
    let hwnd = unsafe {
        app_popup(
            main_window,
            "RSPDFOrganizer",
            if english {
                "Organize pages"
            } else {
                "Organizar páginas"
            },
            0x00CF0000,
            bounds,
            null_mut(),
        )
    };
    if hwnd == 0 {
        APP.with_borrow_mut(|a| {
            a.home_notice = Some(if english {
                "Could not open the page organizer".into()
            } else {
                "No se pudo abrir el organizador de páginas".into()
            });
        });
        return;
    }
    let org = organizer::Organizer::new(document, path.clone(), path, hwnd, english, jobs.as_ref());
    let title = org.title();
    APP.with_borrow_mut(|a| {
        a.organizer = Some(org);
        a.tabs_dirty = true;
    });
    let (effective, colors) = APP.with_borrow(|a| (a.effective, a.colors));
    theme::caption(hwnd, effective, colors);
    // SAFETY: window is live and owned by this UI thread.
    unsafe {
        SetWindowTextW(hwnd, wide(&title).as_ptr());
        ShowWindow(hwnd, 5);
        UpdateWindow(hwnd);
        SetFocus(hwnd);
    }
}

fn organizer_import(hwnd: H) {
    let Some(path) = select(hwnd) else {
        return;
    };
    let jobs = APP.with_borrow(|a| a.jobs.clone());
    APP.with_borrow_mut(|a| {
        if let Some(org) = a.organizer.as_mut() {
            org.import_from(path, jobs.as_ref());
        }
    });
    // SAFETY: organizer window is live on this UI thread.
    unsafe {
        InvalidateRect(hwnd, null(), 0);
    }
}

fn organizer_extract(hwnd: H) {
    let info = APP.with_borrow(|a| {
        a.organizer
            .as_ref()
            .map(|organizer| (organizer.english, organizer.path.clone()))
    });
    let Some((english, path)) = info else {
        return;
    };
    let stem = path
        .file_stem()
        .map_or_else(|| "documento".into(), |s| s.to_string_lossy().into_owned());
    let name = format!("{stem}-paginas.pdf");
    let Some(destination) = choose_pdf_save_path(hwnd, english, &name, path.parent()) else {
        return;
    };
    let jobs = APP.with_borrow(|a| a.jobs.clone());
    APP.with_borrow_mut(|a| {
        let mut protected: Vec<PathBuf> = a.tabs.items.iter().map(|tab| tab.path.clone()).collect();
        if let Some(org) = &a.organizer {
            protected.push(org.original.clone());
        }
        if let Some(org) = a.organizer.as_mut() {
            org.extract_to(destination, protected, jobs.as_ref());
        }
    });
    // SAFETY: organizer window is live on this UI thread.
    unsafe {
        InvalidateRect(hwnd, null(), 0);
    }
}

fn organizer_save_as(hwnd: H) {
    let info = APP.with_borrow(|a| {
        a.organizer
            .as_ref()
            .map(|organizer| (organizer.english, organizer.path.clone()))
    });
    let Some((english, path)) = info else {
        return;
    };
    let stem = path
        .file_stem()
        .map_or_else(|| "documento".into(), |s| s.to_string_lossy().into_owned());
    let name = format!("{stem}-organizado.pdf");
    let Some(destination) = choose_pdf_save_path(hwnd, english, &name, path.parent()) else {
        return;
    };
    let jobs = APP.with_borrow(|a| a.jobs.clone());
    APP.with_borrow_mut(|a| {
        let mut protected: Vec<PathBuf> = a.tabs.items.iter().map(|tab| tab.path.clone()).collect();
        if let Some(org) = &a.organizer {
            protected.push(org.original.clone());
        }
        if let Some(org) = a.organizer.as_mut() {
            org.save_to(destination, protected, jobs.as_ref());
        }
    });
    // SAFETY: organizer window is live on this UI thread.
    unsafe {
        InvalidateRect(hwnd, null(), 0);
    }
}

// ABI-identical declarations to the ones in tabbar; pointers are equivalent.
#[allow(clashing_extern_declarations)]
#[link(name = "user32")]
unsafe extern "system" {
    fn TrackPopupMenu(
        menu: H,
        flags: u32,
        x: i32,
        y: i32,
        reserved: i32,
        window: H,
        rect: *const std::ffi::c_void,
    ) -> i32;
    fn GetCursorPos(point: *mut [i32; 2]) -> i32;
}
#[link(name = "shell32")]
unsafe extern "system" {
    fn DragAcceptFiles(window: H, accept: i32);
}

fn organizer_perform(h: H, action: organizer::Action) {
    if !matches!(action, organizer::Action::Close) && !APP.with_borrow(Reader::document_ready) {
        return;
    }
    let enabled = APP.with_borrow(|a| {
        a.organizer
            .as_ref()
            .filter(|o| o.hwnd == h)
            .is_some_and(|o| o.enabled(action))
    });
    if !enabled {
        return;
    }
    match action {
        organizer::Action::Close => {
            // SAFETY: owned window of this UI thread.
            unsafe {
                DestroyWindow(h);
            }
        }
        organizer::Action::Import => organizer_import(h),
        organizer::Action::Extract => organizer_extract(h),
        organizer::Action::SaveAs => organizer_save_as(h),
        other => {
            let jobs = APP.with_borrow(|a| a.jobs.clone());
            APP.with_borrow_mut(|a| {
                if let Some(org) = a.organizer.as_mut().filter(|o| o.hwnd == h) {
                    org.command(other, jobs.as_ref());
                }
            });
            // SAFETY: organizer window is live.
            unsafe {
                InvalidateRect(h, null(), 0);
            }
        }
    }
}

fn organizer_context_menu(h: H, x: i32, y: i32) {
    let english = APP.with_borrow(|a| a.english);
    let menu = unsafe { CreatePopupMenu() };
    if menu == 0 {
        return;
    }
    let entries: [(usize, &str, &str); 16] = [
        (301, "Insertar página", "Insert page"),
        (302, "Duplicar", "Duplicate"),
        (303, "Eliminar", "Delete"),
        (304, "Rotar izquierda", "Rotate left"),
        (305, "Rotar derecha", "Rotate right"),
        (306, "Importar PDF…", "Import PDF…"),
        (307, "Extraer selección…", "Extract selection…"),
        (0, "", ""),
        (312, "Seleccionar todo\tCtrl+A", "Select all\tCtrl+A"),
        (313, "Deseleccionar\tCtrl+D", "Deselect\tCtrl+D"),
        (
            314,
            "Invertir selección\tCtrl+Mayús+A",
            "Invert selection\tCtrl+Shift+A",
        ),
        (0, "", ""),
        (308, "Deshacer\tCtrl+Z", "Undo\tCtrl+Z"),
        (309, "Rehacer\tCtrl+Y", "Redo\tCtrl+Y"),
        (310, "Guardar como…\tCtrl+S", "Save as…\tCtrl+S"),
        (311, "Cerrar", "Close"),
    ];
    // SAFETY: Windows copies labels during AppendMenuW; menu is destroyed below.
    unsafe {
        for (id, es, en) in entries {
            if id == 0 {
                AppendMenuW(menu, 0x800, 0, wide("").as_ptr());
            } else {
                AppendMenuW(menu, 0, id, wide(if english { en } else { es }).as_ptr());
            }
        }
        AppendMenuW(menu, 0x800, 0, wide("").as_ptr());
        AppendMenuW(
            menu,
            0,
            315,
            wide(if english {
                "Combine PDFs…"
            } else {
                "Combinar PDFs…"
            })
            .as_ptr(),
        );
        AppendMenuW(
            menu,
            0,
            316,
            wide(if english {
                "Divide document…"
            } else {
                "Dividir documento…"
            })
            .as_ptr(),
        );
        let command = TrackPopupMenu(menu, 0x102, x, y, 0, h, std::ptr::null());
        DestroyMenu(menu);
        match command {
            301 => organizer_perform(h, organizer::Action::Insert),
            302 => organizer_perform(h, organizer::Action::Duplicate),
            303 => organizer_perform(h, organizer::Action::Delete),
            304 => organizer_perform(h, organizer::Action::RotateLeft),
            305 => organizer_perform(h, organizer::Action::RotateRight),
            306 => organizer_perform(h, organizer::Action::Import),
            307 => organizer_perform(h, organizer::Action::Extract),
            308 => organizer_perform(h, organizer::Action::Undo),
            309 => organizer_perform(h, organizer::Action::Redo),
            310 => organizer_perform(h, organizer::Action::SaveAs),
            311 => organizer_perform(h, organizer::Action::Close),
            312 => {
                APP.with_borrow_mut(|a| {
                    if let Some(org) = a.organizer.as_mut().filter(|o| o.hwnd == h) {
                        org.select_all();
                    }
                });
                InvalidateRect(h, null(), 0);
            }
            313 => {
                APP.with_borrow_mut(|a| {
                    if let Some(org) = a.organizer.as_mut().filter(|o| o.hwnd == h) {
                        org.deselect_all();
                    }
                });
                InvalidateRect(h, null(), 0);
            }
            314 => {
                APP.with_borrow_mut(|a| {
                    if let Some(org) = a.organizer.as_mut().filter(|o| o.hwnd == h) {
                        org.invert_selection();
                    }
                });
                InvalidateRect(h, null(), 0);
            }
            315 => tools::open_combine(h, english),
            316 => {
                let info = APP.with_borrow(|a| {
                    let org = a.organizer.as_ref().filter(|o| o.hwnd == h)?;
                    Some((
                        org.document,
                        org.path.clone(),
                        org.pages.len() as u32,
                        a.english,
                    ))
                });
                if let Some((document, path, count, english)) = info
                    && count > 0
                {
                    tools::open_divide(h, document, path, count, english);
                }
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn organizer_handle(h: H, id: u32, w: usize, l: H) -> H {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetTimer(window: H, id: usize, interval: u32, callback: H) -> usize;
        fn KillTimer(window: H, id: usize) -> i32;
    }
    if matches!(id, 0x100 | 0x201 | 0x205 | 0x20a | 0x233)
        && !APP.with_borrow(Reader::document_ready)
    {
        if id == 0x233 {
            let _ = take_dropped(w as H);
        }
        return 0;
    }
    match id {
        0x14 => 1,
        0x215 | 0x1F => {
            // SAFETY: the timer belongs to this organizer HWND.
            unsafe {
                KillTimer(h, 1);
            }
            let dirty = APP.with_borrow_mut(|a| {
                a.organizer
                    .as_mut()
                    .filter(|o| o.hwnd == h)
                    .and_then(|o| o.cancel_drag().then(|| o.grid_region()))
            });
            if let Some(dirty) = dirty {
                unsafe {
                    InvalidateRect(h, &dirty, 0);
                }
            }
            0
        }
        0x113 if w == 1 => {
            let dirty = APP.with_borrow_mut(|a| {
                a.organizer
                    .as_mut()
                    .filter(|o| o.hwnd == h)
                    .and_then(|o| o.autoscroll_drag().then(|| o.grid_region()))
            });
            if let Some(dirty) = dirty {
                unsafe {
                    InvalidateRect(h, &dirty, 0);
                }
            }
            0
        }
        0x10 => {
            // SAFETY: destroys the owned organizer window. Edits stay in the worker.
            unsafe {
                DestroyWindow(h);
            }
            0
        }
        0x2 => {
            APP.with_borrow_mut(|a| {
                if a.organizer.as_ref().is_some_and(|o| o.hwnd == h) {
                    a.organizer = None;
                    a.tabs_dirty = true;
                    let page = a.view.page;
                    a.reset_renderer();
                    a.load(page);
                }
            });
            0
        }
        0x5 | 0x7 | 0x8 => {
            // SAFETY: invalidates a live window.
            unsafe {
                InvalidateRect(h, null(), 0);
            }
            0
        }
        0x205 => {
            let mut point = [0i32; 2];
            // SAFETY: cursor position is written to the local point.
            if unsafe { GetCursorPos(&mut point) } != 0 {
                organizer_context_menu(h, point[0], point[1]);
            }
            0
        }
        0x233 => {
            let paths = take_dropped(w as H);
            let jobs = APP.with_borrow(|a| a.jobs.clone());
            APP.with_borrow_mut(|a| {
                if let Some(org) = a.organizer.as_mut().filter(|o| o.hwnd == h) {
                    for path in paths.into_iter().rev() {
                        if !path
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
                        {
                            continue;
                        }
                        if !path.is_file() {
                            continue;
                        }
                        org.import_from(path, jobs.as_ref());
                    }
                }
            });
            // SAFETY: organizer window is live.
            unsafe {
                InvalidateRect(h, null(), 0);
            }
            0
        }
        15 => {
            let mut ps = [0u64; 9];
            // SAFETY: painting DC is valid until EndPaint.
            let dc = unsafe { BeginPaint(h, &mut ps) };
            let mut r = [0i32; 4];
            // SAFETY: r is valid for the call.
            unsafe {
                GetClientRect(h, &mut r);
            }
            let dpi = unsafe { GetDpiForWindow(h) as i32 };
            APP.with_borrow_mut(|a| {
                let jobs = a.jobs.clone();
                let colors = a.colors;
                let focused = unsafe { GetFocus() == h };
                if let Some(org) = a.organizer.as_mut().filter(|o| o.hwnd == h) {
                    let mut buffer = org.paint_buffer.take();
                    PaintBuffer::resize(&mut buffer, dc, r[2], r[3]);
                    let mut dirty = r;
                    if unsafe { GetClipBox(dc, &mut dirty) } == 0 {
                        dirty = r;
                    }
                    let drawn = buffer.as_ref().and_then(|b| {
                        b.present(dc, dirty, |memory| {
                            org.paint(memory, r, dpi, colors, jobs.as_ref(), focused)
                        })
                    });
                    org.paint_buffer = buffer;
                    if drawn.is_none() {
                        org.paint(dc, r, dpi, colors, jobs.as_ref(), focused);
                    }
                }
            });
            // SAFETY: bounds the painting session started above.
            unsafe {
                EndPaint(h, &ps);
            }
            0
        }
        0x201 => {
            let (x, y) = mouse_point(l);
            let hit = APP.with_borrow(|a| {
                a.organizer
                    .as_ref()
                    .filter(|o| o.hwnd == h)
                    .and_then(|o| o.any_action_at(x, y))
            });
            if let Some((action, enabled)) = hit {
                if enabled {
                    organizer_perform(h, action);
                }
                return 0;
            }
            let ctrl = unsafe { GetKeyState(17) < 0 };
            let shift = unsafe { GetKeyState(16) < 0 };
            APP.with_borrow_mut(|a| {
                if let Some(org) = a.organizer.as_mut().filter(|o| o.hwnd == h) {
                    org.mouse_down(x, y, ctrl, shift);
                }
            });
            // SAFETY: captures the mouse for the live organizer window.
            unsafe {
                SetCapture(h);
                SetTimer(h, 1, 35, 0);
                SetFocus(h);
                InvalidateRect(h, null(), 0);
            }
            0
        }
        0x200 => {
            if w & 1 != 0 {
                let (x, y) = mouse_point(l);
                let dirty = APP.with_borrow_mut(|a| {
                    let Some(org) = a.organizer.as_mut().filter(|o| o.hwnd == h) else {
                        return [None; 4];
                    };
                    let old = org.drag_region();
                    let old_target = org.drop_region();
                    org.mouse_move(x, y);
                    let new = org.drag_region();
                    if org.scrolling_with_mouse() || (old.is_none() && new.is_some()) {
                        [Some(org.grid_region()), None, None, None]
                    } else {
                        [old, new, old_target, org.drop_region()]
                    }
                });
                for rect in dirty.into_iter().flatten() {
                    unsafe {
                        InvalidateRect(h, &rect, 0);
                    }
                }
            }
            0
        }
        0x202 => {
            let jobs = APP.with_borrow(|a| a.jobs.clone());
            APP.with_borrow_mut(|a| {
                if let Some(org) = a.organizer.as_mut().filter(|o| o.hwnd == h) {
                    org.mouse_up(jobs.as_ref());
                }
            });
            // SAFETY: releases the capture taken by WM_LBUTTONDOWN.
            unsafe {
                KillTimer(h, 1);
                ReleaseCapture();
                InvalidateRect(h, null(), 0);
            }
            0
        }
        0x20a => {
            let delta = (w >> 16) as i16 as i32;
            let jobs = APP.with_borrow(|a| a.jobs.clone());
            APP.with_borrow_mut(|a| {
                if let Some(org) = a.organizer.as_mut().filter(|o| o.hwnd == h) {
                    org.wheel(delta, jobs.as_ref());
                }
            });
            // SAFETY: organizer window is live.
            unsafe {
                InvalidateRect(h, null(), 0);
            }
            0
        }
        0x100 => {
            if w == 27 {
                let dirty = APP.with_borrow_mut(|a| {
                    a.organizer
                        .as_mut()
                        .filter(|o| o.hwnd == h)
                        .and_then(|o| o.cancel_drag().then(|| o.grid_region()))
                });
                if let Some(dirty) = dirty {
                    unsafe {
                        KillTimer(h, 1);
                        ReleaseCapture();
                        InvalidateRect(h, &dirty, 0);
                    }
                    return 0;
                }
            }
            let ctrl = unsafe { GetKeyState(17) < 0 };
            let shift = unsafe { GetKeyState(16) < 0 };
            let alt = unsafe { GetKeyState(18) < 0 };
            let jobs = APP.with_borrow(|a| a.jobs.clone());
            let action = APP.with_borrow_mut(|a| {
                a.organizer
                    .as_mut()
                    .filter(|o| o.hwnd == h)
                    .and_then(|org| org.key(w & 0xffff, ctrl, shift, alt, jobs.as_ref()))
            });
            match action {
                Some(organizer::Action::Close) => unsafe {
                    DestroyWindow(h);
                },
                Some(organizer::Action::Import) => organizer_import(h),
                Some(organizer::Action::SaveAs) => organizer_save_as(h),
                _ => {}
            }
            // SAFETY: organizer window is live.
            unsafe {
                InvalidateRect(h, null(), 0);
            }
            0
        }
        0x02E0 => {
            // WM_DPICHANGED: adopt the suggested rectangle and repaint at the new DPI.
            let rect = unsafe { *(l as *const [i32; 4]) };
            // SAFETY: live organizer window; SWP_NOZORDER | SWP_NOACTIVATE.
            unsafe {
                SetWindowPos(
                    h,
                    0,
                    rect[0],
                    rect[1],
                    rect[2] - rect[0],
                    rect[3] - rect[1],
                    0x0004 | 0x0010,
                );
                InvalidateRect(h, null(), 0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(h, id, w, l) },
    }
}

fn launch_update_before_close(english: bool) -> bool {
    if updater_ui::launch() {
        return true;
    }
    crate::win::app_error(if english {
        "The verified installer could not be started."
    } else {
        "No se pudo iniciar el instalador verificado."
    });
    false
}

unsafe extern "system" fn handle(h: H, id: u32, w: usize, l: H) -> H {
    if id == 5 && matches!(w, 0 | 2) {
        APP.with_borrow_mut(|a| a.last_maximized = w == 2);
    }
    if id == 0x113 && updater_ui::timer(w) {
        return 0;
    }

    if id == 0x111 && searchbar::edit_notifications_suppressed() {
        return 0;
    }
    if matches!(id, 0x200..=0x202) {
        let (x, y) = mouse_point(l);
        let mut client = [0; 4];
        // SAFETY: this callback owns a live HWND and a writable RECT.
        unsafe { GetClientRect(h, &mut client) };
        let dpi = dpi_of(h);
        let (divider, edge) = APP.with_borrow(|a| {
            let layout = a.layout(client, dpi);
            let [edge, top, _, bottom] = layout.canvas;
            (
                !a.showing_home()
                    && layout.shows_thumbnails()
                    && (x - edge).abs() <= dip(dpi, 4)
                    && (top..bottom).contains(&y),
                edge,
            )
        });
        if id == 0x201 && divider {
            APP.with_borrow_mut(|a| a.rail_resize = Some(x - edge));
            // SAFETY: capture belongs to this live reader until release or cancellation.
            unsafe { SetCapture(h) };
            return 0;
        }
        if id == 0x202
            && let Some(offset) = APP.with_borrow_mut(|a| a.rail_resize.take())
        {
            let width = ((x - offset).min(client[2] / 3) * 96 / dpi)
                .clamp(view_preferences::RAIL_MIN, view_preferences::RAIL_MAX);
            // SAFETY: release capture held by this reader.
            unsafe { ReleaseCapture() };
            APP.with_borrow_mut(|a| {
                a.view_preferences.rail_width = width;
                a.refresh_raster(client, dpi);
            });
            sync_searchbar(h, client, dpi);
            // SAFETY: repaint the resized canvas and rail.
            unsafe { InvalidateRect(h, null(), 0) };
            return 0;
        }
        if id == 0x200 && ((divider && w & 1 == 0) || APP.with_borrow(|a| a.rail_resize.is_some()))
        {
            // SAFETY: IDC_SIZEWE is a shared system cursor.
            unsafe { SetCursor(LoadCursorW(0, 32644 as *const u16)) };
            return 0;
        }
    }
    if matches!(id, 0x0215 | 0x001f) {
        let resizing = APP.with_borrow_mut(|a| a.rail_resize.take().is_some());
        if resizing && id == 0x001f {
            // SAFETY: cancel the reader's active splitter capture.
            unsafe { ReleaseCapture() };
        }
    }
    if id == 0x02E0 {
        // WM_DPICHANGED: resize the main window and re-run dependent layouts.
        let rect = unsafe { *(l as *const [i32; 4]) };
        // SAFETY: live main window; SWP_NOZORDER | SWP_NOACTIVATE.
        unsafe {
            SetWindowPos(
                h,
                0,
                rect[0],
                rect[1],
                rect[2] - rect[0],
                rect[3] - rect[1],
                0x0004 | 0x0010,
            );
        }
        let mut client = [0i32; 4];
        // SAFETY: valid client rect output for a live window.
        unsafe {
            GetClientRect(h, &mut client);
        }
        let dpi = dpi_of(h);
        let (controls, home_visible, search_open) =
            APP.with_borrow(|a| (a.controls.clone(), a.showing_home(), a.search_open));
        toolbar::layout(h, &controls, client[2], dpi);
        sync_tabbar(h, client[2], dpi);
        if home_visible {
            sync_home(h, client, dpi);
        }
        if search_open {
            sync_searchbar(h, client, dpi);
        }
        sync_annotation_bar(h, client, dpi);
        APP.with_borrow_mut(|a| a.refresh_raster(client, dpi));
        // SAFETY: live window invalidation.
        unsafe {
            InvalidateRect(h, null(), 0);
        }
        return 0;
    }
    if id == 0x111
        && l == 0
        && let Some(preference) = Preference::from_command(w & 65535)
    {
        let path = APP.with_borrow_mut(|a| {
            a.preference = preference;
            a.preferences_path.clone()
        });
        apply_theme(h, false);
        if let Some(path) = path
            && let Err(error) = preference.write(&path)
        {
            eprintln!("RSPDF: Could not save theme preference: {error}");
        }
        mark("theme_changed");
        return 0;
    }
    if id == 0x111
        && l == 0
        && let Some(preference) = language::Preference::from_command(w & 65535)
    {
        match apply_language(h, preference) {
            Ok(()) => {
                let path = APP.with_borrow(|a| {
                    a.preferences_path
                        .as_ref()
                        .map(|path| path.with_file_name("language.conf"))
                });
                if let Some(path) = path
                    && let Err(error) = preference.write(&path)
                {
                    eprintln!("RSPDF: Could not save language preference: {error}");
                }
            }
            Err(error) => eprintln!("RSPDF: Could not switch language: {error}"),
        }
        return 0;
    }
    if matches!(id, 0x1a | 0x15 | 0x031a) {
        if id == 0x1a
            && APP.with_borrow(|a| a.window == h && a.language == language::Preference::System)
            && let Err(error) = apply_language(h, language::Preference::System)
        {
            eprintln!("RSPDF: Could not update system language: {error}");
        }
        apply_theme(h, false);
        // SAFETY: window and parameters were supplied by the window manager.
        return unsafe { DefWindowProcW(h, id, w, l) };
    }
    if id == 0x10 {
        let (pending, pending_save, org_busy, dirty, english, active, window) =
            APP.with_borrow(|a| {
                let dirty: Vec<DocId> = a
                    .tabs
                    .items
                    .iter()
                    .filter_map(|tab| {
                        a.tab_states
                            .get(&tab.id)
                            .filter(|state| state.dirty)
                            .map(|_| tab.id)
                    })
                    .collect();
                (
                    a.history_pending,
                    a.pending_save.is_some(),
                    a.organizer.as_ref().is_some_and(|o| o.busy()),
                    dirty,
                    a.english,
                    a.tabs.active,
                    a.window,
                )
            });
        if updater_ui::installing()
            && (pending > 0
                || pending_save
                || org_busy
                || APP.with_borrow(|a| a.pending_edit.is_some()))
        {
            updater_ui::abort_install();
            crate::win::app_error(if english {
                "Wait for pending operations before installing."
            } else {
                "Espera a que finalicen las operaciones antes de instalar."
            });
            return 0;
        }
        if pending > 0 || pending_save || org_busy {
            let message = if english {
                "An operation is still in progress. If you close now it may not finish.\n\nClose anyway?"
            } else {
                "Hay una operación en curso. Si cierras ahora puede no terminar.\n\n¿Cerrar de todos modos?"
            };
            if !confirm_decision(
                h,
                "RSPDF",
                message,
                if english { "Close" } else { "Cerrar" },
                english,
            ) {
                return 0;
            }
        }
        if !dirty.is_empty() {
            let message = if english {
                format!(
                    "{} document(s) have unsaved changes.\n\nSave a copy before closing?",
                    dirty.len()
                )
            } else {
                format!(
                    "Hay cambios sin guardar en {} documento(s).\n\n¿Guardar una copia antes de cerrar?",
                    dirty.len()
                )
            };
            let answer = confirm_changes(h, &message, english);
            match answer {
                6 => {
                    if let Some(target) = active
                        .filter(|id| dirty.contains(id))
                        .or_else(|| dirty.first().copied())
                    {
                        start_save_for_close(window, target, PendingClose::App);
                        if APP.with_borrow(|a| a.pending_save.is_none()) {
                            updater_ui::abort_install();
                        }
                    }
                    return 0;
                }
                7 => {
                    if !launch_update_before_close(english) {
                        return 0;
                    }
                    APP.with_borrow_mut(|a| {
                        for id in dirty {
                            if let Some(jobs) = &a.jobs {
                                let _ = jobs.send(Request::ForgetDocument { document: id });
                            }
                            a.tab_states.remove(&id);
                        }
                    });
                    // SAFETY: window and parameters were supplied by the window manager.
                    return unsafe { DefWindowProcW(h, 0x10, w, l) };
                }
                _ => {
                    updater_ui::abort_install();
                    return 0;
                }
            }
        }
        if !launch_update_before_close(english) {
            return 0;
        }
        // SAFETY: window and parameters were supplied by the window manager.
        return unsafe { DefWindowProcW(h, 0x10, w, l) };
    }
    // SAFETY: Win32 provides the window and message arguments. Modal dialogs
    // and window text changes run outside the thread-local mutable borrow.
    unsafe {
        let mut r = [0; 4];
        GetClientRect(h, &mut r);
        let dpi = GetDpiForWindow(h) as i32;
        if id == 0x20a && w & 0x0008 == 0 {
            let (x, y) = mouse_point(l);
            let mut point = [x, y];
            if ScreenToClient(h, &mut point) != 0 {
                let handled = APP.with_borrow_mut(|a| {
                    let layout = a.layout(r, dpi);
                    let [right, top, _, bottom] = layout.canvas;
                    let pages = a.rail_pages(&layout);
                    if point[0] < 0
                        || point[0] >= right
                        || point[1] < top
                        || point[1] >= bottom
                        || pages.is_empty()
                    {
                        return false;
                    }
                    let delta = (w >> 16) as i16 as i32;
                    if delta != 0 {
                        let step = (delta / 120).abs().max(1) * -delta.signum();
                        let count = a.frame.as_ref().map_or(0, |frame| frame.count);
                        let maximum = count.saturating_sub(pages.len() as u32);
                        let first = a.rail_first.saturating_add_signed(step).min(maximum);
                        if first != a.rail_first {
                            a.rail_first = first;
                            a.thumbs.retain(|(_, frame)| frame.is_some());
                            a.request_thumbnail(&layout);
                            InvalidateRect(h, &[0, top, right, bottom], 0);
                        }
                    }
                    true
                });
                if handled {
                    return 0;
                }
            }
        }
        let home_action = if id == 0x111 {
            home::action(w, l).or(match w & 65535 {
                home::OPEN_SELECTED_COMMAND if l == 0 => Some(home::Action::OpenSelected),
                home::REMOVE_SELECTED_COMMAND if l == 0 => Some(home::Action::RemoveSelected),
                home::OPEN_ID if l == 0 => Some(home::Action::OpenDialog),
                home::REMOVE_ID if l == 0 => Some(home::Action::RemoveSelected),
                home::CLEAR_ID if l == 0 => Some(home::Action::ClearRequested),
                _ => None,
            })
        } else {
            None
        };
        let open_dialog = matches!(home_action, Some(home::Action::OpenDialog));
        let tab_action = if id == 0x111 {
            tabbar::action(h, w, l)
        } else {
            None
        };
        let mut dropped: Vec<PathBuf> = Vec::new();
        let mut cmd = match id {
            2 => {
                home::destroy();
                chrome::release_fonts();
                tabbar::destroy();
                APP.with_borrow_mut(|a| {
                    if let Some(window) =
                        view_preferences::WindowState::capture(h, a.last_maximized)
                    {
                        a.view_preferences.window = Some(window);
                    }
                    a.paint_buffer = None;
                    a.record_progress();
                    a.flush_final_progress();
                    a.obsolete();
                    a.cancel_search();
                    a.cancel_export();
                    a.jobs = None;
                    a.results = None;
                    a.io_jobs = None;
                });
                PostQuitMessage(0);
                return 0;
            }
            0x116 => {
                // Update commands before opening the menu without redrawing during the native menu loop.
                chrome::sync_menu_commands(h, false, |command| {
                    APP.with_borrow(|a| a.command_available(command))
                });
                return DefWindowProcW(h, id, w, l);
            }
            0x120 if l == GetMenu(h) => {
                if let Some(index) = chrome::menu_key(w as u16, APP.with_borrow(|a| a.english)) {
                    return ((2 << 16) | index) as H;
                }
                return DefWindowProcW(h, id, w, l);
            }
            0x2c if l != 0 => {
                let item = &mut *(l as *mut chrome::MenuMeasure);
                if item.kind == 1 {
                    return H::from(chrome::measure_menu(h, item, dpi));
                }
                return H::from(home::measure(l, dpi));
            }
            0x134 | 0x138 => {
                let colors = PALETTE.get();
                SetBkColor(w as H, colors.panel);
                SetDCBrushColor(w as H, colors.panel);
                SetTextColor(w as H, colors.secondary_text);
                return GetStockObject(18);
            }
            0x133 => {
                let colors = PALETTE.get();
                SetBkColor(w as H, colors.panel);
                SetDCBrushColor(w as H, colors.panel);
                SetTextColor(w as H, colors.text);
                return GetStockObject(18);
            }
            15 => {
                let mut ps = [0; 9];
                let dc = BeginPaint(h, &mut ps);
                if dc == 0 {
                    return 0;
                }
                let mut dirty = r;
                match GetClipBox(dc, &mut dirty) {
                    0 => dirty = r,
                    1 => {
                        EndPaint(h, &ps);
                        return 0;
                    }
                    _ => {}
                }
                let focused = GetFocus() == h;
                let painted = APP.with_borrow_mut(|a| {
                    let mut buffer = a.paint_buffer.take();
                    PaintBuffer::resize(&mut buffer, dc, r[2], r[3]);
                    let presented = buffer
                        .as_ref()
                        .and_then(|buffer| buffer.present(dc, dirty, |memory| a.paint_drag_damage(memory, r, dirty, dpi) || a.paint(memory, r, dirty, dpi, focused)));
                    a.paint_buffer = buffer;
                    let painted = presented.unwrap_or_else(|| a.paint_drag_damage(dc, r, dirty, dpi) || a.paint(dc, r, dirty, dpi, focused));
                    if trace_paint() {
                        let (frame_width, frame_height) = a
                            .frame
                            .as_ref()
                            .map_or((0, 0), |frame| (frame.width, frame.height));
                        let area = i64::from(dirty[2] - dirty[0]) * i64::from(dirty[3] - dirty[1]);
                        mark(&format!(
                            "paint:area={area}:dpi={dpi}:frame={frame_width}x{frame_height}:zoom={}:pending={}:buffered={}:page={}:drawn={painted}",
                            a.view.zoom,
                            a.pending,
                            presented.is_some(),
                            a.view.page,
                        ));
                    }
                    painted
                });
                EndPaint(h, &ps);
                if painted {
                    static PAINTED: std::sync::Once = std::sync::Once::new();
                    PAINTED.call_once(|| mark("first_frame_gdi_paint"));
                }
                return 0;
            }
            0x14 => {
                mark("erase_background");
                return DefWindowProcW(h, id, w, l);
            }
            0x2b if l != 0 => {
                let item = &*(l as *const DrawItem);
                if item.kind == 1 {
                    return H::from(chrome::draw_menu(item, dpi, PALETTE.get()));
                }
                let (english, colors, match_case, whole_word, mode, bar_states, edit_states) = APP
                    .with_borrow(|a| {
                        (
                            a.english,
                            a.colors,
                            a.search_match_case,
                            a.search_whole_word,
                            a.workspace_mode,
                            a.bar_states(),
                            a.edit_states(),
                        )
                    });
                let context_bar = if mode == WorkspaceMode::Edit {
                    editbar::draw(item, dpi, colors, edit_states)
                } else {
                    annotationbar::draw(item, dpi, colors, bar_states)
                };
                if item.kind == 4 && (51..=53).contains(&item.control) {
                    let index = (item.control - 51) as usize;
                    let label = if english {
                        ["Read", "Annotate", "Edit PDF"]
                    } else {
                        ["Lectura", "Anotaciones", "Editar PDF"]
                    }[index];
                    let selected = [
                        WorkspaceMode::Reading,
                        WorkspaceMode::Annotate,
                        WorkspaceMode::Edit,
                    ][index]
                        == mode;
                    draw_dialog_button(item, label, selected, colors);
                    return 1;
                }
                return H::from(
                    tabbar::draw(item, colors, english)
                        || toolbar::draw(item, english, dpi, colors)
                        || searchbar::draw(item, english, dpi, colors, match_case, whole_word)
                        || context_bar
                        || home::draw(item, colors, dpi, english),
                );
            }
            0x7 | 0x8 => {
                InvalidateRect(h, null(), 0);
                return DefWindowProcW(h, id, w, l);
            }
            0x111 => w & 65535,
            0x233 => {
                dropped = take_dropped(w as H);
                0
            }
            0x100 => match w {
                9 if APP.with_borrow(|a| a.form_fill) => {
                    // SAFETY: keyboard state for Shift+Tab.
                    let reverse = GetKeyState(16) < 0;
                    APP.with_borrow_mut(|a| a.cycle_form_focus(reverse, r, dpi));
                    InvalidateRect(h, null(), 0);
                    0
                }
                13 if APP.with_borrow(|a| a.form_fill && a.form_focus.is_some()) => 355,
                27 if APP.with_borrow(|a| a.form_fill && a.form_focus.is_some()) => {
                    APP.with_borrow_mut(|a| {
                        a.form_focus = None;
                    });
                    InvalidateRect(h, null(), 0);
                    0
                }
                79 => 1,
                33 if !APP.with_borrow(Reader::tool_active) => 2,
                34 if !APP.with_borrow(Reader::tool_active) => 3,
                189 | 109 => 4,
                187 | 107 => 5,
                48 => 6,
                38 => {
                    if APP.with_borrow(|a| a.rail_focus) {
                        2
                    } else {
                        10
                    }
                }
                40 => {
                    if APP.with_borrow(|a| a.rail_focus) {
                        3
                    } else {
                        11
                    }
                }
                37 if !APP.with_borrow(Reader::tool_active) => 2,
                39 if !APP.with_borrow(Reader::tool_active) => 3,
                _ => return DefWindowProcW(h, id, w, l),
            },
            0x20a | 0x20e => match ((w >> 16) as i16).cmp(&0) {
                std::cmp::Ordering::Equal => return 0,
                std::cmp::Ordering::Greater if id == 0x20e => 13,
                std::cmp::Ordering::Less if id == 0x20e => 12,
                std::cmp::Ordering::Greater if w & 0x0008 != 0 => 5,
                std::cmp::Ordering::Less if w & 0x0008 != 0 => 4,
                std::cmp::Ordering::Greater => 10,
                std::cmp::Ordering::Less => 11,
            },
            READY | 5 => 0,
            0x200 => {
                let (x, y) = mouse_point(l);
                if let Some(dirty) = APP.with_borrow_mut(|a| a.update_form_hover(x, y, r, dpi)) {
                    InvalidateRect(h, &dirty, 0);
                }
                let dragging_object = APP
                    .with_borrow_mut(|a| {
                        let previous = a.object_drag.as_ref()?.current;
                        let before = a.object_drag_damage(r, dpi)?;
                        a.update_object_drag(x, y, r, dpi);
                        let after = a.object_drag_damage(r, dpi)?;
                        if a.object_drag.as_ref()?.current != previous {
                            let dirty = [
                                before[0].min(after[0]),
                                before[1].min(after[1]),
                                before[2].max(after[2]),
                                before[3].max(after[3]),
                            ];
                            InvalidateRect(h, &dirty, 0);
                        }
                        Some(())
                    })
                    .is_some();
                if dragging_object {
                    return 0;
                }
                let dragging_annotation = APP
                    .with_borrow_mut(|a| {
                        let before = a.annotation_drag_damage(r, dpi)?;
                        let previous = a.annotation_drag.as_ref()?.bounds;
                        a.update_annotation_drag(x, y, r, dpi);
                        let after = a.annotation_drag_damage(r, dpi)?;
                        if a.annotation_drag.as_ref()?.bounds != previous {
                            let dirty = [
                                before[0].min(after[0]),
                                before[1].min(after[1]),
                                before[2].max(after[2]),
                                before[3].max(after[3]),
                            ];
                            InvalidateRect(h, &dirty, 0);
                        }
                        Some(())
                    })
                    .is_some();
                if dragging_annotation {
                    return 0;
                }
                let dirty = APP.with_borrow_mut(|a| {
                    let previous = (
                        a.insert_cursor,
                        a.object_drag.as_ref().map(|drag| drag.current),
                        a.annotation_drag.as_ref().map(|drag| drag.bounds),
                        a.shape_current,
                        a.shape_points.len(),
                        a.selection,
                    );
                    if a.text_insert.is_some() || a.image_insert.is_some() {
                        a.insert_cursor = a.page_point(x, y, r, dpi);
                    }
                    a.update_object_drag(x, y, r, dpi);
                    a.update_annotation_drag(x, y, r, dpi);
                    a.update_shape(x, y, r, dpi);
                    a.update_selection(x, y, r, dpi);
                    let current = (
                        a.insert_cursor,
                        a.object_drag.as_ref().map(|drag| drag.current),
                        a.annotation_drag.as_ref().map(|drag| drag.bounds),
                        a.shape_current,
                        a.shape_points.len(),
                        a.selection,
                    );
                    (previous != current).then(|| a.layout(r, dpi).canvas)
                });
                if let Some(dirty) = dirty {
                    InvalidateRect(h, &dirty, 0);
                }
                return 0;
            }
            0x215 => {
                APP.with_borrow_mut(|a| {
                    a.object_drag = None;
                    a.annotation_drag = None;
                    a.shape_start = None;
                    a.shape_current = None;
                    a.shape_points.clear();
                    a.selecting = false;
                    a.select_anchor = None;
                });
                InvalidateRect(h, null(), 0);
                return 0;
            }
            0x202 | 0x203 => 0,
            0x201 => APP.with_borrow(|a| {
                let x = (l as u16) as i16 as i32;
                let y = ((l >> 16) as u16) as i16 as i32;
                let layout = a.layout(r, dpi);
                if x >= layout.canvas[0] {
                    return 0;
                }
                a.rail_pages(&layout)
                    .find(|page| {
                        let rect = layout.thumbnail((*page - a.rail_first) as usize);
                        x >= rect[0] && x < rect[2] && y >= rect[1] && y < rect[3]
                    })
                    .map_or(0, |page| 1000 + page as usize)
            }),
            _ => return DefWindowProcW(h, id, w, l),
        };
        if matches!(id, 0x202 | 0x203) && !APP.with_borrow(Reader::document_ready) {
            // A render failure blocks edits, but must not hold a mouse capture.
            if id == 0x202 {
                ReleaseCapture();
            }
            return 0;
        }
        if cmd != 0 && !APP.with_borrow(|a| a.command_available(cmd)) {
            if id == 0x111 && cmd == 410 {
                APP.with_borrow_mut(|a| {
                    a.home_notice = Some(print_unavailable_notice(a));
                });
                InvalidateRect(h, null(), 0);
            }
            return 0;
        }
        let mut open_organizer = false;
        if id == 0x111 && cmd == 22 {
            open_organizer = true;
            cmd = 0;
        }
        let mut open_tool = 0usize;
        if id == 0x111 && matches!(cmd, 23 | 24) {
            open_tool = cmd;
            cmd = 0;
        }
        let mut open_save_as = false;
        if id == 0x111 && cmd == 66 {
            open_save_as = true;
            cmd = 0;
        }
        let mut open_note = false;
        if id == 0x111 && cmd == 63 {
            open_note = true;
            cmd = 0;
        }
        let mut open_insert_text = false;
        if id == 0x111 && cmd == 86 {
            open_insert_text = true;
            cmd = 0;
        }
        let mut open_insert_image = false;
        if id == 0x111 && cmd == 87 {
            open_insert_image = true;
            cmd = 0;
        }
        let mut open_edit_text = false;
        if id == 0x111 && cmd == 204 {
            open_edit_text = true;
            cmd = 0;
        }
        let mut open_props = 0usize;
        if id == 0x111 && matches!(cmd, 206 | 207) {
            open_props = cmd;
            cmd = 0;
        }
        let open_watermark = if id == 0x111 && matches!(cmd, 320 | 331) {
            let image = cmd == 331;
            cmd = 0;
            Some(image)
        } else {
            None
        };
        let mut open_ocr = 0usize;
        if id == 0x111 && matches!(cmd, 380..=387) {
            open_ocr = cmd;
            cmd = 0;
        }
        let mut open_signature = false;
        if id == 0x111 && cmd == 340 {
            open_signature = true;
            cmd = 0;
        }
        let mut open_form_edit = 0usize;
        if id == 0x111 && matches!(cmd, 351..=353) {
            open_form_edit = cmd;
            cmd = 0;
        }
        let mut open_header_footer = 0usize;
        if id == 0x111 && matches!(cmd, 360 | 361) {
            open_header_footer = cmd;
            cmd = 0;
        }
        if id == 0x111 && cmd == batch_dialog::WATERMARK_COMMAND {
            let english = APP.with_borrow(|a| a.english);
            if let Some(settings) = watermark_dialog::open(h, false, true) {
                batch_dialog::open(h, english, false, Some(settings));
            }
            return 0;
        }
        if id == 0x111 && matches!(cmd, batch_dialog::COMMAND | batch_dialog::EXPORT_COMMAND) {
            let english = APP.with_borrow(|app| app.english);
            batch_dialog::open(h, english, cmd == batch_dialog::EXPORT_COMMAND, None);
            return 0;
        }
        if id == 0x111 && matches!(cmd, qpdf_dialog::OPTIMIZE | qpdf_dialog::PROTECT) {
            qpdf_dialog::open(h, cmd == qpdf_dialog::PROTECT);
            return 0;
        }
        let mut open_compress = 0usize;
        if id == 0x111 && matches!(cmd, 370..=372) {
            open_compress = cmd;
            cmd = 0;
        }
        let mut open_print = false;
        if id == 0x111 && cmd == 410 {
            open_print = true;
            cmd = 0;
        }
        if id == 0x111
            && l == 0
            && matches!(
                cmd,
                help_dialog::CMD_CHECK_UPDATES..=help_dialog::CMD_LICENSES
            )
        {
            help_dialog::open_command(h, cmd);
            return 0;
        }
        if id == 0x111 && cmd == default_app::CMD_SET_DEFAULT {
            let english = APP.with_borrow(|app| app.english);
            default_app::open_command(h, english);
            return 0;
        }
        let activate_form = matches!(id, 0x100 | 0x111) && cmd == 355;
        if id == 0x111 && cmd == 354 {
            APP.with_borrow_mut(|a| a.command(354));
            return 0;
        }
        let text_size_action = if id == 0x111 && matches!(cmd, 208 | 209 | 220..=235 | 240..=248) {
            let action = cmd;
            cmd = 0;
            action
        } else {
            0
        };
        let mut open_overflow = None;
        if id == 0x111 && cmd == overflow::ANNOTATION_COMMAND {
            open_overflow = Some(true);
            cmd = 0;
        } else if id == 0x111 && cmd == overflow::EDIT_COMMAND {
            open_overflow = Some(false);
            cmd = 0;
        }
        let mut toggle_comments = false;
        if id == 0x111 && cmd == 69 {
            toggle_comments = true;
            cmd = 0;
        }
        let mut tab_action = tab_action;
        let mut close_tab_request = match tab_action {
            Some(tabbar::Action::Close(id)) => {
                tab_action = None;
                Some(id)
            }
            _ => None,
        };
        if close_tab_request.is_none() && id == 0x111 && cmd == 9 {
            cmd = 0;
            close_tab_request = APP.with_borrow(|a| a.tabs.active);
        }
        if let Some(tab) = close_tab_request {
            request_close_tab(h, tab);
        }
        if activate_form {
            let action = APP.with_borrow_mut(|a| a.focused_form_action(r, dpi));
            perform_form_action(h, r, dpi, action);
            SetFocus(h);
            InvalidateRect(h, null(), 0);
            return 0;
        }
        let mut capture_mouse = false;
        if cmd == 78
            && APP.with_borrow(|a| {
                a.object_drag.is_some() || a.annotation_drag.is_some() || a.shape_start.is_some()
            })
        {
            ReleaseCapture();
        }
        if id == 0x201 {
            let (x, y) = mouse_point(l);
            if cmd == 0 {
                let action = APP.with_borrow_mut(|a| a.form_click_action(x, y, r, dpi));
                if !matches!(action, FormClick::None) {
                    perform_form_action(h, r, dpi, action);
                    SetFocus(h);
                    InvalidateRect(h, null(), 0);
                    return 0;
                }
            }
            let started = APP.with_borrow_mut(|a| {
                a.rail_focus = cmd >= 1000;
                if cmd == 0 && a.text_insert.is_some() {
                    a.place_text(x, y, r, dpi);
                    InvalidateRect(h, null(), 0);
                    return true;
                }
                if cmd == 0 && a.image_insert.is_some() {
                    a.place_image(x, y, r, dpi);
                    InvalidateRect(h, null(), 0);
                    return true;
                }
                if cmd == 0 && a.begin_object(x, y, r, dpi) {
                    return true;
                }
                if cmd == 0 && a.begin_annotation_drag(x, y, r, dpi) {
                    return true;
                }
                if cmd == 0 && a.begin_shape(x, y, r, dpi) {
                    return true;
                }
                cmd == 0 && a.begin_selection(x, y, r, dpi)
            });
            if started {
                capture_mouse = true;
            }
            SetFocus(h);
        } else if id == 0x203 {
            let (x, y) = mouse_point(l);
            let edit_text = APP.with_borrow_mut(|a| {
                let editable = a.open_object_on_click(x, y, r, dpi);
                if !a.edit_select_active() {
                    a.select_word_at(x, y, r, dpi);
                }
                editable
            });
            if edit_text {
                PostMessageW(h, 0x111, 204, 0);
            }
            SetFocus(h);
        } else if id == 0x202 {
            APP.with_borrow_mut(|a| {
                let (x, y) = mouse_point(l);
                a.update_object_drag(x, y, r, dpi);
                a.update_shape(x, y, r, dpi);
                a.selecting = false;
                a.select_anchor = None;
                a.finish_shape();
                a.finish_object_drag();
                a.update_annotation_drag(x, y, r, dpi);
                a.finish_annotation_drag();
            });
        }
        if capture_mouse {
            SetCapture(h);
        } else if id == 0x202 {
            ReleaseCapture();
        }
        let path = if cmd == 1 || open_dialog {
            // The native dialog dispatches messages while open. Retire older file checks first.
            APP.with_borrow_mut(|a| a.cancel_pending_checks());
            select(h)
        } else {
            None
        };
        let selected_recent = if matches!(
            home_action,
            Some(home::Action::OpenSelected | home::Action::RemoveSelected)
        ) {
            home::selected_index()
        } else {
            None
        };
        let search_command = id == 0x111
            && matches!(
                cmd,
                searchbar::EDIT_ID
                    | searchbar::PREV_ID
                    | searchbar::NEXT_ID
                    | searchbar::CASE_ID
                    | searchbar::WORD_ID
                    | searchbar::CLOSE_ID
                    | searchbar::CMD_FIND
                    | searchbar::CMD_COPY
                    | searchbar::CMD_SELECT_ALL
                    | searchbar::CMD_CANCEL_EXPORT
            );
        let edit_changed =
            id == 0x111 && cmd == searchbar::EDIT_ID && ((w >> 16) & 0xFFFF) == 0x0300;
        let export_command =
            id == 0x111 && matches!(cmd, searchbar::CMD_EXPORT_PAGE | searchbar::CMD_EXPORT_DOC);
        let export_unsupported = export_command
            && APP.with_borrow(|a| {
                !a.capabilities.text
                    || !a.capabilities.copy
                    || a.frame.is_none()
                    || a.showing_home()
            });
        let mut export_plan = if export_command && !export_unsupported {
            let (english, default_name, page) = APP.with_borrow(|a| {
                let stem = a
                    .tabs
                    .path()
                    .and_then(std::path::Path::file_stem)
                    .map_or_else(
                        || "documento".into(),
                        |stem| stem.to_string_lossy().into_owned(),
                    );
                let page = a.view.page;
                let name = if cmd == searchbar::CMD_EXPORT_PAGE {
                    format!("{stem}-p{}.txt", page + 1)
                } else {
                    format!("{stem}.txt")
                };
                (a.english, name, page)
            });
            choose_export_path(h, english, &default_name)
                .map(|output| (output, (cmd == searchbar::CMD_EXPORT_PAGE).then_some(page)))
        } else {
            None
        };
        let unified_export_command = id == 0x111 && cmd == 390;
        let image_command = id == 0x111 && matches!(cmd, 300..=305);
        let image_export_plan = if image_command {
            let (english, stem, page, count, dpi, ready) = APP.with_borrow(|a| {
                let count = a.frame.as_ref().map_or(0, |frame| frame.count);
                let stem = a
                    .tabs
                    .path()
                    .and_then(std::path::Path::file_stem)
                    .map_or_else(
                        || "documento".into(),
                        |stem| stem.to_string_lossy().into_owned(),
                    );
                (
                    a.english,
                    stem,
                    a.view.page,
                    count,
                    a.effective_image_dpi(),
                    !a.showing_home() && a.frame.is_some(),
                )
            });
            if !ready {
                APP.with_borrow_mut(|a| {
                    a.home_notice = Some(if english {
                        "Open a document before exporting images".into()
                    } else {
                        "Abre un documento antes de exportar imágenes".into()
                    });
                });
                None
            } else {
                let format = match cmd {
                    300 | 301 | 304 => ImageFormat::Png,
                    _ => ImageFormat::Jpeg,
                };
                let pages = match cmd {
                    300 | 302 => (page < count).then_some(vec![page]),
                    301 | 303 => Some((0..count).collect()),
                    _ => {
                        let initial = format!("1-{count}");
                        let title = if english {
                            "Export page range"
                        } else {
                            "Exportar rango de páginas"
                        };
                        let prompt = if english {
                            "Pages to export (for example 1-3,5):"
                        } else {
                            "Páginas a exportar (por ejemplo 1-3,5):"
                        };
                        let parsed = prompt_text(h, title, prompt, &initial, english)
                            .and_then(|text| parse_page_range(&text, count));
                        if parsed.is_none() {
                            APP.with_borrow_mut(|a| {
                                a.home_notice = Some(if english {
                                    "Page range is not valid".into()
                                } else {
                                    "El rango de páginas no es válido".into()
                                });
                            });
                        }
                        parsed
                    }
                };
                pages.and_then(|pages| {
                    let default_name = if pages.len() == 1 {
                        format!("{stem}-p{}.{}", pages[0] + 1, format.extension())
                    } else {
                        format!("{stem}-p1.{}", format.extension())
                    };
                    choose_image_export_path(h, english, &default_name, format)
                        .map(|output| (output, pages, format, dpi))
                })
            }
        } else {
            None
        };
        let dropped_count = dropped.len();
        let mut confirm_clear = false;
        let mut refresh_selection = false;
        let refresh_tabs = tab_action.is_some()
            || home_action.is_some()
            || dropped_count > 0
            || id == 5
            || matches!(cmd, 1 | 9 | 16 | 17);
        let mut open_unified_export = false;
        let mut rail_only = false;
        let (title, tabs_dirty) = APP.with_borrow_mut(|a| {
            if unified_export_command {
                open_unified_export = a.command_available(390);
                if !open_unified_export {
                    a.home_notice = Some(if a.english {
                        "Image export is unavailable".into()
                    } else {
                        "La exportación de imágenes no está disponible".into()
                    });
                }
            } else if let Some(p) = path {
                a.open(p);
            } else if let Some(action) = home_action {
                match action {
                    home::Action::OpenDialog => {}
                    home::Action::OpenSelected => {
                        if let Some(index) = selected_recent {
                            a.open_recent(index);
                        }
                    }
                    home::Action::RemoveSelected => {
                        if let Some(index) = selected_recent {
                            a.remove_recent(index);
                        }
                    }
                    home::Action::ClearRequested => confirm_clear = true,
                    home::Action::SelectionChanged => refresh_selection = true,
                }
            } else if let Some(action) = tab_action {
                match action {
                    tabbar::Action::Activate(id) => {
                        a.activate(id);
                    }
                    tabbar::Action::Close(id) => a.close_tab(id),
                }
            } else if let Some((output, pages, format, dpi)) = image_export_plan {
                a.image_export_dpi = dpi;
                a.start_image_export(output, pages, format, 90);
            } else if search_command || export_command {
                if edit_changed {
                    a.on_search_edit();
                } else if export_command {
                    if export_unsupported {
                        a.home_notice = Some(if !a.capabilities.text {
                            if a.english {
                                "Text export is unavailable for this PDF".into()
                            } else {
                                "La exportación de texto no está disponible para este PDF".into()
                            }
                        } else if a.english {
                            "PDF restricts text copy".into()
                        } else {
                            "El PDF restringe la copia de texto".into()
                        });
                    } else if let Some((output, page)) = export_plan.take() {
                        a.export_text(output, page);
                    }
                } else {
                    match cmd {
                        searchbar::PREV_ID => a.next_match(false),
                        searchbar::NEXT_ID => a.next_match(true),
                        searchbar::CASE_ID => a.toggle_search_option(false),
                        searchbar::WORD_ID => a.toggle_search_option(true),
                        searchbar::CLOSE_ID => a.close_search(),
                        searchbar::CMD_FIND => a.open_search(),
                        searchbar::CMD_SELECT_ALL => a.select_all_text(),
                        searchbar::CMD_COPY => a.copy_selection(h),
                        searchbar::CMD_CANCEL_EXPORT => a.cancel_export(),
                        _ => {}
                    }
                }
            } else if id == READY {
                rail_only = !a.receive();
            } else if !dropped.is_empty() {
                a.open_dropped(std::mem::take(&mut dropped));
            } else if cmd == 21 {
                confirm_clear = true;
            } else if id == 0x20a && matches!(cmd, 10 | 11) {
                a.scroll_wheel(cmd, (w >> 16) as i16, r, dpi);
            } else if matches!(cmd, 4..=7) {
                let anchor = if id == 0x20a {
                    let (x, y) = mouse_point(l);
                    let mut point = [x, y];
                    // SAFETY: the live main window converts a stack POINT in place.
                    (ScreenToClient(h, &mut point) != 0).then_some((point[0], point[1]))
                } else {
                    None
                };
                a.zoom_at(cmd, r, dpi, anchor);
            } else {
                a.command(cmd);
            }
            a.refresh_raster(r, dpi);
            let layout = a.layout(r, dpi);
            if !layout.shows_thumbnails() {
                a.rail_focus = false;
            }
            a.request_thumbnail(&layout);
            (a.title(), a.tabs_dirty)
        });
        if rail_only && !tabs_dirty {
            return 0;
        }
        if open_organizer {
            open_organizer_window(h);
        }
        if toggle_comments {
            open_comments_window(h, true);
        }
        if open_note {
            let (english, ok) = APP.with_borrow_mut(|a| (a.english, a.annotation_ready(false)));
            if ok {
                let title = if english { "New note" } else { "Nueva nota" };
                let prompt = if english {
                    "Note text (max 8192 characters):"
                } else {
                    "Texto de la nota (máx. 8192 caracteres):"
                };
                if let Some(text) = prompt_text(h, title, prompt, "", english)
                    && APP.with_borrow_mut(|a| a.send_add_note(text))
                {
                    open_comments_window(h, false);
                }
            }
        }
        if open_signature {
            let ok = APP.with_borrow_mut(|a| a.content_edit_ready());
            if ok {
                open_signature_dialog(h);
            }
        }
        if open_unified_export {
            export_dialog::open(h);
        }
        if open_print {
            print_dialog::open(h);
        }
        if open_compress != 0 {
            let info = APP.with_borrow_mut(|a| {
                if a.showing_home() || !a.content_edit_ready() {
                    return None;
                }
                let path = a.tabs.path()?.to_path_buf();
                let stem = path
                    .file_stem()
                    .map_or_else(|| "documento".into(), |s| s.to_string_lossy().into_owned());
                let pages = a.frame.as_ref().map_or(0, |frame| frame.count);
                Some((a.english, path, format!("{stem}-comprimido.pdf"), pages))
            });
            if let Some((english, path, name, pages)) = info
                && let Some(destination) = choose_pdf_save_path(h, english, &name, path.parent())
            {
                let same = destination == path
                    || destination.canonicalize().ok().is_some_and(|target| {
                        target == path.canonicalize().unwrap_or_else(|_| path.clone())
                    });
                if same {
                    APP.with_borrow_mut(|a| {
                        a.home_notice = Some(if a.english {
                            "Choose a destination different from the original PDF".into()
                        } else {
                            "Elige un destino distinto del PDF original".into()
                        });
                    });
                } else {
                    let profile = match open_compress {
                        371 => 1,
                        372 => 2,
                        _ => 0,
                    };
                    compress_dialog::open(h, path, destination, pages, profile, english);
                }
            }
        }
        if open_header_footer != 0
            && APP.with_borrow_mut(Reader::content_edit_ready)
            && let Some(settings) = header_dialog::open(h)
        {
            APP.with_borrow_mut(|a| a.send_page_furniture(settings));
        }
        if open_form_edit != 0 {
            let (english, ok) = APP.with_borrow_mut(|a| (a.english, a.content_edit_ready()));
            if ok {
                let fields = FORM_FIELDS
                    .lock()
                    .map(|guard| guard.clone())
                    .unwrap_or_default();
                let title = if english {
                    "Form field"
                } else {
                    "Campo de formulario"
                };
                if open_form_edit == 351 {
                    let text_fields: Vec<_> = fields
                        .into_iter()
                        .filter(|field| {
                            field.kind == rspdf::engine::FormFieldKind::Text && !field.read_only
                        })
                        .collect();
                    if text_fields.is_empty() {
                        APP.with_borrow_mut(|a| {
                            a.home_notice = Some(if a.english {
                                "No editable text field on this page; use Read form fields first"
                                    .into()
                            } else {
                                "No hay campo de texto editable; usa Leer campos primero".into()
                            });
                        });
                    } else {
                        for field in text_fields {
                            let prompt = format!("{} ({}):", field.name, field.value);
                            let Some(value) = prompt_text(h, title, &prompt, &field.value, english)
                            else {
                                break;
                            };
                            if value != field.value {
                                APP.with_borrow_mut(|a| a.set_form_text(field.index, value));
                                break;
                            }
                        }
                    }
                } else if open_form_edit == 352 {
                    let choices: Vec<_> = fields
                        .iter()
                        .filter(|field| {
                            matches!(
                                field.kind,
                                rspdf::engine::FormFieldKind::Checkbox
                                    | rspdf::engine::FormFieldKind::Radio
                            ) && !field.read_only
                        })
                        .collect();
                    if choices.is_empty() {
                        APP.with_borrow_mut(|a| {
                            a.home_notice = Some(if a.english {
                                "No editable checkbox or radio field on this page".into()
                            } else {
                                "No hay casilla ni opción editable en esta página".into()
                            });
                        });
                    } else {
                        let names: Vec<_> =
                            choices.iter().map(|field| field.name.clone()).collect();
                        let prompt = format!("Field name ({}):", names.join(", "));
                        if let Some(name) =
                            prompt_text(h, title, &prompt, &choices[0].name, english)
                            && let Some(field) = choices
                                .iter()
                                .find(|field| field.name.eq_ignore_ascii_case(name.trim()))
                        {
                            let index = field.index;
                            APP.with_borrow_mut(|a| a.toggle_form_field(index));
                        }
                    }
                } else {
                    let lists: Vec<_> = fields
                        .iter()
                        .filter(|field| {
                            matches!(
                                field.kind,
                                rspdf::engine::FormFieldKind::Combo
                                    | rspdf::engine::FormFieldKind::List
                            ) && !field.read_only
                                && !field.options.is_empty()
                        })
                        .collect();
                    if lists.is_empty() {
                        APP.with_borrow_mut(|a| {
                            a.home_notice = Some(if a.english {
                                "No editable list field on this page".into()
                            } else {
                                "No hay lista editable en esta página".into()
                            });
                        });
                    } else {
                        let names: Vec<_> = lists.iter().map(|field| field.name.clone()).collect();
                        let prompt = format!("List field name ({}):", names.join(", "));
                        if let Some(name) = prompt_text(h, title, &prompt, &lists[0].name, english)
                            && let Some(field) = lists
                                .iter()
                                .find(|field| field.name.eq_ignore_ascii_case(name.trim()))
                        {
                            let options: Vec<_> = field
                                .options
                                .iter()
                                .enumerate()
                                .map(|(i, label)| format!("{i}: {label}"))
                                .collect();
                            let prompt = format!("Option ({}) :", options.join(", "));
                            if let Some(value) = prompt_text(h, title, &prompt, "0", english)
                                && let Ok(option) = value.trim().parse::<u32>()
                                && (option as usize) < field.options.len()
                            {
                                let (index, option) = (field.index, option);
                                APP.with_borrow_mut(|a| a.select_form_option(index, option));
                            }
                        }
                    }
                }
            }
        }
        if let Some(image) = open_watermark
            && APP.with_borrow_mut(Reader::content_edit_ready)
            && let Some(settings) = watermark_dialog::open(h, image, false)
        {
            APP.with_borrow_mut(|a| a.send_watermark(settings));
        }
        if open_ocr != 0 {
            match open_ocr {
                380..=383 | 386 | 387 => {
                    let info = APP.with_borrow(|a| {
                        if a.showing_home() {
                            return None;
                        }
                        let count = a.frame.as_ref().map_or(0, |frame| frame.count);
                        Some((a.english, a.tabs.path()?.to_path_buf(), count, a.view.page))
                    });
                    if let Some((english, path, count, page)) = info {
                        ocr_dialog::open(h, path, count, page, english);
                    }
                }
                384 => {
                    let info = APP.with_borrow(|a| {
                        if a.showing_home() {
                            return None;
                        }
                        let path = a.tabs.path()?;
                        let stem = path.file_stem().map_or_else(
                            || "documento".into(),
                            |s| s.to_string_lossy().into_owned(),
                        );
                        Some((a.english, format!("{stem}-ocr.txt")))
                    });
                    if let Some((english, name)) = info
                        && let Some(destination) = choose_export_path(h, english, &name)
                    {
                        APP.with_borrow_mut(|a| a.export_ocr_to(destination));
                    }
                }
                385 => APP.with_borrow_mut(|a| a.cancel_ocr()),
                _ => {}
            }
        }
        if open_insert_text {
            let (english, ok) = APP.with_borrow_mut(|a| (a.english, a.content_edit_ready()));
            if ok {
                let title = if english {
                    "Insert text"
                } else {
                    "Insertar texto"
                };
                let prompt = if english {
                    "Text to insert into the PDF (max 512 characters):"
                } else {
                    "Texto para insertar en el PDF (máx. 512 caracteres):"
                };
                if let Some(text) = prompt_text(h, title, prompt, "", english) {
                    APP.with_borrow_mut(|a| a.accept_insert_text(text));
                }
            }
        }
        if open_edit_text {
            let info = APP.with_borrow_mut(|a| {
                let selected = a.selected_object.clone();
                let object = selected.as_ref()?;
                if !a.object_is_current(object) || object.kind != PageObjectKind::Text {
                    return None;
                }
                if !object.text_editable {
                    a.home_notice = Some(if a.english {
                        "This text object cannot be edited safely (multi-line, missing font or unsupported encoding)".into()
                    } else {
                        "Este objeto de texto no se puede editar con seguridad (varias líneas, fuente ausente o codificación no admitida)".into()
                    });
                    return None;
                }
                if !a.content_edit_ready() {
                    return None;
                }
                Some((
                    a.english,
                    object.text.clone().unwrap_or_default(),
                ))
            });
            if let Some((english, current)) = info {
                let title = if english {
                    "Edit object text"
                } else {
                    "Editar texto del objeto"
                };
                let prompt = if english {
                    "Replacement text (single line, max 1024 characters):"
                } else {
                    "Texto de reemplazo (una línea, máx. 1024 caracteres):"
                };
                if let Some(text) = prompt_text(h, title, prompt, &current, english) {
                    APP.with_borrow_mut(|a| a.apply_object_text(text));
                }
            }
        }
        if open_props != 0 {
            let info = APP.with_borrow_mut(|a| {
                let Some(object) = a.selected_object.clone() else {
                    a.home_notice = Some(if a.english {
                        "Select an object on the page first".into()
                    } else {
                        "Selecciona primero un objeto de la página".into()
                    });
                    return None;
                };
                if !a.object_is_current(&object) {
                    a.clear_objects();
                    a.home_notice = Some(if a.english {
                        "The selection is no longer current".into()
                    } else {
                        "La selección ya no está vigente".into()
                    });
                    return None;
                }
                if open_props == 206 {
                    if !object.movable {
                        a.home_notice = Some(if a.english {
                            "This object type cannot be moved".into()
                        } else {
                            "Este tipo de objeto no se puede mover".into()
                        });
                        return None;
                    }
                    if !a.content_edit_ready() {
                        return None;
                    }
                    Some((
                        a.english,
                        206,
                        object.bounds.left * 100.0,
                        object.bounds.top * 100.0,
                        false,
                    ))
                } else {
                    if !object.resizable {
                        a.home_notice = Some(if a.english {
                            "Only simple images can be resized".into()
                        } else {
                            "Solo las imágenes sencillas se pueden escalar".into()
                        });
                        return None;
                    }
                    if !a.content_edit_ready() {
                        return None;
                    }
                    Some((
                        a.english,
                        207,
                        (object.bounds.right - object.bounds.left) * 100.0,
                        (object.bounds.bottom - object.bounds.top) * 100.0,
                        object.kind == PageObjectKind::Form
                            || object.matrix[1].abs() >= 1e-4
                            || object.matrix[2].abs() >= 1e-4,
                    ))
                }
            });
            if let Some((english, kind, first, second, uniform)) = info {
                let title = match (kind, english) {
                    (206, true) => "Position and rotation",
                    (206, false) => "Posición y rotación",
                    (_, true) => "Edit image size",
                    (_, false) => "Editar tamaño de imagen",
                };
                let rows = if kind == 206 {
                    if english {
                        vec![
                            ("X position (% of page)", first),
                            ("Y position (% of page)", second),
                            ("Additional rotation (°)", 0.0),
                        ]
                    } else {
                        vec![
                            ("Posición X (% de página)", first),
                            ("Posición Y (% de página)", second),
                            ("Giro adicional (°)", 0.0),
                        ]
                    }
                } else if uniform {
                    vec![(
                        if english {
                            "Width (% of page)"
                        } else {
                            "Ancho (% de página)"
                        },
                        first,
                    )]
                } else if english {
                    vec![("Width (% of page)", first), ("Height (% of page)", second)]
                } else {
                    vec![
                        ("Ancho (% de página)", first),
                        ("Alto (% de página)", second),
                    ]
                };
                if let Some(values) = prompt_numbers(h, title, &rows, english) {
                    APP.with_borrow_mut(|state| match (kind, values.as_slice()) {
                        (206, [x, y, rotation]) => state.apply_object_position(*x, *y, *rotation),
                        (207, [width]) => state.apply_object_size(*width, second),
                        (207, [width, height]) => state.apply_object_size(*width, *height),
                        _ => {}
                    });
                }
            }
        }
        if open_insert_image {
            let (english, ok) = APP.with_borrow_mut(|a| (a.english, a.content_edit_ready()));
            if ok && let Some(path) = choose_image_path(h, english) {
                match load_image_file(&path) {
                    Ok((data, width, height)) => {
                        APP.with_borrow_mut(|a| a.accept_insert_image(data, width, height));
                    }
                    Err(reason) => {
                        APP.with_borrow_mut(|a| {
                            a.home_notice = Some(if a.english {
                                format!("Could not insert the image: {reason}")
                            } else {
                                format!("No se pudo insertar la imagen: {reason}")
                            });
                        });
                    }
                }
            }
        }
        if text_size_action != 0 {
            select_text_size(h, text_size_action);
        }
        if let Some(annotations) = open_overflow {
            open_overflow_menu(h, annotations);
        }
        if open_save_as {
            let info = APP.with_borrow(|a| {
                if a.showing_home() {
                    return None;
                }
                let path = a.tabs.path()?.to_path_buf();
                let stem = path
                    .file_stem()
                    .map_or_else(|| "documento".into(), |s| s.to_string_lossy().into_owned());
                Some((a.english, path, format!("{stem}-anotado.pdf")))
            });
            if let Some((english, path, name)) = info
                && let Some(destination) = choose_pdf_save_path(h, english, &name, path.parent())
            {
                APP.with_borrow_mut(|a| a.save_reader_as_to(destination));
            }
        }
        if open_tool == 23 {
            let english = APP.with_borrow(|a| a.english);
            tools::open_combine(h, english);
        } else if open_tool == 24 {
            let info = APP.with_borrow(|a| {
                let id = a.tabs.active?;
                let path = a.tabs.path()?.to_path_buf();
                let count = a
                    .tab_states
                    .get(&id)
                    .map(|state| state.page_count)
                    .filter(|count| *count > 0)
                    .or_else(|| a.frame.as_ref().map(|frame| frame.count))?;
                Some((id, path, count, a.english))
            });
            if let Some((doc, path, count, english)) = info {
                tools::open_divide(h, doc, path, count, english);
            }
        }
        if let Some((ticket, wrong)) = APP.with_borrow_mut(|a| a.password_prompt.take()) {
            let info = APP.with_borrow(|a| a.accepts(ticket).then_some(a.english));
            if let Some(english) = info {
                SetWindowTextW(h, wide(&title).as_ptr());
                let title = if english {
                    "Protected PDF"
                } else {
                    "PDF protegido"
                };
                let prompt = match (english, wrong) {
                    (true, true) => "Incorrect password. Try again.",
                    (false, true) => "Contraseña incorrecta. Inténtalo de nuevo.",
                    (true, false) => "Enter the password to open this PDF.",
                    (false, false) => "Introduce la contraseña para abrir el PDF.",
                };
                if let Some(text) = prompt_note(h, title, prompt, "", english, true) {
                    APP.with_borrow_mut(|a| {
                        if !a.accepts(ticket) {
                            return;
                        }
                        let Some(password) = rspdf::engine::Password::from_text(text) else {
                            a.view.error = Some(
                                if english {
                                    "Invalid password input"
                                } else {
                                    "Contraseña no válida"
                                }
                                .into(),
                            );
                            return;
                        };
                        let Some(path) = a.tabs.path().map(PathBuf::from) else {
                            return;
                        };
                        let cancel = Cancellation::default();
                        if a.jobs.as_ref().is_some_and(|jobs| {
                            jobs.send(Request::Unlock {
                                id: ticket,
                                path,
                                password,
                                cancel: cancel.clone(),
                            })
                            .is_ok()
                        }) {
                            a.cancel = Some(cancel);
                            a.pending = true;
                        }
                    });
                }
            }
        }
        let close_save_error = APP.with_borrow_mut(|a| a.close_save_error.take());
        if let Some(message) = close_save_error {
            let label = if APP.with_borrow(|a| a.english) {
                "OK"
            } else {
                "Aceptar"
            };
            confirm_dialog(h, "RSPDF", &message, &[(1, label)]);
        }
        if refresh_selection {
            home::refresh_selection(h);
        }
        if id == 0x111 && cmd == searchbar::CMD_FIND && APP.with_borrow(|a| a.search_open) {
            let controls = APP.with_borrow(|a| a.search_controls);
            searchbar::focus(&controls);
            SendMessageW(controls.edit, 0x00B1, 0, -1);
        } else if id == 0x111 && cmd == searchbar::CLOSE_ID {
            SetFocus(h);
        }
        if confirm_clear {
            let (english, has_entries) =
                APP.with_borrow(|a| (a.english, !a.history.entries.is_empty()));
            if has_entries {
                let (message, caption) = if english {
                    (
                        "Clear all recent document history? PDF files will not be deleted.",
                        "RSPDF",
                    )
                } else {
                    (
                        "¿Limpiar todo el historial de documentos recientes? Los archivos PDF no se eliminarán.",
                        "RSPDF",
                    )
                };
                let previous_focus = GetFocus();
                if confirm_decision(
                    h,
                    caption,
                    message,
                    if english {
                        "Clear history"
                    } else {
                        "Limpiar historial"
                    },
                    english,
                ) {
                    APP.with_borrow_mut(|a| a.clear_history());
                } else if previous_focus != 0
                    && IsWindowVisible(previous_focus) != 0
                    && IsWindowEnabled(previous_focus) != 0
                {
                    SetFocus(previous_focus);
                }
            }
        }
        let (controls, page) = APP.with_borrow(|a| (a.controls.clone(), a.navigation_state()));
        if id == 5 {
            toolbar::layout(h, &controls, r[2], dpi);
        }
        toolbar::refresh(h, &controls, page);
        let refresh_tabs = refresh_tabs || tabs_dirty;
        if refresh_tabs {
            sync_tabbar(h, r[2], dpi);
        }
        if refresh_tabs || id == READY || matches!(cmd, 21) {
            sync_home(h, r, dpi);
        }
        if id == 5
            || id == READY
            || refresh_tabs
            || (id == 0x111 && matches!(cmd, searchbar::CMD_FIND | searchbar::CLOSE_ID))
        {
            sync_searchbar(h, r, dpi);
        }
        if id == 5 || id == READY || refresh_tabs || id == 0x111 || matches!(id, 0x201..=0x203) {
            sync_annotation_bar(h, r, dpi);
        }
        if tabs_dirty {
            APP.with_borrow_mut(|a| a.tabs_dirty = false);
        }
        SetWindowTextW(h, wide(&title).as_ptr());
        InvalidateRect(h, null(), 0);
        0
    }
}
#[allow(clashing_extern_declarations)]
#[link(name = "user32")]
unsafe extern "system" {
    fn GetWindowRect(window: H, rect: *mut [i32; 4]) -> i32;
    fn GetDlgItem(window: H, id: i32) -> H;
    fn IsWindow(window: H) -> i32;
    fn SetForegroundWindow(window: H) -> i32;
    fn GetWindowTextLengthW(window: H) -> i32;
}

thread_local! {
    static NOTE_EDIT: std::cell::Cell<H> = const { std::cell::Cell::new(0) };
    static NOTE_RESULT: RefCell<Option<Option<String>>> = const { RefCell::new(None) };
}

fn annotation_kind_label(kind: AnnotationKind, english: bool) -> &'static str {
    match (kind, english) {
        (AnnotationKind::Highlight, false) => "Resaltado",
        (AnnotationKind::Highlight, true) => "Highlight",
        (AnnotationKind::Underline, false) => "Subrayado",
        (AnnotationKind::Underline, true) => "Underline",
        (AnnotationKind::Strikeout, false) => "Tachado",
        (AnnotationKind::Strikeout, true) => "Strikeout",
        (AnnotationKind::Text, false) => "Nota",
        (AnnotationKind::Text, true) => "Note",
        (AnnotationKind::Rectangle, false) => "Rectángulo",
        (AnnotationKind::Rectangle, true) => "Rectangle",
        (AnnotationKind::Circle, false) => "Elipse",
        (AnnotationKind::Circle, true) => "Ellipse",
        (AnnotationKind::Line, false) => "Línea",
        (AnnotationKind::Line, true) => "Line",
        (AnnotationKind::Arrow, false) => "Flecha",
        (AnnotationKind::Arrow, true) => "Arrow",
        (AnnotationKind::Ink, false) => "Dibujo libre",
        (AnnotationKind::Ink, true) => "Freehand",
    }
}

struct SignatureDialogState {
    english: bool,
    dpi: i32,
    method: u8,
    points: Vec<Vec<(i32, i32)>>,
    drawing: Option<Vec<(i32, i32)>>,
    image: Option<SignatureImage>,
    remove_white: bool,
    paint_buffer: Option<PaintBuffer>,
    stroke_width: i32,
    color_index: u8,
    font_index: u8,
    last_name: String,
}

type SignaturePreview = (Option<Vec<u8>>, chrome::PreviewBitmap, bool, bool);

struct SignatureImage {
    original: (Vec<u8>, u32, u32),
    size: (i32, i32),
    pixels: Vec<u8>,
    filtered: Option<Vec<u8>>,
    preview: chrome::PreviewBitmap,
    transparent: bool,
    visible: bool,
}

impl SignatureImage {
    fn load(path: &std::path::Path, remove_white: bool) -> Result<Self, String> {
        let original = load_image_file(path)?;
        let scale = (1400.0 / f64::from(original.1.max(original.2))).min(1.0);
        let w = (f64::from(original.1) * scale).round().max(1.0) as i32;
        let h = (f64::from(original.2) * scale).round().max(1.0) as i32;
        let mut pixels = vec![0; (w * h * 4) as usize];
        chrome::PreviewBitmap::decode_image(&original.0, w, h, &mut pixels, false)
            .ok_or("PNG/JPEG decode failed")?;
        let (filtered, preview, transparent, visible) =
            Self::preview(&pixels, (w, h), remove_white)?;
        Ok(Self {
            original,
            size: (w, h),
            pixels,
            filtered,
            preview,
            transparent,
            visible,
        })
    }

    fn preview(
        pixels: &[u8],
        (w, h): (i32, i32),
        remove_white: bool,
    ) -> Result<SignaturePreview, String> {
        let filtered = remove_white.then(|| {
            let mut pixels = pixels.to_vec();
            signature_remove_white(&mut pixels);
            pixels
        });
        let display = filtered.as_deref().unwrap_or(pixels);
        let transparent = display
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] < 255);
        let visible = display.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0);
        let preview = chrome::PreviewBitmap::from_bgra(w, h, display, true)
            .ok_or("Could not prepare the image preview")?;
        Ok((filtered, preview, transparent, visible))
    }

    fn set_filter(&mut self, remove_white: bool) -> Result<(), String> {
        let (filtered, preview, transparent, visible) =
            Self::preview(&self.pixels, self.size, remove_white)?;
        self.filtered = filtered;
        self.preview = preview;
        self.transparent = transparent;
        self.visible = visible;
        Ok(())
    }

    fn insertion(&self) -> Result<(Vec<u8>, u32, u32), String> {
        let Some(pixels) = &self.filtered else {
            return Ok(self.original.clone());
        };
        let (w, h) = self.size;
        let bottom_up: Vec<u8> = pixels
            .chunks_exact(w as usize * 4)
            .rev()
            .flatten()
            .copied()
            .collect();
        signature_png(w, h, &bottom_up)
    }
}

fn signature_remove_white(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let low = pixel[0].min(pixel[1]).min(pixel[2]);
        let high = pixel[0].max(pixel[1]).max(pixel[2]);
        // Remove a neutral white matte softly. Leave saturated colors and
        // existing transparent artwork outside the matte range untouched.
        if pixel[3] == 0 || low <= 224 || high - low > 16 {
            continue;
        }
        let coverage = u16::from(246u8.saturating_sub(low)) * 255 / 22;
        if coverage == 0 {
            pixel[3] = 0;
            continue;
        }
        for channel in &mut pixel[..3] {
            let ink = u16::from(255 - *channel) * 255 / coverage;
            *channel = 255 - ink.min(255) as u8;
        }
        pixel[3] = ((u16::from(pixel[3]) * coverage + 127) / 255) as u8;
    }
}

#[test]
fn signature_white_matte_preserves_ink_and_alpha() {
    let mut pixels = [
        255, 255, 255, 255, 247, 247, 247, 96, 235, 235, 235, 128, 20, 35, 210, 127, 30, 70, 120, 0,
    ];
    signature_remove_white(&mut pixels);
    assert_eq!(pixels[3], 0);
    assert_eq!(pixels[7], 0);
    assert!((1..128).contains(&pixels[11]));
    assert!(pixels[8] < 235);
    assert_eq!(pixels[12..], [20, 35, 210, 127, 30, 70, 120, 0]);
    let (png, _, _) = signature_png(5, 1, &pixels).unwrap();
    let decoded = rspdf::png::decode_rgba(&png).unwrap();
    assert_eq!((decoded.width, decoded.height), (5, 1));
    assert_eq!(
        decoded
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| pixel[3])
            .collect::<Vec<_>>(),
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| pixel[3])
            .collect::<Vec<_>>()
    );
}

fn signature_png(w: i32, h: i32, pixels: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let data = rspdf::encode::encode_png_alpha_memory(w, h, pixels)?;
    if data.len() > MAX_IMAGE_BYTES {
        return Err("The signature image is too large".into());
    }
    Ok((data, w as u32, h as u32))
}

const SIGNATURE_COLORS: [(u8, u8, u8); 5] = [
    (32, 32, 32),
    (24, 82, 166),
    (178, 38, 48),
    (28, 122, 74),
    (198, 108, 20),
];

fn signature_colorref(index: u8) -> u32 {
    let (r, g, b) = SIGNATURE_COLORS[usize::from(index).min(SIGNATURE_COLORS.len() - 1)];
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}

static SIGNATURE_STATE: std::sync::Mutex<Option<SignatureDialogState>> =
    std::sync::Mutex::new(None);
static FORM_FIELDS: std::sync::Mutex<Vec<rspdf::engine::FormField>> =
    std::sync::Mutex::new(Vec::new());

fn signature_canvas(h: H, method: u8) -> [i32; 4] {
    let mut rect = [0i32; 4];
    // SAFETY: live dialog client rectangle.
    unsafe {
        GetClientRect(h, &mut rect);
    }
    let dpi = dpi_of(h);
    let margin = win::dip(dpi, 16);
    let top = win::dip(dpi, if method == 2 { 132 } else { 99 });
    let bottom = (rect[3] - win::dip(dpi, 59)).max(top);
    [margin, top, (rect[2] - margin).max(margin), bottom]
}

fn signature_point_inside(canvas: [i32; 4], point: (i32, i32)) -> bool {
    point.0 >= canvas[0] && point.0 <= canvas[2] && point.1 >= canvas[1] && point.1 <= canvas[3]
}

fn signature_field(h: H, id: i32) -> String {
    let mut buffer = [0u16; 513];
    // SAFETY: the edit is owned by this live dialog.
    let len =
        unsafe { GetWindowTextW(GetDlgItem(h, id), buffer.as_mut_ptr(), buffer.len() as i32) };
    String::from_utf16_lossy(&buffer[..len.max(0) as usize])
}

const SIGNATURE_TEXT_LIMIT: usize = 120;

fn signature_name(h: H) -> String {
    // SAFETY: this is the dialog's single-line edit. Read the whole input
    // so an over-limit paste can be rejected without truncating the name.
    unsafe {
        let edit = GetDlgItem(h, 105);
        let len = GetWindowTextLengthW(edit).max(0) as usize;
        let mut buffer = vec![0; len + 1];
        let read = GetWindowTextW(edit, buffer.as_mut_ptr(), buffer.len() as i32);
        String::from_utf16_lossy(&buffer[..read.max(0) as usize])
    }
}

fn signature_text(h: H) -> Option<(String, i32)> {
    let text = signature_name(h);
    let size = signature_field(h, 141).trim().parse::<i32>().ok()?;
    (!text.trim().is_empty()
        && text.chars().count() <= SIGNATURE_TEXT_LIMIT
        && !text.contains(['\r', '\n'])
        && (8..=96).contains(&size))
    .then_some((text, size))
}

fn signature_font(index: u8) -> rspdf::engine::TextFont {
    match index {
        1 => rspdf::engine::TextFont::Times,
        2 => rspdf::engine::TextFont::Courier,
        _ => rspdf::engine::TextFont::Helvetica,
    }
}

fn signature_paint(h: H) {
    let Ok(mut guard) = SIGNATURE_STATE.lock() else {
        return;
    };
    let Some(state) = guard.as_mut() else {
        return;
    };
    let colors = PALETTE.get();
    let [x, y, right, bottom] = signature_canvas(h, state.method);
    let canvas = [x, y, right, bottom];
    let dpi = dpi_of(h);
    let text = (state.method == 2).then(|| signature_text(h)).flatten();
    // SAFETY: the DC and clip are live until EndPaint.
    unsafe {
        let mut paint = [0u64; 9];
        let dc = BeginPaint(h, &mut paint);
        let mut client = [0; 4];
        GetClientRect(h, &mut client);
        let mut dirty = client;
        GetClipBox(dc, &mut dirty);
        let mut buffer = state.paint_buffer.take();
        PaintBuffer::resize(&mut buffer, dc, client[2], client[3]);
        let draw = |dc| {
            chrome::fill(dc, client, colors.surface);
            if state.method == 2 {
                let input = [dip(dpi, 16), dip(dpi, 49), dip(dpi, 448), dip(dpi, 83)];
                let border = if GetFocus() == GetDlgItem(h, 105) {
                    colors.selection_marker
                } else {
                    colors.text
                };
                chrome::rounded(dc, input, border, dip(dpi, 10));
                let line = dip(dpi, 1).max(1);
                chrome::rounded(
                    dc,
                    [
                        input[0] + line,
                        input[1] + line,
                        input[2] - line,
                        input[3] - line,
                    ],
                    colors.panel,
                    dip(dpi, 8),
                );
            }
            let footer = client[3] - dip(dpi, 49);
            chrome::fill(dc, [0, footer, client[2], footer + 1], colors.border);
            if right <= x || bottom <= y {
                return true;
            }
            chrome::rounded(
                dc,
                canvas,
                if state.method == 1 {
                    colors.panel
                } else {
                    0x00ff_ffff
                },
                dip(dpi, 10),
            );
            let saved = SaveDC(dc);
            if saved == 0 {
                return true;
            }
            IntersectClipRect(dc, x, y, right, bottom);
            match state.method {
                0 => {
                    let pen = CreatePen(
                        0,
                        dip(dpi, state.stroke_width).max(1),
                        signature_colorref(state.color_index),
                    );
                    if pen != 0 {
                        let previous = SelectObject(dc, pen);
                        for stroke in state.points.iter().chain(state.drawing.iter()) {
                            let points: Vec<[i32; 2]> =
                                stroke.iter().map(|&(x, y)| [x, y]).collect();
                            if points.len() >= 2 {
                                Polyline(dc, points.as_ptr(), points.len() as i32);
                            } else if let Some([x, y]) = points.first() {
                                MoveToEx(dc, *x, *y, null_mut());
                                LineTo(dc, x + 1, y + 1);
                            }
                        }
                        SelectObject(dc, previous);
                        DeleteObject(pen);
                    }
                }
                1 => {
                    if let Some(image) = &state.image {
                        let (w, h) = image.size;
                        let scale = (f64::from(right - x) / f64::from(w))
                            .min(f64::from(bottom - y) / f64::from(h));
                        let w = (f64::from(w) * scale).round().max(1.0) as i32;
                        let h = (f64::from(h) * scale).round().max(1.0) as i32;
                        let left = (x + right - w) / 2;
                        let top = (y + bottom - h) / 2;
                        if image.transparent {
                            let tile = dip(dpi, 8).max(1);
                            for (row, ty) in (top..top + h).step_by(tile as usize).enumerate() {
                                for (column, tx) in
                                    (left..left + w).step_by(tile as usize).enumerate()
                                {
                                    let color = if (row + column) % 2 == 0 {
                                        0x00e8_e8e8
                                    } else {
                                        0x00bf_bfbf
                                    };
                                    chrome::fill(
                                        dc,
                                        [
                                            tx,
                                            ty,
                                            (tx + tile).min(left + w),
                                            (ty + tile).min(top + h),
                                        ],
                                        color,
                                    );
                                }
                            }
                        }
                        image.preview.paint(
                            dc,
                            [left, top, left + w, top + h],
                            255,
                            image.transparent,
                        );
                    }
                }
                _ => {
                    if let Some((text, size)) = &text {
                        let px = ((size * dpi + 36) / 72).max(1);
                        let pad = dip(dpi, 12);
                        chrome::signature_text_preview(
                            dc,
                            [x + pad, y + pad, right - pad, bottom - pad],
                            text,
                            signature_colorref(state.color_index),
                            (signature_font(state.font_index), px),
                        );
                    }
                }
            }
            RestoreDC(dc, saved);
            true
        };
        if buffer
            .as_ref()
            .and_then(|buffer| buffer.present(dc, dirty, draw))
            .is_none()
        {
            draw(dc);
        }
        state.paint_buffer = buffer;
        EndPaint(h, &paint);
    }
}

fn signature_status(h: H, text: &str) {
    // SAFETY: the status control belongs to this dialog.
    unsafe {
        SetWindowTextW(GetDlgItem(h, 106), wide(text).as_ptr());
    }
}

fn signature_refresh(h: H) {
    let Some((method, has_image, valid)) = SIGNATURE_STATE.lock().ok().and_then(|guard| {
        let state = guard.as_ref()?;
        let valid = match state.method {
            0 => !state.points.is_empty(),
            1 => state.image.as_ref().is_some_and(|image| image.visible),
            _ => signature_text(h).is_some(),
        };
        Some((state.method, state.image.is_some(), valid))
    }) else {
        return;
    };
    // SAFETY: controls are children of this dialog.
    unsafe {
        EnableWindow(GetDlgItem(h, 1), i32::from(valid));
        EnableWindow(GetDlgItem(h, 112), i32::from(has_image));
        if method == 2 {
            let count = signature_name(h).chars().count();
            SetWindowTextW(
                GetDlgItem(h, 144),
                wide(&format!("{count} / {SIGNATURE_TEXT_LIMIT}")).as_ptr(),
            );
        }
        InvalidateRect(h, &signature_canvas(h, method), 0);
    }
}

fn signature_name_changed(h: H) {
    let name = signature_name(h);
    let restored = {
        let Ok(mut guard) = SIGNATURE_STATE.lock() else {
            return;
        };
        let Some(state) = guard.as_mut() else {
            return;
        };
        if name.chars().count() <= SIGNATURE_TEXT_LIMIT {
            state.last_name = name;
            None
        } else {
            Some((state.last_name.clone(), state.english))
        }
    };
    if let Some((previous, english)) = restored {
        // Restore the whole pre-edit value. WM_SETTEXT can send EN_CHANGE
        // synchronously, so the signature state is unlocked here.
        unsafe {
            let edit = GetDlgItem(h, 105);
            SetWindowTextW(edit, wide(&previous).as_ptr());
            let end = previous.encode_utf16().count();
            SendMessageW(edit, 0xb1, end, end as H);
        }
        signature_status(
            h,
            if english {
                "Name unchanged. Maximum: 120 characters."
            } else {
                "Nombre intacto. Máximo: 120 caracteres."
            },
        );
    } else {
        signature_status(h, "");
    }
    signature_refresh(h);
}

fn signature_set_method(h: H, method: u8) {
    signature_end_stroke(h, false);
    if let Ok(mut guard) = SIGNATURE_STATE.lock()
        && let Some(state) = guard.as_mut()
    {
        state.method = method;
    }
    let dpi = dpi_of(h);
    // SAFETY: controls belong to the dialog and are only shown in their own mode.
    unsafe {
        for id in [108, 110, 121, 122, 123] {
            ShowWindow(GetDlgItem(h, id), if method == 0 { 5 } else { 0 });
        }
        for id in [111, 112] {
            ShowWindow(GetDlgItem(h, id), if method == 1 { 5 } else { 0 });
        }
        for id in [105, 140, 141, 142, 143, 144] {
            ShowWindow(GetDlgItem(h, id), if method == 2 { 5 } else { 0 });
        }
        let y = if method == 2 { 90 } else { 54 };
        for id in [109, 131, 132, 133, 134, 135] {
            let (x, offset, width, height) = if id == 109 {
                (211, 6, 36, 24)
            } else {
                (250 + (id - 131) * 36, 0, 30, 30)
            };
            MoveWindow(
                GetDlgItem(h, id),
                dip(dpi, x),
                dip(dpi, y + offset),
                dip(dpi, width),
                dip(dpi, height),
                0,
            );
            ShowWindow(GetDlgItem(h, id), if method == 1 { 0 } else { 5 });
        }
        InvalidateRect(h, null(), 0);
    }
    signature_status(h, "");
    signature_refresh(h);
}

fn signature_load_image(h: H) {
    let Some((english, remove_white)) = SIGNATURE_STATE.lock().ok().and_then(|guard| {
        guard
            .as_ref()
            .map(|state| (state.english, state.remove_white))
    }) else {
        return;
    };
    let Some(path) = choose_image_path(h, english) else {
        return;
    };
    match SignatureImage::load(&path, remove_white) {
        Ok(image) => {
            if let Ok(mut guard) = SIGNATURE_STATE.lock()
                && let Some(state) = guard.as_mut()
            {
                state.image = Some(image);
            }
            signature_status(h, "");
            signature_refresh(h);
        }
        Err(reason) => signature_status(h, &reason),
    }
}

fn signature_rasterize(h: H, state: &SignatureDialogState) -> Result<(Vec<u8>, u32, u32), String> {
    let canvas = signature_canvas(h, 0);
    let width = 600i32;
    let height = 200i32;
    // Transparent RGBA canvas; only the strokes carry alpha.
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let canvas_w = f64::from((canvas[2] - canvas[0]).max(1));
    let canvas_h = f64::from((canvas[3] - canvas[1]).max(1));
    let scale = (f64::from(width) / canvas_w).min(f64::from(height) / canvas_h);
    let offset_x = (f64::from(width) - canvas_w * scale) / 2.0;
    let offset_y = (f64::from(height) - canvas_h * scale) / 2.0;
    let map = |p: (i32, i32)| -> (f64, f64) {
        (
            (f64::from(p.0 - canvas[0]) * scale + offset_x).clamp(0.0, f64::from(width - 1)),
            (f64::from(p.1 - canvas[1]) * scale + offset_y).clamp(0.0, f64::from(height - 1)),
        )
    };
    let (red, green, blue) =
        SIGNATURE_COLORS[usize::from(state.color_index).min(SIGNATURE_COLORS.len() - 1)];
    let radius = (f64::from(dip(dpi_of(h), state.stroke_width)) * 0.5 * scale).max(1.0);
    let mut plot_segment = |x0: f64, y0: f64, x1: f64, y1: f64| {
        let dx = x1 - x0;
        let dy = y1 - y0;
        let length_sq = dx * dx + dy * dy;
        let min_x = (x0.min(x1) - radius - 1.0).floor().max(0.0) as i32;
        let max_x = (x0.max(x1) + radius + 1.0).ceil().min(f64::from(width - 1)) as i32;
        let min_y = (y0.min(y1) - radius - 1.0).floor().max(0.0) as i32;
        let max_y = (y0.max(y1) + radius + 1.0)
            .ceil()
            .min(f64::from(height - 1)) as i32;
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let cx = f64::from(px);
                let cy = f64::from(py);
                let t = if length_sq > 0.0001 {
                    (((cx - x0) * dx + (cy - y0) * dy) / length_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let nearest_x = x0 + dx * t;
                let nearest_y = y0 + dy * t;
                let distance = ((cx - nearest_x).powi(2) + (cy - nearest_y).powi(2)).sqrt();
                let coverage = (radius + 0.5 - distance).clamp(0.0, 1.0);
                if coverage <= 0.0 {
                    continue;
                }
                let row = height - 1 - py;
                let offset = ((row * width + px) * 4) as usize;
                let alpha = (coverage * 255.0).round() as u8;
                if alpha >= pixels[offset + 3] {
                    pixels[offset] = blue;
                    pixels[offset + 1] = green;
                    pixels[offset + 2] = red;
                    pixels[offset + 3] = alpha;
                }
            }
        }
    };
    for stroke in &state.points {
        if stroke.is_empty() {
            continue;
        }
        let (x, y) = map(stroke[0]);
        plot_segment(x, y, x, y);
        for pair in stroke.windows(2) {
            let (x0, y0) = map(pair[0]);
            let (x1, y1) = map(pair[1]);
            // Smooth subdivided polyline with round joins.
            let steps = ((x1 - x0).abs().max((y1 - y0).abs())).ceil().max(1.0) as i32;
            let mut previous = (x0, y0);
            for step in 1..=steps {
                let t = f64::from(step) / f64::from(steps);
                let next = (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
                plot_segment(previous.0, previous.1, next.0, next.1);
                previous = next;
            }
        }
    }
    signature_png(width, height, &pixels)
}

enum VisualSignature {
    Image(Vec<u8>, u32, u32),
    Text(String, i32, u8, u8),
}

fn signature_commit(h: H) {
    let result = SIGNATURE_STATE.lock().ok().and_then(|guard| {
        let state = guard.as_ref()?;
        match state.method {
            0 if !state.points.is_empty() => Some(
                signature_rasterize(h, state)
                    .map(|(data, w, h)| VisualSignature::Image(data, w, h)),
            ),
            1 => state
                .image
                .as_ref()
                .filter(|image| image.visible)
                .map(|image| {
                    image
                        .insertion()
                        .map(|(data, w, h)| VisualSignature::Image(data, w, h))
                }),
            2 => signature_text(h).map(|(text, size)| {
                Ok(VisualSignature::Text(
                    text,
                    size,
                    state.font_index,
                    state.color_index,
                ))
            }),
            _ => None,
        }
    });
    match result {
        Some(Ok(VisualSignature::Image(data, width, height))) => {
            APP.with_borrow_mut(|a| a.accept_insert_image(data, width, height));
        }
        Some(Ok(VisualSignature::Text(text, size, font, color))) => APP.with_borrow_mut(|a| {
            a.insert_text_font = signature_font(font);
            a.insert_text_size = size as f32;
            let (red, green, blue) = SIGNATURE_COLORS[usize::from(color)];
            a.insert_text_color = Some(AnnotationColor {
                red,
                green,
                blue,
                alpha: 255,
            });
            a.begin_text_placement(text, true);
        }),
        Some(Err(reason)) => {
            signature_status(h, &reason);
            return;
        }
        None => return,
    }
    // SAFETY: the dialog is still live.
    unsafe {
        DestroyWindow(h);
    }
}

fn signature_end_stroke(h: H, keep: bool) -> bool {
    let active = SIGNATURE_STATE.lock().ok().is_some_and(|mut guard| {
        let Some(state) = guard.as_mut() else {
            return false;
        };
        let Some(stroke) = state.drawing.take() else {
            return false;
        };
        if keep {
            state.points.push(stroke);
        }
        true
    });
    if active {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetCapture() -> H;
        }
        // ReleaseCapture can notify this window synchronously, outside the lock.
        unsafe {
            if GetCapture() == h {
                ReleaseCapture();
            }
        }
        signature_refresh(h);
    }
    active
}

fn signature_choose_font(h: H) {
    const NAMES: [&str; 3] = ["Helvetica", "Times", "Courier"];
    let selected = SIGNATURE_STATE
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|state| usize::from(state.font_index)))
        .unwrap_or_default();
    // SAFETY: the temporary popup is owned and destroyed here.
    let selection = unsafe {
        let menu = CreatePopupMenu();
        if menu == 0 {
            return;
        }
        for (index, name) in NAMES.iter().enumerate() {
            AppendMenuW(
                menu,
                if index == selected { 8 } else { 0 },
                index + 1,
                wide(name).as_ptr(),
            );
        }
        let mut rect = [0; 4];
        GetWindowRect(GetDlgItem(h, 140), &mut rect);
        let choice = TrackPopupMenu(menu, 0x102, rect[0], rect[3], 0, h, null());
        DestroyMenu(menu);
        choice as usize
    };
    if let Some(name) = selection.checked_sub(1).and_then(|index| NAMES.get(index)) {
        if let Ok(mut guard) = SIGNATURE_STATE.lock()
            && let Some(state) = guard.as_mut()
        {
            state.font_index = (selection - 1) as u8;
        }
        // SAFETY: the owner-drawn button is still live.
        unsafe {
            SetWindowTextW(GetDlgItem(h, 140), wide(&format!("{name} ▾")).as_ptr());
        }
        signature_refresh(h);
    }
}

fn signature_command(h: H, command: usize) {
    match command {
        101 => signature_set_method(h, 0),
        102 => signature_set_method(h, 1),
        104 => signature_set_method(h, 2),
        111 => signature_load_image(h),
        140 => signature_choose_font(h),
        1 => signature_commit(h),
        2 => unsafe {
            DestroyWindow(h);
        },
        _ => {
            let Ok(mut guard) = SIGNATURE_STATE.lock() else {
                return;
            };
            let Some(state) = guard.as_mut() else {
                return;
            };
            match command {
                110 => state.points.clear(),
                112 => {
                    let remove_white = !state.remove_white;
                    if let Some(image) = state.image.as_mut() {
                        if let Err(reason) = image.set_filter(remove_white) {
                            drop(guard);
                            signature_status(h, &reason);
                            return;
                        }
                        state.remove_white = remove_white;
                    }
                }
                121..=123 => state.stroke_width = [2, 4, 7][command - 121],
                131..=135 => state.color_index = (command - 131) as u8,
                _ => {}
            }
            drop(guard);
            signature_refresh(h);
            if matches!(command, 112 | 121..=123 | 131..=135) {
                // SAFETY: refresh owner-drawn selection indicators.
                unsafe {
                    InvalidateRect(h, null(), 0);
                }
            }
        }
    }
}

fn signature_draw_selector(item: &DrawItem) {
    let colors = PALETTE.get();
    let dpi = dpi_of(item.window);
    let (stroke_width, color_index) = SIGNATURE_STATE
        .lock()
        .ok()
        .and_then(|guard| {
            guard
                .as_ref()
                .map(|state| (state.stroke_width, state.color_index))
        })
        .unwrap_or((4, 0));
    if (121..=123).contains(&item.control) {
        let selected = match item.control {
            121 => stroke_width == 2,
            122 => stroke_width == 4,
            _ => stroke_width == 7,
        };
        let hot = item.state & 1 != 0;
        let background = if selected || hot {
            colors.selection
        } else {
            colors.panel
        };
        chrome::fill(item.dc, item.rect, colors.surface);
        chrome::rounded(item.dc, item.rect, background, win::dip(dpi, 8));
        let line_width = win::dip(
            dpi,
            match item.control {
                121 => 2,
                122 => 4,
                _ => 7,
            },
        )
        .max(1);
        let line_color = if selected {
            colors.selection_text
        } else {
            colors.text
        };
        // SAFETY: owner-draw DC is live during the message; pen is deleted after use.
        unsafe {
            let pen = CreatePen(0, line_width, line_color);
            if pen != 0 {
                let old = SelectObject(item.dc, pen);
                let middle = (item.rect[1] + item.rect[3]) / 2;
                MoveToEx(item.dc, item.rect[0] + win::dip(dpi, 8), middle, null_mut());
                LineTo(item.dc, item.rect[2] - win::dip(dpi, 8), middle);
                SelectObject(item.dc, old);
                DeleteObject(pen);
            }
        }
        return;
    }
    let index = (item.control - 131) as u8;
    let selected = color_index == index;
    chrome::fill(item.dc, item.rect, colors.surface);
    let inset = if selected {
        win::dip(dpi, 2)
    } else {
        win::dip(dpi, 4)
    };
    if selected {
        let ring = [
            item.rect[0] + inset,
            item.rect[1] + inset,
            item.rect[2] - inset,
            item.rect[3] - inset,
        ];
        chrome::rounded(item.dc, ring, colors.text, ring[3] - ring[1]);
    } else {
        let _ = inset;
    }
    let pad = win::dip(dpi, if selected { 5 } else { 4 });
    let circle = [
        item.rect[0] + pad,
        item.rect[1] + pad,
        item.rect[2] - pad,
        item.rect[3] - pad,
    ];
    chrome::rounded(
        item.dc,
        circle,
        signature_colorref(index),
        circle[3] - circle[1],
    );
}

fn signature_footer(h: H) {
    let dpi = dpi_of(h);
    let mut rect = [0; 4];
    // SAFETY: the dialog owns all three footer controls.
    unsafe {
        GetClientRect(h, &mut rect);
        let y = (rect[3] - dip(dpi, 41)).max(0);
        let right = rect[2] - dip(dpi, 16);
        for (id, offset, width) in [(1, 261, 144), (2, 109, 109)] {
            MoveWindow(
                GetDlgItem(h, id),
                right - dip(dpi, offset),
                y,
                dip(dpi, width),
                dip(dpi, 31),
                1,
            );
        }
        MoveWindow(
            GetDlgItem(h, 106),
            dip(dpi, 16),
            y + dip(dpi, 5),
            (right - dip(dpi, 287)).max(0),
            dip(dpi, 22),
            1,
        );
    }
}

fn signature_rescale(h: H, dpi: i32, rect: [i32; 4]) {
    signature_end_stroke(h, true);
    let Some(old) = SIGNATURE_STATE.lock().ok().and_then(|mut guard| {
        let state = guard.as_mut()?;
        let old = std::mem::replace(&mut state.dpi, dpi);
        for (x, y) in state.points.iter_mut().flatten() {
            *x = (*x * dpi + old / 2) / old;
            *y = (*y * dpi + old / 2) / old;
        }
        Some(old)
    }) else {
        return;
    };
    let scale = |value: i32| (value * dpi + old / 2) / old;
    // SAFETY: the suggested rectangle was copied from WM_DPICHANGED;
    // the numeric control IDs belong exclusively to this dialog.
    unsafe {
        SetWindowPos(
            h,
            0,
            rect[0],
            rect[1],
            rect[2] - rect[0],
            rect[3] - rect[1],
            0x14,
        );
        for id in [
            101, 102, 104, 105, 108, 109, 110, 111, 112, 121, 122, 123, 131, 132, 133, 134, 135,
            140, 141, 142, 143, 144,
        ] {
            let control = GetDlgItem(h, id);
            let mut bounds = [0; 4];
            GetWindowRect(control, &mut bounds);
            let mut origin = [bounds[0], bounds[1]];
            ScreenToClient(h, &mut origin);
            MoveWindow(
                control,
                scale(origin[0]),
                scale(origin[1]),
                scale(bounds[2] - bounds[0]),
                scale(bounds[3] - bounds[1]),
                1,
            );
        }
        signature_footer(h);
        InvalidateRect(h, null(), 0);
    }
}

fn signature_append_point(h: H, point: (i32, i32)) {
    let canvas = signature_canvas(h, 0);
    if signature_point_inside(canvas, point)
        && let Ok(mut guard) = SIGNATURE_STATE.lock()
        && let Some(stroke) = guard.as_mut().and_then(|state| state.drawing.as_mut())
        && stroke
            .last()
            .is_none_or(|last| (last.0 - point.0).abs() > 1 || (last.1 - point.1).abs() > 1)
        && stroke.len() < MAX_STROKE_POINTS
    {
        stroke.push(point);
        // SAFETY: the dialog and canvas are live.
        unsafe {
            InvalidateRect(h, &canvas, 0);
        }
    }
}

unsafe extern "system" fn signature_handle(h: H, id: u32, w: usize, l: H) -> H {
    // SAFETY: standard Win32 procedure for a signature dialog window.
    unsafe {
        match id {
            0x0001 => {
                if let Ok(mut guard) = SIGNATURE_STATE.lock()
                    && let Some(state) = guard.as_mut()
                {
                    state.dpi = dpi_of(h);
                }
                let english = SIGNATURE_STATE
                    .lock()
                    .ok()
                    .and_then(|guard| guard.as_ref().map(|state| state.english))
                    .unwrap_or(false);
                let label = |es, en| if english { en } else { es };
                for (index, (id, text)) in [
                    (101, label("Dibujar", "Draw")),
                    (102, label("Imagen", "Image")),
                    (104, label("Texto", "Text")),
                ]
                .into_iter()
                .enumerate()
                {
                    tools::control(
                        h,
                        "BUTTON",
                        text,
                        0x10000,
                        16 + index as i32 * 183,
                        12,
                        178,
                        31,
                        id,
                    );
                }
                tools::control(
                    h,
                    "STATIC",
                    label("Grosor", "Width"),
                    0,
                    16,
                    61,
                    58,
                    23,
                    108,
                );
                for (id, text) in [
                    (121, label("Fino", "Thin")),
                    (122, label("Medio", "Medium")),
                    (123, label("Grueso", "Thick")),
                ] {
                    tools::control(
                        h,
                        "BUTTON",
                        text,
                        0x10000,
                        73 + (id as i32 - 121) * 42,
                        54,
                        37,
                        30,
                        id,
                    );
                }
                tools::control(h, "STATIC", "Color", 0, 211, 60, 36, 24, 109);
                for (index, (es, en)) in [
                    ("Negro", "Black"),
                    ("Azul", "Blue"),
                    ("Rojo", "Red"),
                    ("Verde", "Green"),
                    ("Naranja", "Orange"),
                ]
                .into_iter()
                .enumerate()
                {
                    tools::control(
                        h,
                        "BUTTON",
                        label(es, en),
                        0x10000,
                        250 + index as i32 * 36,
                        54,
                        30,
                        30,
                        131 + index,
                    );
                }
                tools::control(
                    h,
                    "BUTTON",
                    label("Limpiar", "Clear"),
                    0x10000,
                    451,
                    54,
                    104,
                    30,
                    110,
                );
                tools::control(
                    h,
                    "BUTTON",
                    label("Seleccionar imagen", "Choose image"),
                    0x10000,
                    16,
                    54,
                    210,
                    30,
                    111,
                );
                tools::control(
                    h,
                    "BUTTON",
                    label("Quitar fondo blanco", "Remove white background"),
                    0x10000,
                    234,
                    54,
                    210,
                    30,
                    112,
                );

                let edit = tools::control(h, "EDIT", "", 0x10000 | 0x80, 24, 58, 416, 23, 105);
                let pad = dip(dpi_of(h), 4);
                SendMessageW(edit, 0xd3, 3, (pad | (pad << 16)) as H);
                tools::control(h, "STATIC", "0 / 120", 2, 452, 58, 104, 22, 144);
                SendMessageW(
                    edit,
                    0x1501,
                    1,
                    wide(label("Texto de la firma", "Signature text")).as_ptr() as H,
                );
                tools::control(h, "STATIC", label("Fuente", "Font"), 0, 16, 98, 48, 24, 142);
                tools::control(h, "BUTTON", "Helvetica ▾", 0x10000, 68, 91, 128, 28, 140);
                tools::control(
                    h,
                    "STATIC",
                    label("Tamaño", "Size"),
                    0,
                    450,
                    98,
                    52,
                    24,
                    143,
                );
                let size = tools::control(h, "EDIT", "24", 0x10000 | 0x2000, 506, 91, 50, 27, 141);
                SendMessageW(size, 0xc5, 2, 0);
                tools::control(h, "STATIC", "", 0x4000, 0, 0, 0, 0, 106);
                tools::control(
                    h,
                    "BUTTON",
                    label("Insertar firma", "Insert signature"),
                    0x10000,
                    0,
                    0,
                    0,
                    0,
                    1,
                );
                tools::control(
                    h,
                    "BUTTON",
                    label("Cancelar", "Cancel"),
                    0x10000,
                    0,
                    0,
                    0,
                    0,
                    2,
                );
                signature_footer(h);
                signature_set_method(h, 0);
                SetFocus(GetDlgItem(h, 101));
                0
            }
            0x0005 => {
                signature_footer(h);
                0
            }
            0x02E0 if l != 0 => {
                signature_rescale(h, (w & 0xffff).max(96) as i32, *(l as *const [i32; 4]));
                0
            }
            0x0014 => 1,
            0x000F => {
                signature_paint(h);
                0
            }
            0x2B if l != 0 => {
                let item = &*(l as *const DrawItem);
                if item.kind == 4
                    && ((121..=123).contains(&item.control) || (131..=135).contains(&item.control))
                {
                    signature_draw_selector(item);
                    if item.state & 0x10 != 0 {
                        DrawFocusRect(item.dc, &item.rect);
                    }
                    return 1;
                }
                if item.kind == 4 && matches!(item.control, 101 | 102 | 104 | 112) {
                    let selected = SIGNATURE_STATE.lock().ok().is_some_and(|guard| {
                        guard.as_ref().is_some_and(|state| match item.control {
                            101 => state.method == 0,
                            102 => state.method == 1,
                            104 => state.method == 2,
                            _ => state.remove_white,
                        })
                    });
                    let label = signature_field(h, item.control as i32);
                    draw_dialog_button(item, &label, selected, PALETTE.get());
                    return 1;
                }
                paint_dialog_control(h, id, w, l).unwrap_or_else(|| DefWindowProcW(h, id, w, l))
            }
            0x0132..=0x0138 => {
                paint_dialog_control(h, id, w, l).unwrap_or_else(|| DefWindowProcW(h, id, w, l))
            }
            0x0111 => {
                let command = w & 0xffff;
                let notification = w >> 16;
                if notification == 0 && !matches!(command, 105 | 141) {
                    signature_command(h, command);
                } else if command == 105 && notification == 0x300 {
                    signature_name_changed(h);
                } else if command == 141 && notification == 0x300 {
                    signature_refresh(h);
                } else if command == 105 && matches!(notification, 0x100 | 0x200) {
                    InvalidateRect(h, null(), 0);
                }
                0
            }
            0x0201 => {
                let point = mouse_point(l);
                let canvas = signature_canvas(h, 0);
                let started = signature_point_inside(canvas, point)
                    && SIGNATURE_STATE.lock().ok().is_some_and(|mut guard| {
                        let Some(state) = guard.as_mut().filter(|state| state.method == 0) else {
                            return false;
                        };
                        state.drawing = Some(vec![point]);
                        true
                    });
                if started {
                    SetCapture(h);
                    InvalidateRect(h, &canvas, 0);
                }
                0
            }
            0x0200 => {
                if w & 1 != 0 {
                    signature_append_point(h, mouse_point(l));
                } else {
                    signature_end_stroke(h, true);
                }
                0
            }
            0x0202 => {
                signature_append_point(h, mouse_point(l));
                signature_end_stroke(h, true);
                0
            }
            0x0215 | 0x001F => {
                signature_end_stroke(h, true);
                0
            }
            0x0010 => {
                signature_end_stroke(h, false);
                DestroyWindow(h);
                0
            }
            _ => DefWindowProcW(h, id, w, l),
        }
    }
}

fn ocr_full_text(pages: &[OcrPage]) -> String {
    let mut out = String::new();
    for (index, page) in pages.iter().enumerate() {
        if index > 0 {
            out.push_str("\n\n");
        }
        out.push_str(&format!(
            "--- Página {} ---\n{}",
            page.page + 1,
            page.text.trim()
        ));
    }
    out
}

fn open_signature_dialog(owner: H) {
    if SIGNATURE_STATE
        .lock()
        .map(|guard| guard.is_some())
        .unwrap_or(false)
    {
        return;
    }
    let (english, effective, colors) = APP.with_borrow(|a| (a.english, a.effective, a.colors));
    if let Ok(mut guard) = SIGNATURE_STATE.lock() {
        *guard = Some(SignatureDialogState {
            english,
            dpi: dpi_of(owner),
            method: 0,
            points: Vec::new(),
            drawing: None,
            image: None,
            remove_white: false,
            paint_buffer: None,
            stroke_width: 4,
            color_index: 0,
            font_index: 0,
            last_name: String::new(),
        });
    }
    let bounds = fit_window(owner, 0x90C8_0000, 0, 580, 394, None);
    let title = if english {
        "Visual signature"
    } else {
        "Firma visual"
    };
    // SAFETY: class is registered in run(); strings outlive the call.
    let hwnd = unsafe { app_popup(owner, "RSPDFSign", title, 0x90C8_0000, bounds, null_mut()) };
    if hwnd == 0 {
        if let Ok(mut guard) = SIGNATURE_STATE.lock() {
            *guard = None;
        }
        return;
    }
    theme::caption(hwnd, effective, colors);
    // SAFETY: modal dialog owns focus until it closes.
    unsafe {
        EnableWindow(owner, 0);
        let mut msg = Msg::default();
        while IsWindow(hwnd) != 0 && GetMessageW(&mut msg, 0, 0, 0) > 0 {
            if IsWindow(hwnd) == 0 {
                if msg.window != 0 && msg.id != 0x12 {
                    PostMessageW(msg.window, msg.id, msg.w, msg.l);
                }
                break;
            }
            if msg.id == 0x100
                && (msg.window == hwnd || IsChild(hwnd, msg.window) != 0)
                && msg.w == 27
            {
                if !signature_end_stroke(hwnd, false) {
                    DestroyWindow(hwnd);
                }
                continue;
            }
            if win::IsDialogMessageW(hwnd, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
        if let Ok(mut guard) = SIGNATURE_STATE.lock() {
            *guard = None;
        }
    }
}

fn form_screen_rect(rect: rspdf::text::TextRect, page: [i32; 4]) -> [i32; 4] {
    let [x, y, w, h] = page;
    let left = x + (rect.left.clamp(0.0, 1.0) * f64::from(w)).round() as i32;
    let top = y + (rect.top.clamp(0.0, 1.0) * f64::from(h)).round() as i32;
    let right = x + (rect.right.clamp(0.0, 1.0) * f64::from(w)).round() as i32;
    let bottom = y + (rect.bottom.clamp(0.0, 1.0) * f64::from(h)).round() as i32;
    [left, top, right.max(left + 1), bottom.max(top + 1)]
}

#[allow(clippy::too_many_arguments)]
fn paint_form_fields(
    dc: H,
    page: [i32; 4],
    fields: &[rspdf::engine::FormField],
    hover: Option<u32>,
    focus: Option<u32>,
    colors: design::Palette,
    dpi: i32,
) {
    let thickness = win::dip(dpi, 1).max(1);
    for field in fields {
        if field.kind == rspdf::engine::FormFieldKind::Other {
            continue;
        }
        let [l, t, r, b] = form_screen_rect(field.rect, page);
        if r <= l || b <= t {
            continue;
        }
        let focused = focus == Some(field.index);
        let hot = hover == Some(field.index);
        let color = if field.read_only {
            colors.secondary_text
        } else if focused {
            colors.selection_marker
        } else if hot {
            colors.selection
        } else {
            colors.border
        };
        let width = if focused || hot {
            win::dip(dpi, 2).max(1)
        } else {
            thickness
        };
        for edge in [
            [l, t, r, t + width],
            [l, b - width, r, b],
            [l, t, l + width, b],
            [r - width, t, r, b],
        ] {
            chrome::fill(dc, edge, color);
        }
        if focused {
            let handle = win::dip(dpi, 5).max(3);
            for (hx, hy) in [
                (l, t),
                (r - handle, t),
                (l, b - handle),
                (r - handle, b - handle),
            ] {
                chrome::fill(dc, [hx, hy, hx + handle, hy + handle], color);
            }
        }
    }
}

fn perform_form_action(owner: H, r: [i32; 4], dpi: i32, action: FormClick) {
    match action {
        FormClick::None | FormClick::Handled => {}
        FormClick::Toggle(field) => {
            APP.with_borrow_mut(|a| a.toggle_form_field(field));
        }
        FormClick::Edit { field, name, value } => {
            let english = APP.with_borrow(|a| a.english);
            let title = if english {
                "Form field text"
            } else {
                "Texto del campo de formulario"
            };
            let prompt = if english {
                format!("Text for \"{}\" (press Apply to confirm):", name)
            } else {
                format!("Texto para \"{}\" (pulsa Aplicar para confirmar):", name)
            };
            if let Some(text) = prompt_text(owner, title, &prompt, &value, english)
                && text != value
            {
                APP.with_borrow_mut(|a| a.set_form_text(field, text));
            }
        }
        FormClick::Options { field, at } => {
            let options = APP.with_borrow(|a| {
                a.form_field(field)
                    .map(|field| field.options.clone())
                    .unwrap_or_default()
            });
            if options.is_empty() {
                return;
            }
            let menu = unsafe { CreatePopupMenu() };
            if menu == 0 {
                return;
            }
            for (index, option) in options.iter().take(256).enumerate() {
                let label = wide(option);
                // SAFETY: Windows copies the label; menu is destroyed below.
                unsafe {
                    AppendMenuW(menu, 0, 6000 + index, label.as_ptr());
                }
            }
            // SAFETY: owner is live; menu is destroyed after the modal loop.
            let selected = unsafe {
                let selected =
                    TrackPopupMenu(menu, 0x102, at[0], at[1], 0, owner, std::ptr::null());
                DestroyMenu(menu);
                selected
            };
            if selected >= 6000 {
                let option = (selected - 6000) as u32;
                if (option as usize) < options.len() {
                    APP.with_borrow_mut(|a| a.select_form_option(field, option));
                }
            }
        }
    }
    // SAFETY: owner is the live main window.
    unsafe {
        InvalidateRect(owner, null(), 0);
    }
    let _ = (r, dpi);
}

fn prompt_text(
    owner: H,
    title: &str,
    prompt: &str,
    initial: &str,
    english: bool,
) -> Option<String> {
    prompt_note(owner, title, prompt, initial, english, false)
}

fn prompt_note(
    owner: H,
    title: &str,
    prompt: &str,
    initial: &str,
    english: bool,
    password: bool,
) -> Option<String> {
    let mut rect = [0i32; 4];
    // SAFETY: owner is a live window; rect receives its screen bounds.
    unsafe {
        GetWindowRect(owner, &mut rect);
    }
    let dpi = dpi_of(owner);
    let (width, height) = outer_size(0x90C80000, 0, dpi, 460, 230);
    let anchor = (
        rect[0] + (rect[2] - rect[0] - width) / 2,
        rect[1] + (rect[3] - rect[1] - height) / 2,
    );
    let bounds = fit_window(owner, 0x90C80000, 0, 460, 230, Some(anchor));
    let prompt = wide(prompt);
    let creation = NoteCreation {
        prompt: prompt.as_ptr(),
        english,
        password,
    };
    // SAFETY: class is registered in run(); strings outlive the call.
    let hwnd = unsafe {
        app_popup(
            owner,
            "RSPDFNote",
            title,
            0x90C8_0000,
            bounds,
            std::ptr::from_ref(&creation).cast_mut().cast(),
        )
    };
    if hwnd == 0 {
        return None;
    }
    NOTE_RESULT.with(|slot| *slot.borrow_mut() = None);
    let (effective, colors) = APP.with_borrow(|a| (a.effective, a.colors));
    theme::caption(hwnd, effective, colors);
    // SAFETY: modal dialog owns focus until it closes.
    unsafe {
        EnableWindow(owner, 0);
        let edit = NOTE_EDIT.with(std::cell::Cell::get);
        if edit != 0 {
            SetWindowTextW(edit, wide(initial).as_ptr());
            SetFocus(edit);
        }
        let mut msg = Msg::default();
        while IsWindow(hwnd) != 0 && GetMessageW(&mut msg, 0, 0, 0) > 0 {
            if IsWindow(hwnd) == 0 {
                // The dialog was destroyed while GetMessage was blocked (for
                // example by a cross-thread SendMessage). Re-post the message
                // that woke the loop so its real target receives it after the
                // caller applies the dialog result.
                if msg.window != 0 && msg.id != 0x12 {
                    PostMessageW(msg.window, msg.id, msg.w, msg.l);
                }
                break;
            }
            if msg.id == 0x100
                && (msg.window == hwnd || IsChild(hwnd, msg.window) != 0)
                && (msg.w == 27 || (msg.w == 13 && (password || GetFocus() != edit)))
            {
                let command = if msg.w == 27 || GetFocus() == GetDlgItem(hwnd, 2) {
                    2
                } else {
                    1
                };
                SendMessageW(hwnd, 0x111, command, 0);
                continue;
            }
            if crate::win::IsDialogMessageW(hwnd, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
    }
    NOTE_RESULT.with(|slot| slot.borrow_mut().take().flatten())
}

thread_local! {
    static CONFIRM_RESULT: std::cell::Cell<usize> = const { std::cell::Cell::new(2) };
}

struct ConfirmCreation<'a> {
    message: &'a str,
    choices: &'a [(H, &'a str)],
}

fn confirm_changes(owner: H, message: &str, english: bool) -> usize {
    let title = if english {
        "Save changes?"
    } else {
        "¿Guardar los cambios?"
    };
    let labels = if english {
        ["Save copy", "Discard changes", "Cancel"]
    } else {
        ["Guardar copia", "Descartar cambios", "Cancelar"]
    };
    confirm_dialog(
        owner,
        title,
        message,
        &[(6, labels[0]), (7, labels[1]), (2, labels[2])],
    )
}

fn confirm_decision(owner: H, title: &str, message: &str, accept: &str, english: bool) -> bool {
    confirm_dialog(
        owner,
        title,
        message,
        &[
            (6, accept),
            (2, if english { "Cancel" } else { "Cancelar" }),
        ],
    ) == 6
}

fn confirm_dialog(owner: H, title: &str, message: &str, choices: &[(H, &str)]) -> usize {
    let creation = ConfirmCreation { message, choices };

    let bounds = fit_window(owner, 0x80C80000, 0, 460, 154, None);
    CONFIRM_RESULT.set(2);
    // SAFETY: creation is borrowed only during the synchronous WM_CREATE.
    unsafe {
        let window = app_popup(
            owner,
            "RSPDFConfirm",
            title,
            0x80C8_0000,
            bounds,
            std::ptr::from_ref(&creation).cast_mut().cast(),
        );
        if window == 0 {
            return 2;
        }
        theme::caption(window, APP.with_borrow(|a| a.effective), PALETTE.get());
        EnableWindow(owner, 0);
        ShowWindow(window, 5);
        SetFocus(GetDlgItem(
            window,
            if choices.len() == 1 {
                choices[0].0 as i32
            } else {
                2
            },
        ));
        let mut msg = Msg::default();
        while IsWindow(window) != 0 {
            let received = GetMessageW(&mut msg, 0, 0, 0);
            if received <= 0 {
                if received == 0 {
                    PostQuitMessage(msg.w as i32);
                }
                break;
            }
            if IsWindow(window) == 0 {
                if msg.window != 0 {
                    PostMessageW(msg.window, msg.id, msg.w, msg.l);
                }
                break;
            }
            if msg.id == 0x100 && (msg.window == window || IsChild(window, msg.window) != 0) {
                match msg.w {
                    27 => {
                        SendMessageW(window, 0x111, 2, 0);
                        continue;
                    }
                    13 => {
                        let focus = GetFocus();
                        let command = if choices.len() == 1 {
                            choices[0].0 as usize
                        } else if focus == GetDlgItem(window, 6) {
                            6
                        } else if focus == GetDlgItem(window, 7) {
                            7
                        } else {
                            2
                        };
                        SendMessageW(window, 0x111, command, 0);
                        continue;
                    }
                    _ => {}
                }
            }
            if IsDialogMessageW(window, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if IsWindow(window) != 0 {
            DestroyWindow(window);
        }
        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
    }
    CONFIRM_RESULT.get()
}

unsafe extern "system" fn confirm_handle(h: H, id: u32, w: usize, l: H) -> H {
    // SAFETY: the registered window receives the Win32 message payloads documented below.
    unsafe {
        match id {
            1 => {
                let data = *(l as *const *const ConfirmCreation<'_>);
                if data.is_null() {
                    return -1;
                }
                let data = &*data;
                let dpi = dpi_of(h);
                let px = |value| dip(dpi, value);
                let instance = GetModuleHandleW(null());
                let label = CreateWindowExW(
                    0,
                    wide("STATIC").as_ptr(),
                    wide(data.message).as_ptr(),
                    0x50000080,
                    px(20),
                    px(20),
                    px(420),
                    px(72),
                    h,
                    100,
                    instance,
                    null_mut(),
                );
                SendMessageW(
                    label,
                    0x30,
                    GetStockObject(design::NATIVE_UI_FONT) as usize,
                    0,
                );
                for (index, &(command, label)) in data.choices.iter().enumerate() {
                    let button = CreateWindowExW(
                        0,
                        wide("BUTTON").as_ptr(),
                        wide(label).as_ptr(),
                        0x5001000B,
                        px(20 + 144 * index as i32),
                        px(106),
                        px(132),
                        px(34),
                        h,
                        command,
                        instance,
                        null_mut(),
                    );
                    if button != 0 {
                        toolbar::attach_hover(button);
                    }
                }
                0
            }
            0x10 | 0x111 => {
                let choice = if id == 0x10 { 2 } else { w & 0xffff };
                if matches!(choice, 1 | 2 | 6 | 7) {
                    CONFIRM_RESULT.set(choice);
                    DestroyWindow(h);
                }
                0
            }
            _ => paint_dialog_control(h, id, w, l).unwrap_or_else(|| DefWindowProcW(h, id, w, l)),
        }
    }
}

pub(crate) fn paint_dialog_control(window: H, message: u32, w: usize, l: H) -> Option<H> {
    let colors = PALETTE.get();
    // SAFETY: the window procedure supplies live DCs and DRAWITEMSTRUCT pointers.
    unsafe {
        match message {
            0x0F => {
                let mut rect = [0; 4];
                let mut paint = [0; 9];
                GetClientRect(window, &mut rect);
                let dc = BeginPaint(window, &mut paint);
                if dc != 0 {
                    chrome::fill(dc, rect, colors.surface);
                    EndPaint(window, &paint);
                }
                Some(0)
            }
            0x0132..=0x0138 => {
                let color = if matches!(message, 0x0133 | 0x0134) {
                    colors.panel
                } else {
                    colors.surface
                };
                SetBkColor(w as H, color);
                SetDCBrushColor(w as H, color);
                SetTextColor(w as H, colors.text);
                Some(GetStockObject(18))
            }
            0x2B if l != 0 => {
                let item = &*(l as *const DrawItem);
                if item.kind != 4 {
                    return None;
                }
                let mut label = [0u16; 100];
                let len = GetWindowTextW(item.window, label.as_mut_ptr(), label.len() as i32);
                let label = String::from_utf16_lossy(&label[..len.max(0) as usize]);
                draw_dialog_button(item, &label, matches!(item.control, 1 | 6), colors);
                Some(1)
            }
            _ => None,
        }
    }
}

fn draw_dialog_button(item: &DrawItem, label: &str, selected: bool, colors: design::Palette) {
    let selected = selected || item.state & 1 != 0;
    let background = if selected || (toolbar::is_hot(item.window) && item.state & 4 == 0) {
        colors.selection
    } else {
        colors.panel
    };
    chrome::fill(item.dc, item.rect, colors.surface);
    chrome::rounded(item.dc, item.rect, background, dip(dpi_of(item.window), 8));
    chrome::label(
        item.dc,
        item.rect,
        label,
        if item.state & 4 != 0 {
            colors.secondary_text
        } else if selected {
            colors.selection_text
        } else {
            colors.text
        },
        0x25,
    );
    // SAFETY: the owner-draw message owns the destination DC.
    if item.state & 0x10 != 0 {
        unsafe {
            DrawFocusRect(item.dc, &item.rect);
        }
    }
}

struct NoteCreation {
    password: bool,
    prompt: *const u16,
    english: bool,
}

unsafe extern "system" fn note_handle(h: H, id: u32, w: usize, l: H) -> H {
    // SAFETY: standard Win32 window procedure for the note dialog.
    unsafe {
        match id {
            0x0F | 0x0132..=0x0138 | 0x2B => {
                if let Some(result) = paint_dialog_control(h, id, w, l) {
                    return result;
                }
                DefWindowProcW(h, id, w, l)
            }
            0x0001 => {
                // WM_CREATE
                let dpi = dpi_of(h);
                // WM_CREATE carries CREATESTRUCTW, whose first field is lpCreateParams.
                let data = *(l as *const *const NoteCreation);
                if data.is_null() {
                    return -1;
                }
                let data = &*data;
                CreateWindowExW(
                    0,
                    wide("STATIC").as_ptr(),
                    data.prompt,
                    0x50000000,
                    dip(dpi, 12),
                    dip(dpi, 10),
                    dip(dpi, 430),
                    dip(dpi, 20),
                    h,
                    100,
                    GetModuleHandleW(null()),
                    null_mut(),
                );
                let edit = CreateWindowExW(
                    0x200, // WS_EX_CLIENTEDGE
                    wide("EDIT").as_ptr(),
                    wide("").as_ptr(),
                    if data.password {
                        0x502100A0
                    } else {
                        0x50211044
                    },
                    dip(dpi, 12),
                    dip(dpi, 34),
                    dip(dpi, 428),
                    dip(dpi, if data.password { 28 } else { 140 }),
                    h,
                    101,
                    GetModuleHandleW(null()),
                    null_mut(),
                );
                if data.password {
                    SendMessageW(edit, 0xc5, 512, 0);
                }
                NOTE_EDIT.with(|cell| cell.set(edit));
                CreateWindowExW(
                    0,
                    wide("BUTTON").as_ptr(),
                    wide(match (data.english, data.password) {
                        (true, true) => "Open",
                        (false, true) => "Abrir",
                        (true, false) => "Save",
                        (false, false) => "Guardar",
                    })
                    .as_ptr(),
                    0x5001000B,
                    dip(dpi, 240),
                    dip(dpi, 184),
                    dip(dpi, 96),
                    dip(dpi, 28),
                    h,
                    1,
                    GetModuleHandleW(null()),
                    null_mut(),
                );
                CreateWindowExW(
                    0,
                    wide("BUTTON").as_ptr(),
                    wide(if data.english { "Cancel" } else { "Cancelar" }).as_ptr(),
                    0x5001000B,
                    dip(dpi, 344),
                    dip(dpi, 184),
                    dip(dpi, 96),
                    dip(dpi, 28),
                    h,
                    2,
                    GetModuleHandleW(null()),
                    null_mut(),
                );
                for control in [100, 101, 1, 2] {
                    SendMessageW(
                        GetDlgItem(h, control),
                        0x30,
                        GetStockObject(design::NATIVE_UI_FONT) as usize,
                        0,
                    );
                }
                0
            }
            0x0111 => {
                // WM_COMMAND
                let command = w & 0xFFFF;
                if command == 1 {
                    let edit = NOTE_EDIT.with(std::cell::Cell::get);
                    let mut length = GetWindowTextLengthW(edit).max(0) as usize;
                    length = length.min(8_192);
                    let mut buffer = vec![0u16; length + 1];
                    let read = GetWindowTextW(edit, buffer.as_mut_ptr(), (length + 1) as i32);
                    let text = String::from_utf16_lossy(&buffer[..read.max(0) as usize]);
                    rspdf::engine::clear_secret(&mut buffer);
                    SetWindowTextW(edit, [0u16].as_ptr());
                    NOTE_RESULT.with(|slot| *slot.borrow_mut() = Some(Some(text)));
                    DestroyWindow(h);
                } else if command == 2 {
                    SetWindowTextW(NOTE_EDIT.with(std::cell::Cell::get), [0u16].as_ptr());
                    NOTE_RESULT.with(|slot| *slot.borrow_mut() = Some(None));
                    DestroyWindow(h);
                }
                0
            }
            0x0010 => {
                // WM_CLOSE
                SetWindowTextW(NOTE_EDIT.with(std::cell::Cell::get), [0u16].as_ptr());
                NOTE_RESULT.with(|slot| *slot.borrow_mut() = Some(None));
                DestroyWindow(h);
                0
            }
            _ => DefWindowProcW(h, id, w, l),
        }
    }
}

thread_local! {
    static PROPS_EDIT: RefCell<Vec<H>> = const { RefCell::new(Vec::new()) };
    static PROPS_ROWS: RefCell<Vec<(String, f64)>> = const { RefCell::new(Vec::new()) };
    static PROPS_RESULT: RefCell<Option<Option<Vec<f64>>>> = const { RefCell::new(None) };
}

fn parse_property_number(text: &str) -> Option<f64> {
    let normalized = text.trim().replace(',', ".");
    if normalized.is_empty() || normalized.len() > 32 {
        return None;
    }
    let value = normalized.parse::<f64>().ok()?;
    if value.is_finite() { Some(value) } else { None }
}

/// Native modal dialog with numeric fields (percent-of-page units).
/// Returns the parsed values on Accept, or `None` on Cancel/Escape.
fn prompt_numbers(owner: H, title: &str, rows: &[(&str, f64)], english: bool) -> Option<Vec<f64>> {
    let mut rect = [0i32; 4];
    // SAFETY: owner is a live window; rect receives its screen bounds.
    unsafe {
        GetWindowRect(owner, &mut rect);
    }
    let dpi = dpi_of(owner);
    let height = 78 + rows.len() as i32 * 46;
    let (width, height) = outer_size(0x90C80000, 0, dpi, 420, height);
    let anchor = (
        rect[0] + (rect[2] - rect[0] - width) / 2,
        rect[1] + (rect[3] - rect[1] - height) / 2,
    );
    let bounds = fit_window(
        owner,
        0x90C80000,
        0,
        420,
        78 + rows.len() as i32 * 46,
        Some(anchor),
    );
    PROPS_ROWS.with(|slot| {
        *slot.borrow_mut() = rows
            .iter()
            .map(|(label, value)| ((*label).to_string(), *value))
            .collect();
    });
    PROPS_EDIT.with(|slot| slot.borrow_mut().clear());
    PROPS_RESULT.with(|slot| *slot.borrow_mut() = None);
    // SAFETY: class is registered in run(); strings outlive the call.
    let hwnd = unsafe { app_popup(owner, "RSPDFProps", title, 0x90C8_0000, bounds, null_mut()) };
    if hwnd == 0 {
        return None;
    }
    theme::caption(hwnd, APP.with_borrow(|a| a.effective), PALETTE.get());
    // SAFETY: modal dialog owns focus until it closes.
    unsafe {
        EnableWindow(owner, 0);
        let edits = PROPS_EDIT.with(|slot| slot.borrow().clone());
        let values = PROPS_ROWS.with(|slot| slot.borrow().clone());
        for (edit, (_, value)) in edits.iter().zip(values.iter()) {
            SetWindowTextW(*edit, wide(&format!("{value:.2}")).as_ptr());
        }
        if let Some(first) = edits.first() {
            SetFocus(*first);
            SendMessageW(*first, 0x00B1, 0, -1); // EM_SETSEL
        }
        let mut msg = Msg::default();
        while IsWindow(hwnd) != 0 && GetMessageW(&mut msg, 0, 0, 0) > 0 {
            if IsWindow(hwnd) == 0 {
                if msg.window != 0 && msg.id != 0x12 {
                    PostMessageW(msg.window, msg.id, msg.w, msg.l);
                }
                break;
            }
            if msg.id == 0x100
                && (msg.window == hwnd || IsChild(hwnd, msg.window) != 0)
                && matches!(msg.w, 13 | 27)
            {
                let command = if msg.w == 27 || GetFocus() == GetDlgItem(hwnd, 2) {
                    2
                } else {
                    1
                };
                SendMessageW(hwnd, 0x111, command, 0);
                continue;
            }
            if crate::win::IsDialogMessageW(hwnd, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
    }
    let _ = english;
    PROPS_RESULT.with(|slot| slot.borrow_mut().take().flatten())
}

unsafe extern "system" fn props_handle(h: H, id: u32, w: usize, l: H) -> H {
    // SAFETY: standard Win32 window procedure for the properties dialog.
    unsafe {
        match id {
            0x0F | 0x0132..=0x0138 | 0x2B => {
                if let Some(result) = paint_dialog_control(h, id, w, l) {
                    return result;
                }
                DefWindowProcW(h, id, w, l)
            }
            0x0001 => {
                let dpi = dpi_of(h);
                let rows = PROPS_ROWS.with(|slot| slot.borrow().clone());
                let mut edits = Vec::with_capacity(rows.len());
                for (index, (label, _)) in rows.iter().enumerate() {
                    let y = dip(dpi, 12 + index as i32 * 46);
                    CreateWindowExW(
                        0,
                        wide("STATIC").as_ptr(),
                        wide(label).as_ptr(),
                        0x50000000,
                        dip(dpi, 12),
                        y,
                        dip(dpi, 396),
                        dip(dpi, 18),
                        h,
                        100 + index as H,
                        GetModuleHandleW(null()),
                        null_mut(),
                    );
                    let edit = CreateWindowExW(
                        0x200,
                        wide("EDIT").as_ptr(),
                        wide("").as_ptr(),
                        0x50810080, // WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL
                        dip(dpi, 12),
                        y + dip(dpi, 18),
                        dip(dpi, 200),
                        dip(dpi, 24),
                        h,
                        300 + index as H,
                        GetModuleHandleW(null()),
                        null_mut(),
                    );
                    edits.push(edit);
                }
                PROPS_EDIT.with(|slot| *slot.borrow_mut() = edits);
                let error_y = dip(dpi, 12 + rows.len() as i32 * 46);
                CreateWindowExW(
                    0,
                    wide("STATIC").as_ptr(),
                    wide("").as_ptr(),
                    0x50000000,
                    dip(dpi, 12),
                    error_y,
                    dip(dpi, 396),
                    dip(dpi, 18),
                    h,
                    199,
                    GetModuleHandleW(null()),
                    null_mut(),
                );
                let button_y = error_y + dip(dpi, 26);
                CreateWindowExW(
                    0,
                    wide("BUTTON").as_ptr(),
                    wide("Aceptar").as_ptr(),
                    0x5001000B, // WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON
                    dip(dpi, 204),
                    button_y,
                    dip(dpi, 96),
                    dip(dpi, 28),
                    h,
                    1,
                    GetModuleHandleW(null()),
                    null_mut(),
                );
                CreateWindowExW(
                    0,
                    wide("BUTTON").as_ptr(),
                    wide("Cancelar").as_ptr(),
                    0x5001000B,
                    dip(dpi, 308),
                    button_y,
                    dip(dpi, 96),
                    dip(dpi, 28),
                    h,
                    2,
                    GetModuleHandleW(null()),
                    null_mut(),
                );
                0
            }
            0x0111 => {
                let command = w & 0xFFFF;
                if command == 1 {
                    let edits = PROPS_EDIT.with(|slot| slot.borrow().clone());
                    let mut values = Vec::with_capacity(edits.len());
                    let mut error = None;
                    for edit in &edits {
                        let mut length = GetWindowTextLengthW(*edit).max(0) as usize;
                        length = length.min(64);
                        let mut buffer = vec![0u16; length + 1];
                        let read = GetWindowTextW(*edit, buffer.as_mut_ptr(), (length + 1) as i32);
                        let text = String::from_utf16_lossy(&buffer[..read.max(0) as usize]);
                        match parse_property_number(&text) {
                            Some(value) => values.push(value),
                            None => error = Some(text),
                        }
                    }
                    if let Some(text) = error {
                        let message =
                            format!("Valor no válido: {text} (usa un número finito, p. ej. 12.5)");
                        let label = GetDlgItem(h, 199);
                        if label != 0 {
                            SetWindowTextW(label, wide(&message).as_ptr());
                        }
                        return 0;
                    }
                    PROPS_RESULT.with(|slot| *slot.borrow_mut() = Some(Some(values)));
                    DestroyWindow(h);
                } else if command == 2 {
                    PROPS_RESULT.with(|slot| *slot.borrow_mut() = Some(None));
                    DestroyWindow(h);
                }
                0
            }
            0x0010 => {
                PROPS_RESULT.with(|slot| *slot.borrow_mut() = Some(None));
                DestroyWindow(h);
                0
            }
            _ => DefWindowProcW(h, id, w, l),
        }
    }
}

fn annotation_color_label(color: AnnotationColor, english: bool) -> &'static str {
    let palette = [
        (AnnotationColor::YELLOW, "Amarillo", "Yellow"),
        (AnnotationColor::GREEN, "Verde", "Green"),
        (AnnotationColor::BLUE, "Azul", "Blue"),
        (AnnotationColor::PINK, "Rosa", "Pink"),
        (AnnotationColor::ORANGE, "Naranja", "Orange"),
    ];
    let distance = |candidate: AnnotationColor| {
        let dr = i32::from(candidate.red) - i32::from(color.red);
        let dg = i32::from(candidate.green) - i32::from(color.green);
        let db = i32::from(candidate.blue) - i32::from(color.blue);
        dr * dr + dg * dg + db * db
    };
    palette
        .iter()
        .min_by_key(|(candidate, _, _)| distance(*candidate))
        .map_or("Color", |(_, es, en)| if english { en } else { es })
}

fn annotation_width_label(width: f32) -> String {
    if (width - width.round()).abs() < 0.01 {
        format!("{width:.0} pt")
    } else {
        format!("{width:.2} pt")
    }
}

fn comments_type_choices() -> [Option<AnnotationKind>; 10] {
    [
        None,
        Some(AnnotationKind::Text),
        Some(AnnotationKind::Highlight),
        Some(AnnotationKind::Underline),
        Some(AnnotationKind::Strikeout),
        Some(AnnotationKind::Rectangle),
        Some(AnnotationKind::Circle),
        Some(AnnotationKind::Line),
        Some(AnnotationKind::Arrow),
        Some(AnnotationKind::Ink),
    ]
}

#[allow(clippy::too_many_arguments)]
fn refresh_comments_window(
    hwnd: H,
    items: &[AnnotationInfo],
    total: usize,
    selected: Option<(u32, u32)>,
    type_filter: Option<AnnotationKind>,
    page_filter: Option<u32>,
    sort_page: bool,
    all: &[AnnotationInfo],
    english: bool,
) {
    // SAFETY: child controls belong to the comments panel on this UI thread.
    unsafe {
        let list = GetDlgItem(hwnd, 1);
        if list == 0 {
            return;
        }
        let counter = GetDlgItem(hwnd, 2);
        if counter != 0 {
            let text = if total == 0 {
                (if english {
                    "No comments in this document yet."
                } else {
                    "Todavía no hay comentarios en este documento."
                })
                .to_owned()
            } else if english {
                format!("Showing {} of {}", items.len(), total)
            } else {
                format!("Mostrando {} de {}", items.len(), total)
            };
            SetWindowTextW(counter, wide(&text).as_ptr());
        }
        let type_combo = GetDlgItem(hwnd, 3);
        if type_combo != 0 {
            SendMessageW(type_combo, 0x014B, 0, 0); // CB_RESETCONTENT
            let choices = comments_type_choices();
            for (index, choice) in choices.iter().enumerate() {
                let label = match choice {
                    None => {
                        if english {
                            "All types".to_string()
                        } else {
                            "Todos los tipos".to_string()
                        }
                    }
                    Some(kind) => annotation_kind_label(*kind, english).to_string(),
                };
                SendMessageW(type_combo, 0x0143, 0, wide(&label).as_ptr() as H); // CB_ADDSTRING
                let data = choice.map_or(0, |kind| kind as u8) as H;
                SendMessageW(type_combo, 0x0151, index, data); // CB_SETITEMDATA
            }
            let current = choices
                .iter()
                .position(|choice| *choice == type_filter)
                .unwrap_or(0);
            SendMessageW(type_combo, 0x014E, current, 0); // CB_SETCURSEL
        }
        let page_combo = GetDlgItem(hwnd, 4);
        if page_combo != 0 {
            SendMessageW(page_combo, 0x014B, 0, 0); // CB_RESETCONTENT
            let all_label = if english {
                "All pages".to_string()
            } else {
                "Todas las páginas".to_string()
            };
            SendMessageW(page_combo, 0x0143, 0, wide(&all_label).as_ptr() as H);
            SendMessageW(page_combo, 0x0151, 0, 0);
            let mut pages: Vec<u32> = all.iter().map(|item| item.page).collect();
            pages.sort_unstable();
            pages.dedup();
            let mut current = 0usize;
            for (index, page) in pages.iter().enumerate() {
                let label = if english {
                    format!("Page {}", page + 1)
                } else {
                    format!("Página {}", page + 1)
                };
                SendMessageW(page_combo, 0x0143, 0, wide(&label).as_ptr() as H);
                SendMessageW(page_combo, 0x0151, index + 1, ((*page as usize) + 1) as H);
                if page_filter == Some(*page) {
                    current = index + 1;
                }
            }
            SendMessageW(page_combo, 0x014E, current, 0); // CB_SETCURSEL
        }
        let order = GetDlgItem(hwnd, 5);
        if order != 0 {
            SendMessageW(order, 0x00F1, usize::from(sort_page), 0); // BM_SETCHECK
        }
        // Batch list redraws without changing the popup's WS_VISIBLE style.
        SendMessageW(list, 0x000B, 0, 0); // WM_SETREDRAW FALSE
        SendMessageW(list, 0x0184, 0, 0); // LB_RESETCONTENT
        let estimated_bytes: usize = items
            .iter()
            .map(|item| item.contents.chars().count().min(48) * 2 + 96)
            .sum();
        SendMessageW(list, 0x01A8, items.len(), estimated_bytes as isize); // LB_INITSTORAGE
        let mut selected_index = None;
        for (position, item) in items.iter().enumerate() {
            let kind = annotation_kind_label(item.kind, english);
            let color = annotation_color_label(item.color, english);
            let width = item
                .width
                .map(|value| format!(" · {}", annotation_width_label(value)))
                .unwrap_or_default();
            let content = item.contents.replace(['\r', '\n'], " ");
            let label = if content.is_empty() {
                format!("P{}  {kind}  {color}{width}", item.page + 1)
            } else {
                let short: String = content.chars().take(48).collect();
                format!("P{}  {kind}  {color}{width}  {short}", item.page + 1)
            };
            let index = SendMessageW(list, 0x0180, 0, wide(&label).as_ptr() as H);
            if index >= 0 {
                let color =
                    u32::from_le_bytes([item.color.red, item.color.green, item.color.blue, 0]);
                SendMessageW(list, 0x019A, index as usize, color as H);
            }
            if selected == Some((item.page, item.index)) {
                selected_index = Some(position);
            }
        }
        if let Some(index) = selected_index {
            SendMessageW(list, 0x0186, index, 0); // LB_SETCURSEL
        }
        SendMessageW(list, 0x000B, 1, 0); // WM_SETREDRAW TRUE
        InvalidateRect(list, null(), 0);
        InvalidateRect(hwnd, null(), 0);
    }
}

unsafe extern "system" fn comments_handle(h: H, id: u32, w: usize, l: H) -> H {
    // SAFETY: standard Win32 window procedure for the comments panel.
    unsafe {
        match id {
            0x2C if l != 0 && w == 1 => {
                (*(l as *mut chrome::MenuMeasure)).height = dip(dpi_of(h), 36) as u32;
                1
            }
            0x2B if l != 0 && w == 1 => {
                let item = &*(l as *const DrawItem);
                let colors = PALETTE.get();
                let dpi = dpi_of(h);
                let [left, top, right, bottom] = item.rect;
                chrome::fill(item.dc, item.rect, colors.surface);
                if item.item != u32::MAX {
                    let selected = item.state & 1 != 0;
                    let row = [
                        left + dip(dpi, 2),
                        top + dip(dpi, 2),
                        right - dip(dpi, 2),
                        bottom - dip(dpi, 2),
                    ];
                    chrome::fill(
                        item.dc,
                        row,
                        if selected {
                            colors.selection
                        } else {
                            colors.panel
                        },
                    );
                    chrome::fill(
                        item.dc,
                        [
                            row[0] + dip(dpi, 8),
                            top + dip(dpi, 12),
                            row[0] + dip(dpi, 12),
                            bottom - dip(dpi, 12),
                        ],
                        item.data as u32,
                    );
                    let mut text = [0u16; 320];
                    let length = SendMessageW(item.window, 0x018A, item.item as usize, 0);
                    if (0..text.len() as H).contains(&length) {
                        let length = SendMessageW(
                            item.window,
                            0x0189,
                            item.item as usize,
                            text.as_mut_ptr() as H,
                        );
                        if (0..text.len() as H).contains(&length) {
                            chrome::label(
                                item.dc,
                                [left + dip(dpi, 24), top, right - dip(dpi, 8), bottom],
                                &String::from_utf16_lossy(&text[..length as usize]),
                                if selected {
                                    colors.selection_text
                                } else {
                                    colors.text
                                },
                                0x8824,
                            );
                        }
                    }
                    if item.state & 0x10 != 0 {
                        DrawFocusRect(item.dc, &row);
                    }
                }
                1
            }
            0x0F | 0x0132..=0x0138 | 0x2B => {
                if let Some(result) = paint_dialog_control(h, id, w, l) {
                    return result;
                }
                DefWindowProcW(h, id, w, l)
            }
            0x0001 => {
                // WM_CREATE
                let dpi = dpi_of(h);
                let english = APP.with_borrow(|a| a.english);
                CreateWindowExW(
                    0,
                    wide("STATIC").as_ptr(),
                    wide("").as_ptr(),
                    0x50000000,
                    dip(dpi, 8),
                    dip(dpi, 8),
                    dip(dpi, 300),
                    dip(dpi, 18),
                    h,
                    2,
                    GetModuleHandleW(null()),
                    null_mut(),
                );
                CreateWindowExW(
                    0,
                    wide("COMBOBOX").as_ptr(),
                    wide("").as_ptr(),
                    0x50210003,
                    dip(dpi, 8),
                    dip(dpi, 28),
                    dip(dpi, 140),
                    dip(dpi, 180),
                    h,
                    3,
                    GetModuleHandleW(null()),
                    null_mut(),
                );
                CreateWindowExW(
                    0,
                    wide("COMBOBOX").as_ptr(),
                    wide("").as_ptr(),
                    0x50210003,
                    dip(dpi, 156),
                    dip(dpi, 28),
                    dip(dpi, 140),
                    dip(dpi, 180),
                    h,
                    4,
                    GetModuleHandleW(null()),
                    null_mut(),
                );
                CreateWindowExW(
                    0,
                    wide("BUTTON").as_ptr(),
                    wide(comments_button_labels(english)[0].1).as_ptr(),
                    0x50010003,
                    dip(dpi, 8),
                    dip(dpi, 56),
                    dip(dpi, 160),
                    dip(dpi, 20),
                    h,
                    5,
                    GetModuleHandleW(null()),
                    null_mut(),
                );
                CreateWindowExW(
                    0x200,
                    wide("LISTBOX").as_ptr(),
                    wide("").as_ptr(),
                    0x50210151,
                    dip(dpi, 8),
                    dip(dpi, 8),
                    dip(dpi, 300),
                    dip(dpi, 310),
                    h,
                    1,
                    GetModuleHandleW(null()),
                    null_mut(),
                );
                for (command, label) in comments_button_labels(english).into_iter().skip(1) {
                    CreateWindowExW(
                        0,
                        wide("BUTTON").as_ptr(),
                        wide(label).as_ptr(),
                        0x5001000B,
                        dip(dpi, 8),
                        0,
                        dip(dpi, 64),
                        dip(dpi, 26),
                        h,
                        command as H,
                        GetModuleHandleW(null()),
                        null_mut(),
                    );
                }
                0
            }
            0x0005 => {
                // WM_SIZE
                let dpi = dpi_of(h);
                let width = (l & 0xFFFF) as i32;
                let height = ((l >> 16) & 0xFFFF) as i32;
                let padding = dip(dpi, 8);
                let inner = (width - padding * 2).max(dip(dpi, 80));
                let half = (inner - dip(dpi, 4)) / 2;
                MoveWindow(
                    GetDlgItem(h, 2),
                    padding,
                    dip(dpi, 8),
                    inner,
                    dip(dpi, 18),
                    1,
                );
                MoveWindow(
                    GetDlgItem(h, 3),
                    padding,
                    dip(dpi, 28),
                    half,
                    dip(dpi, 180),
                    1,
                );
                MoveWindow(
                    GetDlgItem(h, 4),
                    padding + half + dip(dpi, 4),
                    dip(dpi, 28),
                    half,
                    dip(dpi, 180),
                    1,
                );
                MoveWindow(
                    GetDlgItem(h, 5),
                    padding,
                    dip(dpi, 56),
                    inner,
                    dip(dpi, 20),
                    1,
                );
                let list_top = dip(dpi, 82);
                let buttons_height = dip(dpi, 68);
                MoveWindow(
                    GetDlgItem(h, 1),
                    padding,
                    list_top,
                    inner,
                    (height - list_top - buttons_height).max(dip(dpi, 40)),
                    1,
                );
                let gap = dip(dpi, 4);
                let button_width = (inner - gap * 2) / 3;
                let row_top = height - dip(dpi, 62);
                for (position, command) in [504usize, 502, 503, 506, 507, 505].iter().enumerate() {
                    let row = position / 3;
                    let column = position % 3;
                    MoveWindow(
                        GetDlgItem(h, *command as i32),
                        padding + column as i32 * (button_width + gap),
                        row_top + row as i32 * dip(dpi, 30),
                        button_width,
                        dip(dpi, 26),
                        1,
                    );
                }
                0
            }
            0x0111 => {
                if !APP.with_borrow(|a| a.command_available(69)) {
                    return 0;
                }
                let command = w & 0xFFFF;
                let notification = (w >> 16) & 0xFFFF;
                if command == 1 && notification == 1 {
                    let list = GetDlgItem(h, 1);
                    let index = SendMessageW(list, 0x0188, 0, 0) as usize; // LB_GETCURSEL
                    APP.with_borrow_mut(|a| {
                        if let Some(item) = a.comments_visible().get(index).cloned() {
                            a.selected_annotation = Some((item.page, item.index));
                            if item.page != a.view.page {
                                a.load(item.page);
                            }
                            a.home_notice = Some(format!(
                                "{}: {} {}",
                                if a.english {
                                    "Selected"
                                } else {
                                    "Seleccionada"
                                },
                                annotation_kind_label(item.kind, a.english),
                                if item.contents.is_empty() {
                                    String::new()
                                } else {
                                    format!("· {}", item.contents.replace(['\r', '\n'], " "))
                                }
                            ));
                        }
                        a.refresh_comments();
                    });
                    InvalidateRect(APP.with_borrow(|a| a.window), null(), 0);
                    return 0;
                }
                if command == 3 && notification == 1 {
                    let combo = GetDlgItem(h, 3);
                    let index = SendMessageW(combo, 0x0147, 0, 0) as usize; // CB_GETCURSEL
                    APP.with_borrow_mut(|a| {
                        a.comments_type_filter =
                            comments_type_choices().get(index).copied().flatten();
                        a.selected_annotation = None;
                        a.refresh_comments();
                    });
                    return 0;
                }
                if command == 4 && notification == 1 {
                    let combo = GetDlgItem(h, 4);
                    let index = SendMessageW(combo, 0x0147, 0, 0) as usize; // CB_GETCURSEL
                    let data = SendMessageW(combo, 0x0150, index, 0) as usize; // CB_GETITEMDATA
                    APP.with_borrow_mut(|a| {
                        a.comments_page_filter = data.checked_sub(1).map(|value| value as u32);
                        a.selected_annotation = None;
                        a.refresh_comments();
                    });
                    return 0;
                }
                if command == 5 && notification == 0 {
                    let checkbox = GetDlgItem(h, 5);
                    let checked = SendMessageW(checkbox, 0x00F0, 0, 0) != 0; // BM_GETCHECK
                    APP.with_borrow_mut(|a| {
                        a.comments_sort_page = checked;
                        a.refresh_comments();
                    });
                    return 0;
                }
                if !APP.with_borrow(|a| a.command_available(69)) && (3..=12).contains(&(w & 65535))
                {
                    return 0;
                }
                match command {
                    502 => {
                        let info = APP.with_borrow(|a| {
                            a.selected_annotation().map(|item| {
                                (item.page, item.index, item.contents.clone(), a.english)
                            })
                        });
                        if let Some((page, index, current, english)) = info {
                            let title = if english {
                                "Edit annotation"
                            } else {
                                "Editar anotación"
                            };
                            let prompt = if english {
                                "Annotation text (max 8192 characters):"
                            } else {
                                "Texto de la anotación (máx. 8192 caracteres):"
                            };
                            if let Some(text) = prompt_text(
                                APP.with_borrow(|a| a.window),
                                title,
                                prompt,
                                &current,
                                english,
                            ) {
                                APP.with_borrow_mut(|a| {
                                    a.send_update_annotation(page, index, None, Some(text), None);
                                });
                            }
                        }
                    }
                    503 => {
                        let item = APP.with_borrow(|a| a.selected_annotation());
                        if let Some(item) = item {
                            APP.with_borrow_mut(|a| {
                                a.send_remove_annotation(item.page, item.index)
                            });
                        }
                    }
                    504 => {
                        let page = APP.with_borrow(|a| a.selected_annotation().map(|i| i.page));
                        if let Some(page) = page {
                            APP.with_borrow_mut(|a| {
                                if page != a.view.page {
                                    a.load(page);
                                }
                            });
                        }
                    }
                    505 => {
                        ShowWindow(h, 0);
                    }
                    506 => {
                        APP.with_borrow_mut(|a| a.cycle_selected_annotation_color());
                    }
                    507 => {
                        APP.with_borrow_mut(|a| a.cycle_selected_annotation_width());
                    }
                    _ => {}
                }
                0
            }
            0x0010 => {
                // WM_CLOSE
                ShowWindow(h, 0);
                0
            }
            0x0002 => {
                // WM_DESTROY
                APP.with_borrow_mut(|a| a.comments_hwnd = None);
                0
            }
            _ => DefWindowProcW(h, id, w, l),
        }
    }
}

fn select_text_size(window: H, command: usize) {
    const SIZES: [(f32, &str); 15] = [
        (8.0, "8 pt"),
        (9.0, "9 pt"),
        (10.0, "10 pt"),
        (11.0, "11 pt"),
        (12.0, "12 pt"),
        (14.0, "14 pt"),
        (16.0, "16 pt"),
        (18.0, "18 pt"),
        (20.0, "20 pt"),
        (24.0, "24 pt"),
        (28.0, "28 pt"),
        (32.0, "32 pt"),
        (36.0, "36 pt"),
        (48.0, "48 pt"),
        (72.0, "72 pt"),
    ];
    let (state, english) = APP.with_borrow(|a| (a.edit_states(), a.english));
    let is_font = command == 209 || (240..249).contains(&command);
    if !state.enabled(if is_font { 209 } else { 208 }) {
        return;
    }
    let current = state.text_size;
    if command == 209 {
        let entries: Vec<_> = rspdf::engine::TextFont::ALL
            .iter()
            .enumerate()
            .map(|(i, &value)| {
                (
                    240 + i,
                    value.name().to_str().unwrap_or("Helvetica"),
                    true,
                    value.name().to_str().ok() == Some(state.font.as_str()),
                )
            })
            .collect();
        // SAFETY: get the live child control used as fallback popup anchor.
        let anchor = unsafe { GetDlgItem(window, 209) };
        overflow::show(window, if anchor == 0 { window } else { anchor }, &entries);
        return;
    }
    if let Some(font) = command
        .checked_sub(240)
        .and_then(|index| rspdf::engine::TextFont::ALL.get(index))
    {
        APP.with_borrow_mut(|a| a.apply_text_style(TextStyleEdit::Font(*font)));
        return;
    }
    let size = match command {
        208 => {
            let mut entries: Vec<_> = SIZES
                .iter()
                .enumerate()
                .map(|(i, &(size, label))| (220 + i, label, true, size == current))
                .collect();
            entries.push((
                235,
                if english {
                    "Custom size..."
                } else {
                    "Tamaño personalizado..."
                },
                true,
                false,
            ));
            // SAFETY: get the live child control used as fallback popup anchor.
            let anchor = unsafe { GetDlgItem(window, 208) };
            overflow::show(window, if anchor == 0 { window } else { anchor }, &entries);
            return;
        }
        220..=234 => SIZES[command - 220].0,
        235 => {
            let label = if english {
                "Size in points (4 to 144)"
            } else {
                "Tamaño en puntos (4 a 144)"
            };
            let Some(values) =
                prompt_numbers(window, label, &[(label, f64::from(current))], english)
            else {
                return;
            };
            let Some(size) = values.first().filter(|size| (4.0..=144.0).contains(*size)) else {
                APP.with_borrow_mut(|a| a.home_notice = Some(label.into()));
                return;
            };
            *size as f32
        }
        _ => return,
    };
    APP.with_borrow_mut(|a| a.apply_text_style(TextStyleEdit::Size(size)));
}

fn open_overflow_menu(main: H, annotations: bool) {
    let mut rect = [0i32; 4];
    // SAFETY: main window is live; rect receives client bounds.
    unsafe {
        GetClientRect(main, &mut rect);
    }
    let dpi = dpi_of(main);
    let (hidden, entries, anchor) = APP.with_borrow(|a| {
        if annotations {
            let hidden = annotationbar::hidden_commands(&a.annotation_controls, rect[2], dpi);
            let entries = annotationbar::overflow_entries(&hidden, a.bar_states(), a.english);
            (hidden, entries, a.annotation_overflow)
        } else {
            let hidden = editbar::hidden_commands(&a.edit_controls, rect[2], dpi);
            let entries = editbar::overflow_entries(&hidden, a.edit_states(), a.english);
            (hidden, entries, a.edit_overflow)
        }
    });
    if hidden.is_empty() {
        return;
    }
    overflow::show(main, anchor, &entries);
}

fn comments_title(english: bool) -> &'static str {
    if english { "Comments" } else { "Comentarios" }
}

fn comments_button_labels(english: bool) -> [(i32, &'static str); 7] {
    if english {
        [
            (5, "Sort by page"),
            (504, "Go"),
            (502, "Edit"),
            (503, "Delete"),
            (506, "Color"),
            (507, "Width"),
            (505, "Close"),
        ]
    } else {
        [
            (5, "Ordenar por página"),
            (504, "Ir"),
            (502, "Editar"),
            (503, "Eliminar"),
            (506, "Color"),
            (507, "Grosor"),
            (505, "Cerrar"),
        ]
    }
}

fn open_comments_window(main: H, toggle: bool) {
    let (available, existing) = APP.with_borrow(|a| (a.command_available(69), a.comments_hwnd));
    if !available {
        return;
    }
    if let Some(hwnd) = existing {
        // SAFETY: panel window belongs to this UI thread.
        unsafe {
            if IsWindowVisible(hwnd) != 0 {
                if toggle {
                    ShowWindow(hwnd, 0);
                }
                return;
            }
            ShowWindow(hwnd, 5);
        }
        APP.with_borrow_mut(|a| {
            if a.pending_list.is_none()
                && a.annotations_owner != a.tabs.active.map(|doc| (doc, a.generation))
            {
                a.request_annotations();
            } else {
                a.refresh_comments();
            }
        });
        return;
    }
    let mut rect = [0i32; 4];
    // SAFETY: main window is live; rect receives screen bounds.
    unsafe {
        GetWindowRect(main, &mut rect);
    }
    let dpi = dpi_of(main);
    let (outer_w, _) = outer_size(0x00CF0000, 0, dpi, 360, 560);
    let anchor = (rect[2] - outer_w - dip(dpi, 16), rect[1] + dip(dpi, 104));
    let bounds = fit_window(main, 0x00CF0000, 0, 360, 560, Some(anchor));
    let english = APP.with_borrow(|a| a.english);
    // SAFETY: class is registered in run(); title string outlives the call.
    let hwnd = unsafe {
        app_popup(
            main,
            "RSPDFComments",
            comments_title(english),
            0x00CF_0000,
            bounds,
            null_mut(),
        )
    };
    if hwnd == 0 {
        return;
    }
    APP.with_borrow_mut(|a| a.comments_hwnd = Some(hwnd));
    theme::caption(hwnd, APP.with_borrow(|a| a.effective), PALETTE.get());
    // SAFETY: window is live; show it after controls exist.
    unsafe {
        ShowWindow(hwnd, 5);
    }
    APP.with_borrow_mut(|a| a.request_annotations());
}

fn main() -> std::process::ExitCode {
    mark("main");
    match run() {
        Ok(code) => std::process::ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(error) => {
            eprintln!("RSPDF: {error}");
            // The auxiliary backend is headless: a modal error dialog would
            // keep the broken server alive until the parent watchdog kills it.
            if !std::env::args().any(|arg| arg == "--auxiliary") {
                let en = std::env::args().any(|arg| arg == "--en");
                app_error(&visible_error(&error, en));
            }
            std::process::ExitCode::FAILURE
        }
    }
}

fn print_unavailable_notice(reader: &Reader) -> String {
    if reader.showing_home() || reader.tabs.active.is_none() || reader.frame.is_none() {
        return if reader.english {
            "Open a PDF to print".into()
        } else {
            "Abre un PDF para imprimir".into()
        };
    }
    if reader.pending_edit.is_some() || reader.pending {
        return if reader.english {
            "Wait for the current operation to finish before printing".into()
        } else {
            "Espera a que termine la operación actual antes de imprimir".into()
        };
    }
    if !reader.native {
        return if reader.english {
            "The current engine cannot confirm the document's print permissions".into()
        } else {
            "El motor actual no puede confirmar los permisos de impresión del documento".into()
        };
    }
    if reader.english {
        "Printing is not permitted by this PDF".into()
    } else {
        "La impresión no está permitida en este PDF".into()
    }
}

pub(crate) fn visible_error(detail: impl std::fmt::Display, english: bool) -> String {
    let detail = detail.to_string();
    if !detail.to_ascii_lowercase().contains("pdfium") {
        return detail;
    }
    eprintln!("RSPDF: {detail}");
    if english {
        "The PDF could not be processed.".into()
    } else {
        "No se pudo procesar el PDF.".into()
    }
}

fn win32_error(operation: &str) -> String {
    let error = std::io::Error::last_os_error();
    format!("{operation}: {error}")
}

/// Runs the process as an auxiliary IPC backend for PDFium.
fn run_auxiliary(dll: Option<PathBuf>) -> Result<i32, String> {
    let dll_path = dll.ok_or_else(|| "Auxiliary mode requires --dll argument".to_string())?;
    use std::os::windows::io::{BorrowedHandle, FromRawHandle};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(kind: u32) -> H;
        fn GetCurrentProcess() -> H;
        fn DuplicateHandle(
            source_process: H,
            source: H,
            target_process: H,
            target: *mut H,
            access: u32,
            inherit: i32,
            options: u32,
        ) -> i32;
    }
    // SAFETY: the inherited stdin stays open throughout auxiliary mode.
    let stdin = unsafe { GetStdHandle((-10_i32) as u32) };
    if matches!(stdin, 0 | -1) {
        return Err("Auxiliary mode requires an inherited input pipe".into());
    }
    // SAFETY: the live handle remains owned by the process.
    let input = unsafe { BorrowedHandle::borrow_raw(stdin as _) };
    let input = input
        .try_clone_to_owned()
        .map_err(|error| error.to_string())?;
    let stdout = std::io::stdout();
    let input = std::fs::File::from(input);
    if std::env::args_os().any(|arg| arg == "--container-ipc") {
        rspdf::sandbox::verify_container_token()?;
        rspdf::auxiliary_server::serve_container(dll_path, input, stdout.lock())?;
        return Ok(0);
    }
    if let Some(handle) = std::env::args_os().find_map(|arg| {
        arg.to_str()?
            .strip_prefix("--probe-read-handle=")
            .map(str::to_owned)
    }) {
        let handle = handle.parse::<isize>().map_err(|error| error.to_string())?;
        if matches!(handle, 0 | -1) {
            return Err("Invalid probe document handle".into());
        }
        // SAFETY: the kernel validates the raw CLI handle and writes an owned
        // duplicate on success. Ask for read access only and disable inheritance.
        let file = unsafe {
            let mut duplicate = 0;
            let process = GetCurrentProcess();
            if DuplicateHandle(process, handle, process, &mut duplicate, 0x8000_0000, 0, 0) == 0 {
                return Err(win32_error("DuplicateHandle for probe document"));
            }
            std::fs::File::from_raw_handle(duplicate as _)
        };
        rspdf::auxiliary_server::serve_inherited(dll_path, input, stdout.lock(), file)?;
    } else {
        rspdf::auxiliary_server::serve(dll_path, input, stdout.lock())?;
    }
    Ok(0)
}

fn run() -> Result<i32, String> {
    let (force_english, backend_choice, server, persistence, files, dll) = parse_arguments();

    // Internal mode: this process serves the IPC protocol over stdio.
    if server {
        return run_auxiliary(dll);
    }

    let preferences_path = Preference::location(persistence);
    let preference = preferences_path
        .as_deref()
        .map(Preference::read)
        .unwrap_or_default();
    let view_path = preferences_path
        .as_ref()
        .map(|path| path.with_file_name("view.json"));
    let view_preferences = view_path
        .as_deref()
        .map(view_preferences::ViewPreferences::read)
        .unwrap_or_default();
    let language = if force_english {
        language::Preference::English
    } else {
        preferences_path
            .as_ref()
            .map(|path| language::Preference::read(&path.with_file_name("language.conf")))
            .unwrap_or_default()
    };
    let en = language.english();
    let history_path = history::History::location(persistence);
    let history = history::History::lazy(history_path.clone());
    let executable_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(std::path::Path::to_path_buf));
    let local_dll = executable_dir
        .as_ref()
        .map(|dir| dir.join("pdfium.dll"))
        .filter(|path| path.is_file());
    let backend = if backend_choice == BackendChoice::System {
        Backend::System
    } else if let Some(dll) = dll.or(local_dll) {
        Backend::Auxiliary {
            dll,
            diagnostic_lua: backend_choice == BackendChoice::Lua,
        }
    } else if matches!(
        backend_choice,
        BackendChoice::Auxiliary | BackendChoice::Lua
    ) {
        return Err(if en {
            "PDFium unavailable: the verified DLL is missing next to rspdf.exe."
        } else {
            "PDFium no disponible: falta la DLL verificada junto a rspdf.exe."
        }
        .into());
    } else {
        Backend::System
    };
    let native = matches!(backend, Backend::Auxiliary { .. });
    APP.with_borrow_mut(|a| {
        a.english = en;
        a.language = language;
        a.preference = preference;
        a.preferences_path = preferences_path;
        a.view_preferences = view_preferences;
        a.history = history;
        a.native = native;
        a.annotation_bar = true;
    });
    // SAFETY: class name lives through dispatch. Windows copies menu labels.
    unsafe {
        let name = wide("RSPDF");
        let instance = GetModuleHandleW(null());
        if instance == 0 {
            return Err(win32_error("GetModuleHandleW"));
        }
        let icon = app_icon();
        if icon == 0 {
            return Err(win32_error("LoadIconW"));
        }
        let c = Class {
            style: 0x0B,
            proc: handle,
            extra: 0,
            win_extra: 0,
            instance,
            icon,
            cursor: LoadCursorW(0, 32512 as *const u16),
            background: 0,
            menu: null(),
            name: name.as_ptr(),
        };
        if RegisterClassW(&c) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        let organizer_name = wide("RSPDFOrganizer");
        let organizer_class = Class {
            style: 0x3,
            proc: organizer_handle,
            extra: 0,
            win_extra: 0,
            instance,
            icon,
            cursor: LoadCursorW(0, 32512 as *const u16),
            background: 0,
            menu: null(),
            name: organizer_name.as_ptr(),
        };
        if RegisterClassW(&organizer_class) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        let note_name = wide("RSPDFNote");
        let note_class = Class {
            style: 0x0003,
            proc: note_handle,
            extra: 0,
            win_extra: 0,
            instance,
            icon,
            cursor: LoadCursorW(0, 32512 as *const u16),
            background: 0,
            menu: null(),
            name: note_name.as_ptr(),
        };
        if RegisterClassW(&note_class) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        let watermark_name = wide("RSPDFWatermark");
        let watermark_class = Class {
            proc: watermark_dialog::handle,
            name: watermark_name.as_ptr(),
            ..note_class
        };
        if RegisterClassW(&watermark_class) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        let header_name = wide("RSPDFHeaderFooter");
        let header_class = Class {
            proc: header_dialog::handle,
            name: header_name.as_ptr(),
            ..note_class
        };
        if RegisterClassW(&header_class) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        let batch_name = wide("RSPDFBatchCompress");
        let batch_class = Class {
            proc: batch_dialog::handle,
            name: batch_name.as_ptr(),
            ..note_class
        };
        if RegisterClassW(&batch_class) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        let compress_name = wide("RSPDFCompress");
        let compress_class = Class {
            proc: compress_dialog::handle,
            name: compress_name.as_ptr(),
            ..note_class
        };
        if RegisterClassW(&compress_class) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        let print_name = wide("RSPDFPrint");
        let print_class = Class {
            proc: print_dialog::handle,
            name: print_name.as_ptr(),
            ..note_class
        };
        if RegisterClassW(&print_class) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        let help_name = wide("RSPDFHelp");
        let help_class = Class {
            proc: help_dialog::handle,
            name: help_name.as_ptr(),
            ..note_class
        };
        if RegisterClassW(&help_class) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        let qpdf_name = wide("RSPDFExperimentalQpdf");
        let qpdf_class = Class {
            proc: qpdf_dialog::handle,
            name: qpdf_name.as_ptr(),
            ..note_class
        };
        if RegisterClassW(&qpdf_class) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        let ocr_name = wide("RSPDFOcr");
        let ocr_class = Class {
            proc: ocr_dialog::handle,
            name: ocr_name.as_ptr(),
            ..note_class
        };
        if RegisterClassW(&ocr_class) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        let export_name = wide("RSPDFExport");
        let export_class = Class {
            proc: export_dialog::handle,
            name: export_name.as_ptr(),
            ..note_class
        };
        if RegisterClassW(&export_class) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        let sign_name = wide("RSPDFSign");
        let sign_class = Class {
            style: 0x0003,
            proc: signature_handle,
            extra: 0,
            win_extra: 0,
            instance,
            icon,
            cursor: LoadCursorW(0, 32512 as *const u16),
            background: 0,
            menu: null(),
            name: sign_name.as_ptr(),
        };
        if RegisterClassW(&sign_class) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        let props_name = wide("RSPDFProps");
        let props_class = Class {
            style: 0x0003,
            proc: props_handle,
            extra: 0,
            win_extra: 0,
            instance,
            icon,
            cursor: LoadCursorW(0, 32512 as *const u16),
            background: 0,
            menu: null(),
            name: props_name.as_ptr(),
        };
        if RegisterClassW(&props_class) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        let comments_name = wide("RSPDFComments");
        let comments_class = Class {
            style: 0x0003,
            proc: comments_handle,
            extra: 0,
            win_extra: 0,
            instance,
            icon,
            cursor: LoadCursorW(0, 32512 as *const u16),
            background: 0,
            menu: null(),
            name: comments_name.as_ptr(),
        };
        if RegisterClassW(&comments_class) == 0 {
            return Err(win32_error("RegisterClassW"));
        }
        for (class_name, proc) in [
            (
                "RSPDFConfirm",
                confirm_handle as unsafe extern "system" fn(H, u32, usize, H) -> H,
            ),
            (
                "RSPDFCombine",
                tools::combine_handle as unsafe extern "system" fn(H, u32, usize, H) -> H,
            ),
            (
                "RSPDFDivide",
                tools::divide_handle as unsafe extern "system" fn(H, u32, usize, H) -> H,
            ),
        ] {
            let class_wide = wide(class_name);
            let class = Class {
                style: 0,
                proc,
                extra: 0,
                win_extra: 0,
                instance,
                icon,
                cursor: LoadCursorW(0, 32512 as *const u16),
                background: 0,
                menu: null(),
                name: class_wide.as_ptr(),
            };
            if RegisterClassW(&class) == 0 {
                return Err(win32_error("RegisterClassW"));
            }
        }
        mark("class_registered");
        let (menu, theme_menu) =
            chrome::menu(en, language).map_err(|error| format!("CreateMenu: {error}"))?;
        let initial_dpi = dpi_of(0);
        let bounds = view_preferences
            .window
            .and_then(|window| window.bounds(initial_dpi))
            .unwrap_or_else(|| fit_window(0, 0x02cf0000, 16, 1024, 820, None));
        let h = CreateWindowExW(
            16,
            name.as_ptr(),
            name.as_ptr(),
            0x02cf0000,
            bounds[0],
            bounds[1],
            bounds[2],
            bounds[3],
            0,
            menu,
            instance,
            null_mut(),
        );
        if h == 0 {
            let error = win32_error("CreateWindowExW");
            DestroyMenu(menu);
            return Err(error);
        }
        let window_dpi = dpi_of(h);
        if window_dpi != initial_dpi
            && let Some([x, y, w, hgt]) = view_preferences
                .window
                .and_then(|window| window.bounds(window_dpi))
        {
            SetWindowPos(h, 0, x, y, w, hgt, 0x0014);
        }
        mark("window_created");
        set_app_icons(h);
        let controls = toolbar::create_buttons(h, instance, en);
        let workspaces = if en {
            ["Read", "Annotate", "Edit PDF"]
        } else {
            ["Lectura", "Anotaciones", "Editar PDF"]
        };
        for (command, label) in (51..=53).zip(workspaces) {
            let child = CreateWindowExW(
                0,
                wide("BUTTON").as_ptr(),
                wide(label).as_ptr(),
                0x4001000B,
                0,
                0,
                0,
                0,
                h,
                command,
                instance,
                null_mut(),
            );
            if child != 0 {
                toolbar::attach_hover(child);
            }
        }
        let toolbar_tooltip = toolbar::attach_tooltips(h, instance, &controls, en);
        toolbar::refresh(h, &controls, None);
        let annotation_controls = annotationbar::create(h, instance, en);
        let annotation_overflow = overflow::create(h, instance, overflow::ANNOTATION_COMMAND);
        let annotation_tooltip = annotationbar::attach_tooltips(
            h,
            instance,
            &annotation_controls,
            annotation_overflow,
            en,
        );
        let edit_controls = editbar::create(h, instance, en);
        let edit_overflow = overflow::create(h, instance, overflow::EDIT_COMMAND);
        let edit_tooltip = editbar::attach_tooltips(h, instance, &edit_controls, en);
        let more = more_tools_label(en);
        toolbar::set_caption(annotation_overflow, more);
        toolbar::set_caption(edit_overflow, more);
        overflow::attach_tooltip(h, edit_tooltip, edit_overflow, more);
        let search_controls = searchbar::create(h, instance, en);
        if !home::create(h, instance, en) {
            return Err("CreateWindowExW: Home controls".into());
        }
        mark("controls_created");
        let (jobs, receiver) = mpsc::channel();
        let (results, replies) = mpsc::channel();
        let worker = thread::spawn(move || reader_worker::run(h, backend, receiver, results));
        let (io_jobs, io_events) = io_worker::spawn(h, history_path);
        APP.with_borrow_mut(|a| {
            a.window = h;
            a.controls = controls;
            a.annotation_controls = annotation_controls;
            a.annotation_tooltip = annotation_tooltip;
            a.annotation_overflow = annotation_overflow;
            a.edit_controls = edit_controls;
            a.edit_tooltip = edit_tooltip;
            a.edit_overflow = edit_overflow;
            a.search_controls = search_controls;
            a.toolbar_tooltip = toolbar_tooltip;
            a.theme_menu = theme_menu;
            a.jobs = Some(jobs);
            a.results = Some(replies);
            a.io_jobs = Some(io_jobs);
            a.io_events = Some(io_events);
        });
        let mut rect = [0; 4];
        GetClientRect(h, &mut rect);
        let (controls, page) = APP.with_borrow(|a| (a.controls.clone(), a.navigation_state()));
        let dpi = GetDpiForWindow(h) as i32;
        toolbar::layout(h, &controls, rect[2], dpi);
        toolbar::refresh(h, &controls, page);
        sync_tabbar(h, rect[2], dpi);
        sync_home(h, rect, dpi);
        sync_searchbar(h, rect, dpi);
        sync_annotation_bar(h, rect, dpi);
        apply_theme(h, true);
        let initial_title = APP.with_borrow(Reader::title);
        SetWindowTextW(h, wide(&initial_title).as_ptr());
        let maximize = view_preferences
            .window
            .is_none_or(|window| window.maximized);
        let show = if maximize { 3 } else { 1 };
        ShowWindow(h, show);
        // The first ShowWindow can honor inherited STARTUPINFO rather than its argument.
        if IsWindowVisible(h) == 0 || IsIconic(h) != 0 || (IsZoomed(h) != 0) != maximize {
            ShowWindow(h, show);
        }
        if IsWindowVisible(h) == 0 {
            DestroyWindow(h);
            return Err("Win32 created the main window but it remained hidden".into());
        }
        mark("window_visible");
        APP.with_borrow_mut(|a| {
            for p in files {
                a.open(p);
            }
        });
        GetClientRect(h, &mut rect);
        let dpi = dpi_of(h);
        sync_home(h, rect, dpi);
        sync_tabbar(h, rect[2], dpi);
        SetWindowTextW(h, wide(&APP.with_borrow(Reader::title)).as_ptr());
        UpdateWindow(h);

        updater_ui::start(h);
        let mut msg = Msg::default();
        let result = loop {
            match GetMessageW(&mut msg, 0, 0, 0) {
                -1 => break Err(win32_error("GetMessageW")),
                0 => break Ok(msg.w as i32),
                _ => {}
            }
            if msg.id == 0x100
                && msg.w == 27
                && APP.with_borrow_mut(|a| a.rail_resize.take().is_some())
            {
                ReleaseCapture();
                continue;
            }
            if msg.id == 0x100
                && msg.w == 13
                && APP.with_borrow(|a| a.form_fill && a.form_focus.is_some())
            {
                PostMessageW(h, 0x111, 355, 0);
                continue;
            }
            if msg.id == 0x100 && home::list_visible() && GetFocus() == home::list_handle() {
                let command = match msg.w {
                    13 => home::OPEN_SELECTED_COMMAND,
                    46 => home::REMOVE_SELECTED_COMMAND,
                    _ => 0,
                };
                if command != 0 {
                    PostMessageW(h, 0x111, command, 0);
                    continue;
                }
            }
            if msg.id == 0x100
                && msg.w == 13
                && let Some(command) = home::focused_command()
            {
                PostMessageW(h, 0x111, command, 0);
                continue;
            }
            if msg.id == 0x100 && msg.w == 117 && (msg.window == h || IsChild(h, msg.window) != 0) {
                let mut viewport = [0; 4];
                GetClientRect(h, &mut viewport);
                let dpi = GetDpiForWindow(h) as i32;
                let (rail, controls) = APP.with_borrow_mut(|a| {
                    let layout = a.layout(viewport, dpi);
                    a.rail_focus = layout.shows_thumbnails()
                        && !a.rail_pages(&layout).is_empty()
                        && !(a.rail_focus && GetFocus() == h);
                    (a.rail_focus, a.controls.clone())
                });
                if rail {
                    SetFocus(h);
                } else {
                    toolbar::focus_open(h, &controls);
                }
                InvalidateRect(h, null(), 0);
                continue;
            }
            if msg.id == 0x100
                && msg.w == 27
                && (msg.window == h || IsChild(h, msg.window) != 0)
                && APP.with_borrow(|reader| {
                    reader.watermark_cancel.as_ref().is_some_and(|cancel| {
                        cancel.cancel();
                        true
                    })
                })
            {
                continue;
            }
            let edit_focused = msg.id == 0x100
                && APP.with_borrow(|a| a.search_open && GetFocus() == a.search_controls.edit);
            if edit_focused {
                let ctrl = GetKeyState(17) < 0;
                let shift = GetKeyState(16) < 0;
                let command = match msg.w {
                    13 => {
                        if shift {
                            searchbar::PREV_ID
                        } else {
                            searchbar::NEXT_ID
                        }
                    }
                    27 => {
                        if APP.with_borrow(|a| a.export_ticket.is_some()) {
                            searchbar::CMD_CANCEL_EXPORT
                        } else {
                            searchbar::CLOSE_ID
                        }
                    }
                    114 => {
                        if shift {
                            searchbar::PREV_ID
                        } else {
                            searchbar::NEXT_ID
                        }
                    }
                    70 if ctrl => searchbar::CMD_FIND,
                    _ => 0,
                };
                if command != 0 {
                    PostMessageW(h, 0x111, command, 0);
                    continue;
                }
            }
            if msg.id == 0x100 && !edit_focused && (msg.window == h || IsChild(h, msg.window) != 0)
            {
                let ctrl = GetKeyState(17) < 0;
                let shift = GetKeyState(16) < 0;
                let arrow = if GetFocus() == h && matches!(msg.w, 37..=40) {
                    APP.with_borrow(|a| {
                        (a.edit_select_active()
                            && !a.rail_focus
                            && a.pending_edit.is_none()
                            && a.selected_object.as_ref().is_some_and(|object| {
                                object.movable && a.object_is_current(object)
                            }))
                        .then_some(msg.w)
                    })
                } else {
                    None
                };
                if let Some(key) = arrow {
                    let step = if shift { 0.05 } else { 0.005 };
                    let (dx, dy) = match key {
                        37 => (-step, 0.0),
                        38 => (0.0, -step),
                        39 => (step, 0.0),
                        _ => (0.0, step),
                    };
                    APP.with_borrow_mut(|a| a.nudge_selected_object(dx, dy));
                    continue;
                }
                let command = match (ctrl, msg.w) {
                    (true, 72) if shift => 20,
                    (true, 79) => 1,
                    (true, 80) => 410,
                    (true, 87) => 9,
                    (true, 70) => searchbar::CMD_FIND,
                    (true, 67) => searchbar::CMD_COPY,
                    (true, 72) => 60,
                    (true, 90) => 64,
                    (true, 89) => 65,
                    (true, 83) => 66,
                    (true, 65) if GetFocus() == h => searchbar::CMD_SELECT_ALL,
                    (true, 9) => {
                        if shift {
                            17
                        } else {
                            16
                        }
                    }
                    (false, 33) if !APP.with_borrow(Reader::tool_active) => 2,
                    (false, 34) if !APP.with_borrow(Reader::tool_active) => 3,
                    (false, 37) if msg.window == h && !APP.with_borrow(Reader::tool_active) => 2,
                    (false, 39) if msg.window == h && !APP.with_borrow(Reader::tool_active) => 3,
                    (false, 114) => {
                        if shift {
                            searchbar::PREV_ID
                        } else {
                            searchbar::NEXT_ID
                        }
                    }
                    (false, 13) if GetFocus() == h && APP.with_borrow(|a| a.search_open) => {
                        searchbar::NEXT_ID
                    }
                    (false, 13)
                        if GetFocus() == h && APP.with_borrow(Reader::selected_text_ready) =>
                    {
                        204
                    }
                    (false, 46)
                        if GetFocus() == h
                            && APP.with_borrow(|a| {
                                (a.workspace_mode == WorkspaceMode::Annotate
                                    && a.selected_page_annotation().is_some())
                                    || a.selected_object
                                        .as_ref()
                                        .is_some_and(|object| a.object_is_current(object))
                            }) =>
                    {
                        205
                    }
                    (false, 27)
                        if GetFocus() == h
                            || APP.with_borrow(|a| {
                                a.text_insert.is_some()
                                    || a.image_insert.is_some()
                                    || a.object_drag.is_some()
                            }) =>
                    {
                        if APP.with_borrow(|a| {
                            a.annotation_tool.is_some()
                                || a.shape_start.is_some()
                                || a.text_insert.is_some()
                                || a.image_insert.is_some()
                                || a.object_drag.is_some()
                                || a.selected_object.is_some()
                                || a.selected_annotation.is_some()
                                || a.annotation_drag.is_some()
                        }) {
                            78
                        } else if APP.with_borrow(|a| a.export_ticket.is_some()) {
                            searchbar::CMD_CANCEL_EXPORT
                        } else if APP.with_borrow(|a| a.search_open) {
                            searchbar::CLOSE_ID
                        } else {
                            0
                        }
                    }
                    (false, 38) if GetFocus() == h && APP.with_borrow(|a| a.rail_focus) => 2,
                    (false, 40) if GetFocus() == h && APP.with_borrow(|a| a.rail_focus) => 3,
                    (false, 38) if msg.window == h => 10,
                    (false, 40) if msg.window == h => 11,
                    (false, 189 | 109) => 4,
                    (false, 187 | 107) => 5,
                    (false, 48) if GetFocus() == h => 6,
                    _ => 0,
                };
                if command == 78 {
                    // Cancel before a queued button-up can commit the drag.
                    let dragging = APP.with_borrow(|a| a.object_drag.is_some());
                    SendMessageW(h, 0x111, command, 0);
                    if dragging {
                        ReleaseCapture();
                    }
                    continue;
                }
                if command != 0 {
                    PostMessageW(h, 0x111, command, 0);
                    continue;
                }
            }
            if msg.id == 0x100
                && msg.w == 9
                && APP.with_borrow(|a| a.form_fill && a.form_fields_current())
            {
                let shift = GetKeyState(16) < 0;
                let mut viewport = [0i32; 4];
                GetClientRect(h, &mut viewport);
                let dpi = GetDpiForWindow(h) as i32;
                APP.with_borrow_mut(|a| a.cycle_form_focus(shift, viewport, dpi));
                InvalidateRect(h, null(), 0);
                continue;
            }
            let dialog = APP.with_borrow(|a| {
                [
                    a.combine.as_ref().map(|d| d.hwnd),
                    a.divide.as_ref().map(|d| d.hwnd),
                    a.comments_hwnd,
                ]
                .into_iter()
                .flatten()
                .find(|&window| msg.window == window || IsChild(window, msg.window) != 0)
            });
            let target = dialog.unwrap_or(h);
            if IsDialogMessageW(target, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        };
        APP.with_borrow_mut(|a| {
            a.record_progress();
            a.flush_final_progress();
            a.obsolete();
            a.jobs = None;
            a.results = None;
            a.io_jobs = None;
        });
        // The window and its message loop have closed, so atomic disk I/O cannot stall interaction.
        if let Some(path) = view_path
            && let Err(error) = APP.with_borrow(|a| a.view_preferences).write(&path)
        {
            eprintln!("RSPDF: Could not save view preferences: {error}");
        }
        // A synchronous native call can outlive cancellation. Avoid blocking the UI on exit.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        while !worker.is_finished() && std::time::Instant::now() < deadline {
            thread::sleep(std::time::Duration::from_millis(10));
        }
        if worker.is_finished() {
            let _ = worker.join();
        }
        let brush = APP.with_borrow_mut(|a| std::mem::take(&mut a.menu_brush));
        if brush != 0 {
            DeleteObject(brush);
        }
        result
    }
}
#[cfg(test)]
fn last_render(queued: &mpsc::Receiver<Request>) -> Option<(Ticket, u32)> {
    queued
        .try_iter()
        .filter_map(|request| match request {
            Request::Render { id, page, .. } => Some((id, page)),
            _ => None,
        })
        .last()
}

#[cfg(test)]
fn frame(count: u32) -> Arc<Frame> {
    Arc::new(Frame {
        page: 0,
        count,
        width: 1,
        height: 1,
        pixels: vec![0, 0, 0, 255],
    })
}

#[test]
fn fitting() {
    assert_eq!(scale(100, 200, 300, 400, 0), (200, 400));
    assert_eq!(scale(100, 200, 300, 400, -1), (300, 600));
    assert_eq!(scale(100, 200, 300, 400, 125), (125, 250));
}

#[test]
fn pdfium_raster_uses_physical_viewport_and_preserves_zoom_reference() {
    assert_eq!(display_raster(612.0, 792.0, 1224, 792, 0), 612);
    assert_eq!(display_raster(612.0, 792.0, 1224, 792, -1), 1224);
    assert_eq!(display_raster(612.0, 792.0, 1224, 792, 150), 2100);
}

#[test]
fn zoom_keeps_the_document_point_under_the_cursor() {
    let mut reader = Reader::default();
    reader.open("zoom.pdf".into());
    reader.frame = Some(Arc::new(Frame {
        page: 0,
        count: 1,
        width: 800,
        height: 1100,
        pixels: Vec::new(),
    }));
    reader.view.zoom = 200;
    reader.view.left = 310;
    reader.view.offset = 400;
    let client = [0, 0, 960, 720];
    let cursor = (620, 460);
    let before = reader.page_point(cursor.0, cursor.1, client, 144).unwrap();
    reader.zoom_at(5, client, 144, Some(cursor));
    let after = reader.page_point(cursor.0, cursor.1, client, 144).unwrap();
    assert!(reader.view.zoom > 200);
    assert!((before.0 - after.0).abs() < 0.001);
    assert!((before.1 - after.1).abs() < 0.001);
}

#[test]
fn render_real_document() {
    use rspdf::engine::{PdfDocument, PdfEngine};
    let file = std::path::Path::new("tests/fixtures/demo.pdf");
    let cancel = Cancellation::default();
    let mut document = pdf::SystemEngine.open(file, &cancel).unwrap();
    assert_eq!(document.page_count(), None);
    let first = document.render(0, &cancel).unwrap();
    assert_eq!(document.page_count(), Some(3));
    assert_eq!(first.count, 3);
    assert!(first.height > first.width);
    let second = document.render(1, &cancel).unwrap();
    assert!(second.width > second.height);
    assert!(
        pdf::SystemEngine
            .open(std::path::Path::new("tests/fixtures/corrupt.pdf"), &cancel)
            .unwrap()
            .render(0, &cancel)
            .is_err()
    );
}

#[test]
fn fit_width_preserves_aspect_ratio_in_a_narrow_viewport() {
    assert_eq!(scale(4, 200, 0, 100, -1), (1, 50));
    assert_eq!(scale(4, 200, -12, 100, -1), (1, 50));
}

#[test]
fn closing_inactive_tab_keeps_active_request_and_closing_active_cancels_it() {
    let (jobs, queued) = mpsc::channel();
    let (send, results) = mpsc::channel();
    let mut reader = Reader {
        jobs: Some(jobs),
        results: Some(results),
        ..Reader::default()
    };
    reader.open("a.pdf".into());
    let a = reader.tabs.active.unwrap();
    let Request::Render {
        id: stale,
        cancel: old,
        ..
    } = queued
        .try_iter()
        .filter(|request| matches!(request, Request::Render { .. }))
        .last()
        .unwrap()
    else {
        panic!("expected render A");
    };
    reader.open("b.pdf".into());
    let b = reader.tabs.active.unwrap();
    let Request::Render {
        id: live, cancel, ..
    } = queued
        .try_iter()
        .filter(|request| matches!(request, Request::Render { .. }))
        .last()
        .unwrap()
    else {
        panic!("expected render B");
    };
    assert!(old.check().is_err());
    send.send(ResultMessage::Page(stale, 0, Err("stale".into())))
        .unwrap();
    reader.receive();
    assert!(reader.pending && reader.view.error.is_none());
    reader.close_tab(a);
    assert_eq!(reader.tabs.active, Some(b));
    assert!(reader.pending && cancel.check().is_ok());
    assert!(matches!(
        queued.try_recv(),
        Ok(Request::ForgetDocument { document }) if document == a
    ));
    assert!(queued.try_recv().is_err());
    reader.close_tab(b);
    assert_eq!(reader.tabs.active, None);
    assert!(cancel.check().is_err());
    assert!(matches!(
        queued.try_recv(),
        Ok(Request::ForgetDocument { document }) if document == b
    ));
    assert!(matches!(queued.try_recv(), Ok(Request::Close)));
    send.send(ResultMessage::Page(live, 0, Err("late".into())))
        .unwrap();
    reader.receive();
    assert!(!reader.pending && reader.frame.is_none() && reader.view.error.is_none());
}

#[test]
fn failed_annotation_raster_recovers_without_replaying_drag() {
    for (wrong_page, fails_twice) in [(false, false), (true, false), (false, true)] {
        let (jobs, queued) = mpsc::channel();
        let (send, results) = mpsc::channel();
        let mut reader = Reader {
            jobs: Some(jobs),
            results: Some(results),
            ..Reader::default()
        };
        reader.open("drag.pdf".into());
        let (id, _) = last_render(&queued).unwrap();
        let old_frame = frame(2);
        reader.frame = Some(Arc::clone(&old_frame));
        let bounds = TextRect {
            left: 0.2,
            top: 0.2,
            right: 0.5,
            bottom: 0.5,
        };
        let item = AnnotationInfo {
            page: 0,
            index: 0,
            kind: AnnotationKind::Rectangle,
            color: AnnotationColor {
                red: 0,
                green: 0,
                blue: 255,
                alpha: 255,
            },
            rect: bounds,
            contents: String::new(),
            width: Some(3.0),
        };
        reader.annotation_presentation = Some(AnnotationPresentation {
            edit: id,
            raster: Some(id),
            retried: false,
            drag: AnnotationDrag {
                item: item.clone(),
                bounds,
                start: (0.2, 0.2),
                resize: (false, false),
            },
            layers: None,
        });
        let failure = || Err(PdfError::Backend("simulated raster timeout".into()));
        let (page, result) = if wrong_page {
            (1, Ok(frame(2)))
        } else {
            (0, failure())
        };
        send.send(ResultMessage::Page(id, page, result)).unwrap();
        reader.receive();
        let Request::Render {
            id: retry, page: 0, ..
        } = queued.try_recv().unwrap()
        else {
            panic!("expected a read-only render retry");
        };
        assert_ne!(id, retry);
        assert!(Arc::ptr_eq(reader.frame.as_ref().unwrap(), &old_frame));
        assert!(reader.annotation_visual().is_some());
        send.send(ResultMessage::Page(id, 0, Ok(frame(2)))).unwrap();
        reader.receive();
        assert_eq!(
            reader.annotation_presentation.as_ref().unwrap().raster,
            Some(retry)
        );
        if fails_twice {
            send.send(ResultMessage::Page(retry, 0, failure())).unwrap();
            reader.receive();
            assert!(reader.annotation_presentation.is_none() && reader.frame.is_none());
            assert!(queued.try_recv().is_err());
            reader.load(0);
        }
        let current = if fails_twice {
            last_render(&queued).unwrap().0
        } else {
            retry
        };
        send.send(ResultMessage::Page(current, 0, Ok(frame(2))))
            .unwrap();
        reader.receive();
        assert!(reader.annotation_presentation.is_none());
        assert!(!Arc::ptr_eq(reader.frame.as_ref().unwrap(), &old_frame));
        reader.workspace_mode = WorkspaceMode::Annotate;
        reader.annotations = vec![item];
        reader.annotations_owner = Some((current.document, current.generation));
        let client = [0, 0, 1000, 800];
        let [x, y, w, h] = reader.page_rect(client, 96).unwrap();
        assert!(reader.begin_annotation_drag(x + w / 3, y + h / 3, client, 96));
        reader.update_annotation_drag(x + w / 2, y + h / 2, client, 96);
        assert_ne!(reader.annotation_drag.as_ref().unwrap().bounds, bounds);
    }
}

#[test]
fn restores_recent_page_and_zoom_within_document_range() {
    let (jobs, queued) = mpsc::channel();
    let (send, results) = mpsc::channel();
    let mut reader = Reader {
        jobs: Some(jobs),
        results: Some(results),
        ..Reader::default()
    };
    reader.open_document("demo.pdf".into(), Some((5, 150)));
    let (ticket, page) = last_render(&queued).unwrap();
    assert_eq!(page, 5);
    assert_eq!((reader.view.page, reader.view.zoom), (5, 150));
    send.send(ResultMessage::Page(ticket, 2, Ok(frame(3))))
        .unwrap();
    reader.receive();
    assert_eq!((reader.view.page, reader.view.count), (2, Some(3)));
    assert_eq!(reader.view.zoom, 150);
    assert!(reader.view.error.is_none());
    assert!(matches!(
        queued.try_recv(),
        Ok(Request::DocumentState { id, .. }) if id == ticket
    ));
    assert!(queued.try_recv().is_err());
}

#[test]
fn new_tabs_use_preferred_zoom_without_overwriting_recent_zoom() {
    let mut reader = Reader::default();
    reader.view_preferences.zoom = -1;
    reader.open_document("recent.pdf".into(), Some((2, 175)));
    assert_eq!(reader.view.zoom, 175);
    assert_eq!(reader.view_preferences.zoom, -1);
    reader.open("new.pdf".into());
    assert_eq!(reader.view.zoom, -1);
    reader.open("recent.pdf".into());
    assert_eq!(reader.view.zoom, 175);
}

#[test]
fn failed_open_and_disabled_history_are_not_recorded() {
    let (jobs, queued) = mpsc::channel();
    let (send, results) = mpsc::channel();
    let mut reader = Reader {
        jobs: Some(jobs),
        results: Some(results),
        ..Reader::default()
    };
    reader.open("corrupt.pdf".into());
    let (id, page) = last_render(&queued).unwrap();
    send.send(ResultMessage::Page(
        id,
        page,
        Err(rspdf::engine::PdfError::Backend("bad".into())),
    ))
    .unwrap();
    reader.receive();
    assert!(reader.view.error.is_some());
    assert!(reader.history.entries.is_empty());

    reader.open("demo.pdf".into());
    let (id, page) = last_render(&queued).unwrap();
    send.send(ResultMessage::Page(id, page, Ok(frame(3))))
        .unwrap();
    reader.receive();
    assert!(reader.view.error.is_none());
    assert!(reader.history.entries.is_empty());
}

#[cfg(test)]
fn recent_event(reader: &mut Reader, request: u64, name: &str, outcome: io_worker::RecentOutcome) {
    let (sender, receiver) = mpsc::channel();
    reader.io_events = Some(receiver);
    reader.pending_recent = Some(request);
    sender
        .send(io_worker::Event::RecentChecked {
            request,
            name: name.into(),
            outcome,
        })
        .unwrap();
    reader.receive();
}

#[cfg(test)]
fn wait_io(reader: &mut Reader, condition: impl Fn(&Reader) -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        reader.receive();
        if condition(reader) {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "IO event timed out");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn missing_and_changed_recent_files_report_understandable_state() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let folder = std::env::temp_dir().join(format!("rspdf-main-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let missing = folder.join("missing.pdf");
    let mut history = history::History::open(Some(folder.join("history.conf")));
    history.record_open(&missing, 2, 150, 1, 1, 10).unwrap();
    let mut reader = Reader {
        history,
        ..Reader::default()
    };
    recent_event(
        &mut reader,
        1,
        "missing.pdf",
        io_worker::RecentOutcome::Missing,
    );
    assert!(
        reader
            .home_notice
            .as_deref()
            .is_some_and(|text| text.contains("no está disponible"))
    );
    assert!(reader.tabs.items.is_empty());

    let changed = folder.join("changed.pdf");
    std::fs::write(&changed, b"%PDF-1.4 changed").unwrap();
    let mut history = history::History::open(Some(folder.join("history.conf")));
    history.record_open(&changed, 2, 150, 1, 1, 10).unwrap();
    let mut reader = Reader {
        history,
        ..Reader::default()
    };
    recent_event(
        &mut reader,
        2,
        "changed.pdf",
        io_worker::RecentOutcome::Ready {
            path: changed,
            page: 0,
            zoom: 0,
            changed: true,
        },
    );
    assert_eq!(reader.tabs.items.len(), 1);
    assert_eq!((reader.view.page, reader.view.zoom), (0, 0));
    assert!(
        reader
            .home_notice
            .as_deref()
            .is_some_and(|text| text.contains("cambió"))
    );

    let (sender, receiver) = mpsc::channel();
    reader.io_events = Some(receiver);
    reader.pending_recent = Some(9);
    sender
        .send(io_worker::Event::RecentChecked {
            request: 8,
            name: "stale.pdf".into(),
            outcome: io_worker::RecentOutcome::Ready {
                path: folder.join("stale.pdf"),
                page: 0,
                zoom: 0,
                changed: false,
            },
        })
        .unwrap();
    reader.receive();
    assert_eq!(reader.tabs.items.len(), 1);
    assert_eq!(reader.pending_recent, Some(9));
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn pending_history_retries_and_coalesces_without_blocking() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let folder = std::env::temp_dir().join(format!("rspdf-main-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let saved = folder.join("history.conf");
    let (jobs, queued) = mpsc::sync_channel(1);
    let filler = jobs.clone();
    filler
        .try_send(io_worker::Request::Clear { request: 0 })
        .unwrap();
    let (events, receiver) = mpsc::channel();
    let mut reader = Reader {
        history: history::History::open(Some(saved)),
        io_jobs: Some(jobs),
        io_events: Some(receiver),
        ..Reader::default()
    };
    reader.open_document("demo.pdf".into(), None);
    reader.record_open();
    assert_eq!(reader.pending_opens.len(), 1);
    let _ = queued.try_recv().unwrap();
    reader.receive_io();
    assert!(
        reader.pending_opens.is_empty(),
        "pending open was not retried"
    );
    match queued.try_recv().unwrap() {
        io_worker::Request::RecordOpen { path, page, zoom } => {
            assert_eq!(path.file_name().unwrap(), "demo.pdf");
            assert_eq!((page, zoom), (0, 0));
        }
        _ => panic!("expected retried RecordOpen"),
    }
    reader.view.page = 1;
    reader.view.zoom = 150;
    reader.record_progress();
    match queued.try_recv().unwrap() {
        io_worker::Request::UpdateProgress { page, zoom, .. } => {
            assert_eq!((page, zoom), (1, 150));
        }
        _ => panic!("expected first UpdateProgress"),
    }
    assert!(reader.progress_in_flight);
    reader.view.page = 2;
    reader.view.zoom = 200;
    reader.record_progress();
    assert_eq!(reader.pending_progress.len(), 1);
    assert!(
        queued.try_recv().is_err(),
        "extra progress was not coalesced"
    );
    events.send(io_worker::Event::ProgressDone).unwrap();
    reader.receive_io();
    assert!(
        reader.progress_in_flight,
        "the coalesced update is now in flight"
    );
    assert!(reader.pending_progress.is_empty());
    match queued.try_recv().unwrap() {
        io_worker::Request::UpdateProgress { page, zoom, .. } => {
            assert_eq!((page, zoom), (2, 200));
        }
        _ => panic!("expected latest UpdateProgress"),
    }
    events.send(io_worker::Event::ProgressDone).unwrap();
    reader.receive_io();
    assert!(!reader.progress_in_flight);
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn history_failure_notice_is_shown_and_cleared() {
    let (sender, receiver) = mpsc::channel();
    let mut reader = Reader {
        io_events: Some(receiver),
        ..Reader::default()
    };
    sender.send(io_worker::Event::HistorySaveFailed).unwrap();
    reader.receive_io();
    assert_eq!(
        reader.home_notice.as_deref(),
        Some(history_save_failed(false))
    );
    sender.send(io_worker::Event::Entries(Vec::new())).unwrap();
    reader.receive_io();
    assert!(reader.home_notice.is_none());
}

#[test]
fn failed_history_removal_keeps_entries_and_shows_notice() {
    use std::os::windows::fs::OpenOptionsExt;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let folder = std::env::temp_dir().join(format!("rspdf-main-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let saved = folder.join("history.conf");
    let demo = folder.join("demo.pdf");
    let single = folder.join("single.pdf");
    std::fs::write(&demo, b"%PDF-1.4 synthetic").unwrap();
    std::fs::write(&single, b"%PDF-1.4 synthetic").unwrap();
    let mut history = history::History::open(Some(saved.clone()));
    history.record_open(&demo, 1, 150, 1, 1, 20).unwrap();
    history.record_open(&single, 0, 0, 1, 1, 10).unwrap();
    let history_path = Some(saved.clone());
    let (io_jobs, io_events) = io_worker::spawn(0, history_path.clone());
    let mut reader = Reader {
        history: history::History::lazy(history_path),
        io_jobs: Some(io_jobs),
        io_events: Some(io_events),
        ..Reader::default()
    };
    wait_io(&mut reader, |reader| reader.history.entries.len() == 2);
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&saved)
        .unwrap();
    reader.clear_history();
    assert_eq!(reader.history.entries.len(), 2);
    assert_eq!(
        reader.home_notice.as_deref(),
        Some(history_updating_label(false))
    );
    wait_io(&mut reader, |reader| reader.history_pending == 0);
    assert_eq!(reader.history.entries.len(), 2);
    assert_eq!(
        reader.home_notice.as_deref(),
        Some(history_save_failed(false))
    );
    reader.home_notice = None;
    reader.remove_recent(0);
    assert_eq!(reader.history.entries.len(), 2);
    wait_io(&mut reader, |reader| reader.history_pending == 0);
    assert_eq!(reader.history.entries.len(), 2);
    assert_eq!(
        reader.home_notice.as_deref(),
        Some(history_save_failed(false))
    );
    drop(lock);
    reader.clear_history();
    wait_io(&mut reader, |reader| {
        reader.history_pending == 0 && reader.history.entries.is_empty()
    });
    assert!(reader.home_notice.is_none());
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn page_overlay_geometry_scales_across_dpi() {
    let normalized = TextRect {
        left: 0.25,
        top: 0.5,
        right: 0.75,
        bottom: 0.75,
    };
    for dpi in [96, 120, 144, 192] {
        let scale = dpi as f64 / 96.0;
        let page = [179, 100, (810.0 * scale) as i32, (617.0 * scale) as i32];
        let mapped = page_rect_screen(page, normalized);
        assert_eq!(
            mapped[0],
            page[0] + (f64::from(page[2]) * 0.25).round() as i32
        );
        assert_eq!(
            mapped[1],
            page[1] + (f64::from(page[3]) * 0.5).round() as i32
        );
        assert_eq!(
            mapped[2],
            page[0] + (f64::from(page[2]) * 0.75).round() as i32
        );
        assert_eq!(
            mapped[3],
            page[1] + (f64::from(page[3]) * 0.75).round() as i32
        );
    }
    let inside = page_rect_screen(
        [0, 0, 100, 100],
        TextRect {
            left: -1.0,
            top: -1.0,
            right: 2.0,
            bottom: 2.0,
        },
    );
    assert_eq!(inside, [0, 0, 100, 100]);
}
