use crate::compress_dialog::{PRESETS, human_bytes, profile_name};
use crate::reader_worker::{CompressionResult, Request};
use crate::tabs::Ticket;
use crate::{APP, GetDlgItem, IsChild, IsWindow, PALETTE, chrome, tools, wide, win::*};
use rspdf::{
    encode::ImageFormat,
    engine::{Cancellation, PdfError},
};
use std::{cell::RefCell, path::PathBuf};

pub const COMMAND: usize = 373;
pub const WATERMARK_COMMAND: usize = 375;
pub const EXPORT_COMMAND: usize = 374;
const UPDATE: u32 = 0x8001;
const START: usize = 1;
const CLOSE: usize = 2;
const ADD: usize = 3;
const REMOVE: usize = 4;
const DESTINATION: usize = 5;
const FILES: usize = 10;
const PROFILE: usize = 11;
const DPI: usize = 12;
const QUALITY: usize = 13;
const FOLDER: usize = 14;
const OVERALL: usize = 15;
const INDIVIDUAL: usize = 16;
const TAB: u32 = 0x10000;
const LIMIT: usize = 256;

struct Row {
    path: PathBuf,
    outcome: String,
}

impl Row {
    fn display(&self) -> Vec<u16> {
        let name = self
            .path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy();
        let folder = self
            .path
            .parent()
            .map_or_else(String::new, |path| path.display().to_string());
        if self.outcome.is_empty() {
            wide(&format!("{name}    ·    {folder}"))
        } else {
            wide(&format!("{name}    {}    ·    {folder}", self.outcome))
        }
    }
}

struct Batch {
    next: usize,
    submitted: Option<usize>,
    format: Option<ImageFormat>,
    dpi: u32,
    quality: u8,
    cancel: Cancellation,
    cancelled: bool,
    progress: (u8, u32, u32),
}

struct Dialog {
    window: H,
    english: bool,
    export: bool,
    watermark: Option<std::sync::Arc<crate::watermark_dialog::Settings>>,
    rows: Vec<Row>,
    directory: Option<PathBuf>,
    batch: Option<Batch>,
    update_posted: bool,
    completed: bool,
    processed: usize,
}

thread_local! {
    static DIALOG: RefCell<Option<Dialog>> = const { RefCell::new(None) };
}

fn label(english: bool, es: &str, en: &str) -> String {
    if english { en } else { es }.into()
}

fn control(window: H, id: usize) -> H {
    // SAFETY: this is a live window and the IDs are integral child identifiers.
    unsafe { GetDlgItem(window, id as i32) }
}

fn name_controls(names: &[(H, &str)]) {
    use std::ffi::c_void;
    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    const CLASS: Guid = Guid(
        0xb5f8350b,
        0x0548,
        0x48b1,
        [0xa6, 0xee, 0x88, 0xbd, 0, 0xb4, 0xa5, 0xe7],
    );
    const INTERFACE: Guid = Guid(
        0x6e26e776,
        0x04f0,
        0x495d,
        [0x80, 0xe4, 0x33, 0x30, 0x35, 0x2e, 0x31, 0x69],
    );
    const NAME: Guid = Guid(
        0x608d3df8,
        0x8128,
        0x4aa7,
        [0xa4, 0x28, 0xf5, 0x5e, 0x49, 0x26, 0x72, 0x91],
    );
    #[repr(C)]
    struct Props {
        query: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        identity_methods: [usize; 4],
        set_hwnd_string:
            unsafe extern "system" fn(*mut c_void, H, u32, u32, Guid, *const u16) -> i32,
    }
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, apartment: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            class: *const Guid,
            outer: *mut c_void,
            scope: u32,
            interface: *const Guid,
            object: *mut *mut c_void,
        ) -> i32;
    }
    // SAFETY: this runs on the window owner thread; COM supplies a valid
    // IAccPropServices vtable and annotations are copied before returning.
    unsafe {
        let initialized = CoInitializeEx(std::ptr::null_mut(), 2);
        if initialized < 0 && initialized as u32 != 0x8001_0106 {
            return;
        }
        let mut object = std::ptr::null_mut::<c_void>();
        if CoCreateInstance(&CLASS, std::ptr::null_mut(), 1, &INTERFACE, &mut object) >= 0
            && !object.is_null()
        {
            let props = &**object.cast::<*const Props>();
            for &(window, name) in names {
                if window != 0 {
                    (props.set_hwnd_string)(
                        object,
                        window,
                        0xffff_fffc,
                        0,
                        NAME,
                        wide(name).as_ptr(),
                    );
                }
            }
            (props.release)(object);
        }
        if initialized >= 0 {
            CoUninitialize();
        }
    }
}

fn set(window: H, id: usize, text: &str) {
    unsafe { SetWindowTextW(control(window, id), wide(text).as_ptr()) };
}

fn message(window: H, id: usize, msg: u32, w: usize, l: H) -> H {
    unsafe { SendMessageW(control(window, id), msg, w, l) }
}

fn ticket(index: usize) -> Ticket {
    Ticket {
        document: 0,
        generation: u64::MAX,
        request: index as u64,
    }
}

impl Dialog {
    fn queue_update(&mut self) {
        if !self.update_posted {
            self.update_posted = unsafe { PostMessageW(self.window, UPDATE, 0, 0) } != 0;
        }
    }

    fn append_row(&self, row: &Row) {
        let text = row.display();
        message(self.window, FILES, 0x180, 0, text.as_ptr() as H);
    }

    fn add(&mut self, paths: Vec<PathBuf>) {
        if self.batch.is_some() || self.completed {
            return;
        }
        for path in paths {
            if self.rows.len() == LIMIT {
                set(self.window, INDIVIDUAL, &format!("PDF: {LIMIT}"));
                break;
            }
            let pdf = path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"));
            if pdf && path.is_file() && !self.rows.iter().any(|row| row.path == path) {
                let row = Row {
                    path,
                    outcome: String::new(),
                };
                self.append_row(&row);
                self.rows.push(row);
            }
        }
        if let Some(row) = self.rows.first() {
            message(self.window, FILES, 0x186, 0, 0);
            if self.directory.is_none() {
                self.directory = row.path.parent().map(PathBuf::from);
                self.show_folder();
            }
        }
        self.refresh();
    }

    fn show_folder(&self) {
        if let Some(directory) = &self.directory {
            set(self.window, FOLDER, &directory.to_string_lossy());
        }
    }

    fn refresh(&self) {
        let editing = self.batch.is_none() && !self.completed;
        let profile = message(self.window, PROFILE, 0x147, 0, 0);
        let custom = profile == 3;
        if !self.export
            && let Some((dpi, quality)) = PRESETS.get(profile as usize)
        {
            set(self.window, DPI, &dpi.to_string());
            set(self.window, QUALITY, &quality.to_string());
        }
        for id in [ADD, REMOVE, DESTINATION, PROFILE, DPI, QUALITY, START] {
            let enabled = editing
                && match id {
                    REMOVE => !self.rows.is_empty(),
                    DPI => self.export || custom,
                    QUALITY => {
                        if self.export {
                            profile == 1
                        } else {
                            custom
                        }
                    }
                    START => !self.rows.is_empty() && self.directory.is_some(),
                    _ => true,
                };
            unsafe { EnableWindow(control(self.window, id), i32::from(enabled)) };
        }
        set(
            self.window,
            CLOSE,
            &if self.batch.is_some() {
                label(self.english, "Cancelar", "Cancel")
            } else {
                label(self.english, "Cerrar", "Close")
            },
        );
    }

    fn show_progress(&self) {
        let Some(batch) = &self.batch else {
            return;
        };
        let index = batch.next;
        let (phase, done, total) = batch.progress;
        set(
            self.window,
            OVERALL,
            &format!(
                "{} {index} / {}",
                label(self.english, "Procesados", "Processed"),
                self.rows.len()
            ),
        );
        let status = if batch.cancelled {
            label(self.english, "Cancelando…", "Cancelling…")
        } else if phase == 1 {
            label(self.english, "Validando copia…", "Validating copy…")
        } else if total == 0 {
            label(self.english, "Abriendo documento…", "Opening document…")
        } else {
            format!(
                "{} {done} / {total}",
                label(self.english, "Páginas", "Pages")
            )
        };
        let source = &self.rows[index].path;
        let name = source
            .file_name()
            .unwrap_or(source.as_os_str())
            .to_string_lossy();
        set(self.window, INDIVIDUAL, &format!("{name} — {status}"));
    }

    fn next(&mut self) {
        let Some(batch) = self.batch.as_ref() else {
            return;
        };
        if batch.cancelled || batch.next == self.rows.len() {
            let done = batch.next;
            let status = if batch.cancelled {
                label(self.english, "Lote cancelado", "Batch cancelled")
            } else {
                label(self.english, "Lote finalizado", "Batch complete")
            };
            set(
                self.window,
                OVERALL,
                &format!("{status} · {done} / {}", self.rows.len()),
            );
            set(self.window, INDIVIDUAL, "");
            self.batch = None;
            self.completed = true;
            self.processed = done;
            self.refresh();
            return;
        }
        self.show_progress();
        let index = batch.next;
        let source = &self.rows[index].path;
        let mut name = source.file_stem().unwrap_or_default().to_os_string();
        let folder = self.directory.as_ref().unwrap();
        let (request, collision) = if let Some(settings) = &self.watermark {
            name.push("-watermark.pdf");
            let destination = folder.join(name);
            let collision = destination.exists();
            let mut protected: Vec<_> = self.rows.iter().map(|row| row.path.clone()).collect();
            APP.with_borrow(|app| {
                protected.extend(app.tabs.items.iter().map(|tab| tab.path.clone()))
            });
            (
                Request::WatermarkCopy {
                    id: ticket(index),
                    path: source.clone(),
                    destination,
                    protected,
                    settings: settings.clone(),
                    cancel: batch.cancel.clone(),
                },
                collision,
            )
        } else if let Some(format) = batch.format {
            name.push("-pages.");
            name.push(format.extension());
            (
                Request::ExportImages {
                    id: ticket(index),
                    path: source.clone(),
                    output: folder.join(name),
                    pages: Vec::new(),
                    batch: true,
                    dpi: batch.dpi,
                    format,
                    quality: batch.quality,
                    overwrite: false,
                    cancel: batch.cancel.clone(),
                },
                false,
            )
        } else {
            name.push("-comprimido.pdf");
            let destination = folder.join(name);
            let collision = destination.exists();
            let mut protected: Vec<_> = self.rows.iter().map(|row| row.path.clone()).collect();
            APP.with_borrow(|app| {
                protected.extend(app.tabs.items.iter().map(|tab| tab.path.clone()))
            });
            (
                Request::CompressPdf {
                    id: ticket(index),
                    path: source.clone(),
                    destination,
                    overwrite: false,
                    protected,
                    max_dpi: batch.dpi,
                    quality: batch.quality,
                    cancel: batch.cancel.clone(),
                },
                collision,
            )
        };
        let jobs = APP.with_borrow(|app| app.jobs.clone());
        if collision {
            self.finish_row(Err(PdfError::Access(label(
                self.english,
                "Ya existe un archivo con ese nombre",
                "Output file already exists",
            ))));
            self.queue_update();
        } else if jobs.is_none_or(|jobs| jobs.send(request).is_err()) {
            self.finish_row(Err(PdfError::Backend(label(
                self.english,
                "Motor no disponible",
                "PDF engine unavailable",
            ))));
            self.queue_update();
        }
    }

    fn finish_row(&mut self, result: Result<String, PdfError>) {
        let batch = self.batch.as_mut().unwrap();
        let index = batch.next;
        let english = self.english;
        let failed = result.is_err();
        self.rows[index].outcome = match result {
            Ok(text) => text,
            Err(PdfError::PasswordProtected) => label(
                english,
                "Omitido · requiere contraseña",
                "Skipped · password required",
            ),
            Err(PdfError::Cancelled) => label(english, "Cancelado", "Cancelled"),
            Err(error) => format!(
                "{} · {}",
                label(english, "Omitido", "Skipped"),
                crate::visible_error(error, english)
            ),
        };
        if failed && batch.format.is_some() && batch.progress.1 != 0 {
            let count = batch.progress.1;
            self.rows[index].outcome.push_str(&format!(
                " ? {count} {}",
                label(english, "guardadas", "saved")
            ));
        }
        batch.next += 1;
        batch.progress = (0, 0, 0);
    }
}

fn compression_summary(stats: CompressionResult, english: bool) -> String {
    let percent = if stats.original_bytes == 0 {
        0.0
    } else {
        (1.0 - stats.output_bytes as f64 / stats.original_bytes as f64) * 100.0
    };
    format!(
        "{} → {}  ({percent:.1} %){}",
        human_bytes(stats.original_bytes),
        human_bytes(stats.output_bytes),
        if percent < 0.0 {
            label(english, " · Copia mayor", " · Larger copy")
        } else {
            String::new()
        }
    )
}

pub fn complete_images(id: Ticket, result: &Result<PathBuf, PdfError>) -> bool {
    if id.generation != u64::MAX || id.document != 0 {
        return false;
    }
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state
            && let Some(batch) = dialog.batch.as_ref()
            && (batch.format.is_some() || dialog.watermark.is_some())
            && id == ticket(batch.next)
        {
            let outcome = result
                .as_ref()
                .map(|_| {
                    if dialog.watermark.is_some() {
                        return label(dialog.english, "Copia guardada", "Copy saved");
                    }
                    format!(
                        "{} {}",
                        batch.progress.1,
                        label(dialog.english, "im?genes guardadas", "images saved")
                    )
                })
                .map_err(|error| match error {
                    PdfError::Cancelled => PdfError::Cancelled,
                    PdfError::PasswordProtected => PdfError::PasswordProtected,
                    _ => PdfError::Backend(error.to_string()),
                });
            dialog.finish_row(outcome);
            dialog.queue_update();
        }
    });
    true
}

pub fn progress(id: Ticket, phase: u8, done: u32, total: u32) -> bool {
    if id.generation != u64::MAX || id.document != 0 {
        return false;
    }
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state {
            if let Some(batch) = dialog
                .batch
                .as_mut()
                .filter(|batch| id == ticket(batch.next))
            {
                batch.progress = (phase, done, total);
            }
            dialog.queue_update();
        }
    });
    true
}

pub fn complete(
    id: Ticket,
    result: Result<CompressionResult, PdfError>,
) -> Result<(), Result<CompressionResult, PdfError>> {
    if id.generation != u64::MAX || id.document != 0 {
        return Err(result);
    }
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state
            && dialog
                .batch
                .as_ref()
                .is_some_and(|batch| id == ticket(batch.next))
        {
            dialog.finish_row(result.map(|stats| compression_summary(stats, dialog.english)));
            dialog.queue_update();
        }
    });
    Ok(())
}

fn progress_tracks(window: H) -> [[i32; 4]; 2] {
    let dpi = crate::dpi_of(window);
    let px = |value| crate::dip(dpi, value);
    [
        [px(20), px(349), px(710), px(354)],
        [px(20), px(378), px(710), px(383)],
    ]
}

fn paint_progress(window: H) {
    // SAFETY: BeginPaint supplies the clipped DC used for this paint message.
    unsafe {
        let mut paint = [0; 9];
        let mut rect = [0; 4];
        GetClientRect(window, &mut rect);
        let dc = BeginPaint(window, &mut paint);
        if dc == 0 {
            return;
        }
        let colors = PALETTE.get();
        chrome::fill(dc, rect, colors.surface);
        DIALOG.with_borrow(|state| {
            let Some(dialog) = state.as_ref() else { return };
            let processed = dialog
                .batch
                .as_ref()
                .map_or(dialog.processed, |batch| batch.next);
            let (_, done, total) = dialog
                .batch
                .as_ref()
                .map_or((0, 0, 0), |batch| batch.progress);
            let fractions = [
                processed as f64 / dialog.rows.len().max(1) as f64,
                f64::from(done.min(total)) / f64::from(total.max(1)),
            ];
            for (bar, fraction) in progress_tracks(window).into_iter().zip(fractions) {
                let track = if colors.panel == colors.surface {
                    colors.border
                } else {
                    colors.panel
                };
                chrome::rounded(dc, bar, track, 3);
                let right = bar[0] + (f64::from(bar[2] - bar[0]) * fraction).round() as i32;
                if right > bar[0] {
                    chrome::rounded(dc, [bar[0], bar[1], right, bar[3]], colors.accent, 3);
                }
            }
        });
        EndPaint(window, &paint);
    }
}

fn number(window: H, id: usize) -> Option<u32> {
    let mut text = [0; 16];
    let len = unsafe { GetWindowTextW(control(window, id), text.as_mut_ptr(), 16) };
    String::from_utf16_lossy(&text[..len as usize])
        .trim()
        .parse()
        .ok()
}

fn start(dialog: &mut Dialog) {
    if dialog.batch.is_some() || dialog.completed || dialog.rows.is_empty() {
        return;
    }
    if !dialog.directory.as_ref().is_some_and(|path| path.is_dir()) {
        set(
            dialog.window,
            INDIVIDUAL,
            &label(
                dialog.english,
                "Selecciona una carpeta destino válida.",
                "Choose a valid output folder.",
            ),
        );
        return;
    }
    let profile = message(dialog.window, PROFILE, 0x147, 0, 0) as usize;
    let format = dialog.export.then_some(if profile == 1 {
        ImageFormat::Jpeg
    } else {
        ImageFormat::Png
    });
    let typed = || {
        let dpi = number(dialog.window, DPI)?;
        let quality = if format == Some(ImageFormat::Png) {
            80
        } else {
            number(dialog.window, QUALITY)?
        };
        ((72..=600).contains(&dpi) && (40..=95).contains(&quality)).then_some((dpi, quality as u8))
    };
    let options = if dialog.export {
        typed()
    } else {
        PRESETS.get(profile).copied().or_else(typed)
    };
    let Some((dpi, quality)) = options else {
        set(dialog.window, INDIVIDUAL, "DPI 72–600 · JPEG 40–95");
        return;
    };
    dialog.batch = Some(Batch {
        next: 0,
        submitted: None,
        format,
        dpi,
        quality,
        cancel: Cancellation::default(),
        cancelled: false,
        progress: (0, 0, 0),
    });
    dialog.refresh();
    dialog.queue_update();
}

pub unsafe extern "system" fn handle(window: H, msg: u32, w: usize, l: H) -> H {
    if msg == 0x0f {
        paint_progress(window);
        return 0;
    }
    if let Some(result) = crate::paint_dialog_control(window, msg, w, l) {
        return result;
    }
    match msg {
        0x14 => 1,
        0x233 => {
            let files = crate::take_dropped(w as H);
            DIALOG.with_borrow_mut(|state| {
                if let Some(dialog) = state {
                    dialog.add(files)
                }
            });
            0
        }
        UPDATE => {
            DIALOG.with_borrow_mut(|state| {
                if let Some(dialog) = state {
                    dialog.update_posted = false;
                    let Some(batch) = &dialog.batch else { return };
                    let completed = batch.next;
                    let advance = batch.submitted != Some(completed);
                    if advance {
                        // Refresh one completed row. The list is not rebuilt during progress.
                        if completed != 0 {
                            let index = completed - 1;
                            let row = &dialog.rows[index];
                            let text = row.display();
                            message(window, FILES, 0x182, index, 0);
                            message(window, FILES, 0x181, index, text.as_ptr() as H);
                        }
                        message(
                            window,
                            FILES,
                            0x186,
                            completed.min(dialog.rows.len() - 1),
                            0,
                        );
                        dialog.batch.as_mut().unwrap().submitted = Some(completed);
                        dialog.next();
                    } else {
                        dialog.show_progress();
                    }
                }
            });
            for track in progress_tracks(window) {
                unsafe { InvalidateRect(window, &track, 0) };
            }
            0
        }
        0x10 => {
            let running = DIALOG.with_borrow_mut(|state| {
                if let Some(batch) = state.as_mut().and_then(|dialog| dialog.batch.as_mut()) {
                    batch.cancelled = true;
                    batch.cancel.cancel();
                    return true;
                }
                false
            });
            if !running {
                unsafe { DestroyWindow(window) };
            }
            0
        }
        0x111 => {
            let id = w & 0xffff;
            let notification = w >> 16;
            if id == CLOSE {
                unsafe { PostMessageW(window, 0x10, 0, 0) };
            } else if id == ADD && notification == 0 {
                let files = tools::pick_pdfs(window);
                DIALOG.with_borrow_mut(|state| {
                    if let Some(dialog) = state {
                        dialog.add(files)
                    }
                });
            } else if id == DESTINATION && notification == 0 {
                let english = DIALOG.with_borrow(|state| state.as_ref().is_some_and(|d| d.english));
                if let Some(folder) = tools::pick_folder(window, english) {
                    DIALOG.with_borrow_mut(|state| {
                        if let Some(dialog) = state {
                            dialog.directory = Some(folder);
                            dialog.show_folder();
                            dialog.refresh();
                        }
                    });
                }
            } else if matches!((id, notification), (START | REMOVE, 0) | (PROFILE, 1)) {
                DIALOG.with_borrow_mut(|state| {
                    let Some(dialog) = state.as_mut() else { return };
                    match (id, notification) {
                        (START, 0) => start(dialog),
                        (REMOVE, 0) if dialog.batch.is_none() && !dialog.completed => {
                            let index = message(window, FILES, 0x188, 0, 0);
                            if index >= 0 && (index as usize) < dialog.rows.len() {
                                dialog.rows.remove(index as usize);
                                message(window, FILES, 0x182, index as usize, 0);
                                if !dialog.rows.is_empty() {
                                    message(
                                        window,
                                        FILES,
                                        0x186,
                                        (index as usize).min(dialog.rows.len() - 1),
                                        0,
                                    );
                                }
                                dialog.refresh();
                            }
                        }
                        (PROFILE, 1) => dialog.refresh(),
                        _ => {}
                    }
                });
            }
            0
        }
        _ => unsafe { DefWindowProcW(window, msg, w, l) },
    }
}

pub fn open(
    owner: H,
    english: bool,
    export: bool,
    watermark: Option<crate::watermark_dialog::Settings>,
) {
    let marks = watermark.is_some();
    let l = |es, en| label(english, es, en);
    let window = tools::open_dialog_window(
        "RSPDFBatchCompress",
        &if marks {
            l("Marcas de agua por lotes", "Batch watermarks")
        } else if export {
            l("Exportar imágenes por lotes", "Batch image export")
        } else {
            l("Compresión por lotes", "Batch compression")
        },
        owner,
        750,
        451,
    );
    if window == 0 {
        return;
    }
    DIALOG.with_borrow_mut(|state| {
        *state = Some(Dialog {
            window,
            english,
            export,
            watermark: watermark.map(std::sync::Arc::new),
            rows: Vec::new(),
            directory: None,
            batch: None,
            update_posted: false,
            completed: false,
            processed: 0,
        })
    });
    // SAFETY: all controls and the nested loop belong to the GUI thread.
    unsafe {
        EnableWindow(owner, 0);
        crate::DragAcceptFiles(window, 1);
        let add = |class, text: &str, style, x, y, width, height, id| {
            tools::control(window, class, text, style, x, y, width, height, id)
        };
        add(
            "BUTTON",
            &l("&Añadir PDF…", "&Add PDFs…"),
            TAB,
            20,
            17,
            136,
            32,
            ADD,
        );
        add(
            "BUTTON",
            &l("&Quitar selección", "&Remove selected"),
            TAB,
            168,
            17,
            150,
            32,
            REMOVE,
        );
        add(
            "STATIC",
            &l("&Documentos PDF", "PDF &documents"),
            0,
            20,
            53,
            690,
            20,
            23,
        );
        add(
            "LISTBOX",
            "",
            TAB | 0xA00000 | 0x101,
            20,
            74,
            690,
            134,
            FILES,
        );
        message(window, FILES, 0x194, 2000, 0);
        add(
            "STATIC",
            &if export {
                l("Formato", "Format")
            } else {
                l("Perfil", "Profile")
            },
            0,
            20,
            221,
            200,
            20,
            20,
        );
        add(
            "COMBOBOX",
            "",
            TAB | 3 | 0x200000,
            20,
            244,
            241,
            172,
            PROFILE,
        );
        for index in 0..if export { 2 } else { 4 } {
            let text = wide(if export {
                ["PNG", "JPEG"][index]
            } else {
                profile_name(english, index)
            });
            message(window, PROFILE, 0x143, 0, text.as_ptr() as H);
        }
        message(window, PROFILE, 0x14e, 0, 0);
        add("STATIC", "DPI (72–600)", 0, 277, 221, 125, 20, 21);
        add("EDIT", "150", TAB | 0x800080, 277, 244, 112, 26, DPI);
        add("STATIC", "JPEG (40–95)", 0, 403, 221, 125, 20, 22);
        add("EDIT", "80", TAB | 0x800080, 403, 244, 112, 26, QUALITY);
        add(
            "BUTTON",
            &l("Carpeta &destino…", "Output &folder…"),
            TAB,
            20,
            284,
            160,
            32,
            DESTINATION,
        );
        add("EDIT", "", TAB | 0x800880, 192, 286, 518, 27, FOLDER);
        add("STATIC", "", 0, 20, 328, 690, 21, OVERALL);
        add("STATIC", "", 0, 20, 356, 690, 22, INDIVIDUAL);
        add(
            "BUTTON",
            &if marks {
                l("Aplicar", "Apply")
            } else if export {
                l("Exportar", "Export")
            } else {
                l("Comprimir", "Compress")
            },
            TAB,
            432,
            391,
            135,
            34,
            START,
        );
        add(
            "BUTTON",
            &l("Cerrar", "Close"),
            TAB,
            578,
            391,
            132,
            34,
            CLOSE,
        );
        if marks {
            for id in [PROFILE, DPI, QUALITY, 20, 21, 22] {
                ShowWindow(control(window, id), 0);
            }
        }
        name_controls(&[
            (
                control(window, FILES),
                &l("Documentos PDF", "PDF documents"),
            ),
            (
                control(window, PROFILE),
                &if export {
                    l("Formato", "Format")
                } else {
                    l("Perfil", "Profile")
                },
            ),
            (control(window, DPI), "DPI"),
            (control(window, QUALITY), &l("Calidad JPEG", "JPEG quality")),
            (
                control(window, FOLDER),
                &l("Carpeta destino", "Output folder"),
            ),
        ]);
        DIALOG.with_borrow(|state| state.as_ref().unwrap().refresh());
        SetFocus(control(window, ADD));
        let mut msg = Msg::default();
        while IsWindow(window) != 0 {
            let result = GetMessageW(&mut msg, 0, 0, 0);
            if result <= 0 {
                if result == 0 {
                    PostQuitMessage(msg.w as i32);
                }
                DestroyWindow(window);
                break;
            }
            if msg.id == 0x100
                && msg.w == 27
                && (msg.window == window || IsChild(window, msg.window) != 0)
            {
                PostMessageW(window, 0x10, 0, 0);
            } else if IsDialogMessageW(window, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
    }
    DIALOG.with_borrow_mut(|state| {
        if let Some(batch) = state.take().and_then(|dialog| dialog.batch) {
            batch.cancel.cancel();
        }
    });
}
