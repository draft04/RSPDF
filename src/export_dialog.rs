use crate::tabs::Ticket;
use crate::{APP, PALETTE, chrome, design::metrics::pixels, tools, wide, win::*};
use crate::{GetDlgItem, GetWindowTextLengthW, IsWindow};
use rspdf::encode::ImageFormat;
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};

const TAB: u32 = 0x10000;
const EDIT: u32 = TAB | 0x80;
const PRIMARY: usize = 1;
const SECONDARY: usize = 2;
const FORMAT_PNG: usize = 10;
const FORMAT_JPEG: usize = 11;
const DPI_PRESET: usize = 20;
const DPI_CUSTOM: usize = 25;
const DPI_EDIT: usize = 30;
const QUALITY: usize = 31;
const PAGE_MODE: usize = 40;
const PAGE_FIRST: usize = 41;
const PAGE_LAST: usize = 42;
const PAGE_LIST: usize = 43;
const FOLDER: usize = 50;
const BASE: usize = 51;
const COLLIDE: usize = 52;
const PAGE_OPTION: usize = 120;
const WIDTH: i32 = 880;
const HEIGHT: i32 = 660;
const PRESETS: [u32; 5] = [72, 96, 150, 300, 600];

fn label(en: bool, es: &'static str, english: &'static str) -> &'static str {
    if en { english } else { es }
}

fn page_options(en: bool) -> [&'static str; 5] {
    if en {
        [
            "All pages",
            "Current page",
            "One specific page",
            "From / To",
            "Specific pages",
        ]
    } else {
        [
            "Todas las páginas",
            "Página actual",
            "Una página específica",
            "Desde / Hasta",
            "Páginas específicas",
        ]
    }
}

fn dpi_of(window: H) -> i32 {
    // SAFETY: live window handle.
    unsafe { GetDpiForWindow(window).max(96) as i32 }
}

fn field(window: H, id: usize) -> String {
    // SAFETY: bounded local buffer for a live child control.
    unsafe {
        let edit = GetDlgItem(window, id as i32);
        let length = GetWindowTextLengthW(edit).clamp(0, 4096) as usize;
        let mut buf = vec![0u16; length + 1];
        let count = GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..count.max(0) as usize])
    }
}

fn set_text(window: H, id: usize, text: &str) {
    // SAFETY: static child receives a synchronous terminated string.
    unsafe {
        SetWindowTextW(GetDlgItem(window, id as i32), wide(text).as_ptr());
    }
}

fn enable(window: H, id: usize, enabled: bool) {
    // SAFETY: live child control of this dialog.
    unsafe {
        EnableWindow(GetDlgItem(window, id as i32), i32::from(enabled));
    }
}

fn choice(window: H, id: usize) -> usize {
    // SAFETY: GWLP_USERDATA stores the selected index on these buttons.
    unsafe { GetWindowLongPtrW(GetDlgItem(window, id as i32), -21).max(0) as usize }
}

fn set_choice(window: H, id: usize, value: usize) {
    // SAFETY: live child control owns this scalar.
    unsafe {
        SetWindowLongPtrW(GetDlgItem(window, id as i32), -21, value as H);
    }
}

fn edit(window: H, text: &str, rect: [i32; 4], id: usize) -> H {
    let [x, y, w, h] = rect;
    // SAFETY: dialog owns its child controls.
    unsafe { tools::control(window, "EDIT", text, EDIT, x, y, w, h, id) }
}

fn button(window: H, text: &str, rect: [i32; 4], id: usize) -> H {
    let [x, y, w, h] = rect;
    // SAFETY: dialog owns its child controls.
    unsafe { tools::control(window, "BUTTON", text, TAB, x, y, w, h, id) }
}

fn parse_list(value: &str, total: u32) -> Option<Vec<u32>> {
    if total == 0 || total > 10_000 {
        return None;
    }
    let page = |text: &str| -> Option<u32> {
        let one = text.trim().parse::<u32>().ok()?;
        (1..=total).contains(&one).then_some(one - 1)
    };
    let mut pages = Vec::new();
    for token in value.split(',') {
        let token = token.trim();
        if token.is_empty() {
            return None;
        }
        if let Some((start, end)) = token.split_once('-') {
            let start = page(start)?;
            let end = page(end)?;
            if end < start || end - start >= 10_000 {
                return None;
            }
            pages.extend(start..=end);
        } else {
            pages.push(page(token)?);
        }
        if pages.len() > 10_000 {
            return None;
        }
    }
    pages.sort_unstable();
    pages.dedup();
    (!pages.is_empty()).then_some(pages)
}

struct PagePicker {
    total: u32,
    current: u32,
}

impl PagePicker {
    fn pages(&self, window: H) -> Option<Vec<u32>> {
        let page = |value: &str| {
            let one = value.trim().parse::<u32>().ok()?;
            (1..=self.total).contains(&one).then(|| one - 1)
        };
        let mut pages = match choice(window, PAGE_MODE) {
            0 if self.total <= 10_000 => (0..self.total).collect(),
            1 if self.current < self.total => vec![self.current],
            2 => vec![page(&field(window, PAGE_FIRST))?],
            3 => {
                let start = page(&field(window, PAGE_FIRST))?;
                let end = page(&field(window, PAGE_LAST))?;
                if end < start || end - start >= 10_000 {
                    return None;
                }
                (start..=end).collect()
            }
            4 => parse_list(&field(window, PAGE_LIST), self.total)?,
            _ => return None,
        };
        pages.sort_unstable();
        pages.dedup();
        (!pages.is_empty()).then_some(pages)
    }

    fn visibility(&self, window: H, _en: bool) {
        let mode = choice(window, PAGE_MODE);
        for (id, show) in [
            (PAGE_FIRST, matches!(mode, 2 | 3)),
            (PAGE_LAST, mode == 3),
            (PAGE_LIST, mode == 4),
        ] {
            // SAFETY: live child control of this dialog.
            unsafe {
                ShowWindow(GetDlgItem(window, id as i32), if show { 5 } else { 0 });
            }
        }
    }
}

fn set_page_mode(window: H, index: usize, en: bool, current: u32, total: u32) {
    let index = index.min(4);
    set_choice(window, PAGE_MODE, index);
    set_text(window, PAGE_MODE, page_options(en)[index]);
    if index == 2 {
        set_text(
            window,
            PAGE_FIRST,
            &(current + 1).min(total.max(1)).to_string(),
        );
    } else if index == 3 {
        set_text(window, PAGE_FIRST, "1");
        set_text(window, PAGE_LAST, &total.to_string());
    } else if index == 4 {
        set_text(window, PAGE_LIST, "1,3");
    }
    let mode = index;
    for (id, show) in [
        (PAGE_FIRST, matches!(mode, 2 | 3)),
        (PAGE_LAST, mode == 3),
        (PAGE_LIST, mode == 4),
    ] {
        // SAFETY: live child control of this dialog.
        unsafe {
            ShowWindow(GetDlgItem(window, id as i32), if show { 5 } else { 0 });
        }
    }
}

struct Dialog {
    english: bool,
    dpi: i32,
    picker: PagePicker,
    page: [f64; 2],
    page_thumbnail: Option<chrome::PreviewBitmap>,
    paint_buffer: Option<PaintBuffer>,
    format: ImageFormat,
    dpi_preset: usize,
    dpi_value: u32,
    quality: u8,
    folder: PathBuf,
    base: String,
    overwrite: bool,
    syncing: bool,
    running: bool,
    cancelling: bool,
    started_ticket: Option<Ticket>,
    progress: (u32, u32),
    outcome: Option<Outcome>,
    anim: u32,
}

enum Outcome {
    Done(PathBuf, usize),
    Cancelled,
    Failed(String),
}

thread_local! {
    static DIALOG: RefCell<Option<Dialog>> = const { RefCell::new(None) };
    static RESULT: RefCell<Option<Result<PathBuf, String>>> = const { RefCell::new(None) };
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
}

pub fn active_export() -> bool {
    ACTIVE.with(Cell::get)
}

pub fn report_result(result: Result<PathBuf, String>) {
    if active_export() {
        RESULT.with(|slot| *slot.borrow_mut() = Some(result));
    }
}

fn targets(folder: &Path, base: &str, pages: &[u32], format: ImageFormat) -> Vec<PathBuf> {
    let base_path = folder.join(base);
    if pages.len() == 1 {
        let matches = base_path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
            .is_some_and(|ext| match format {
                ImageFormat::Png => ext == "png",
                ImageFormat::Jpeg => ext == "jpg" || ext == "jpeg",
            });
        let mut path = base_path;
        if !matches {
            let mut name = path.as_os_str().to_os_string();
            name.push(".");
            name.push(format.extension());
            path = PathBuf::from(name);
        }
        vec![path]
    } else {
        let stem = Path::new(base)
            .file_stem()
            .map_or_else(|| "page".into(), |stem| stem.to_string_lossy().into_owned());
        pages
            .iter()
            .map(|page| folder.join(format!("{stem}-{:03}.{}", page + 1, format.extension())))
            .collect()
    }
}

fn valid_base(base: &str) -> bool {
    let trimmed = base.trim();
    !trimmed.is_empty()
        && trimmed != "."
        && trimmed != ".."
        && trimmed.chars().count() <= 200
        && !trimmed.chars().any(|c| {
            matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()
        })
}

fn clear_outcome(window: H) {
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut()
            && !dialog.running
        {
            dialog.outcome = None;
        }
    });
    sync_controls(window);
    // SAFETY: repaint after settings change.
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn sync_controls(window: H) {
    let dpi_text = DIALOG.with_borrow(|state| {
        let Some(dialog) = state else {
            return None;
        };
        let idle = !dialog.running && !dialog.cancelling;
        for id in [FORMAT_PNG, FORMAT_JPEG] {
            enable(window, id, idle);
        }
        for index in 0..=5 {
            enable(window, DPI_PRESET + index, idle);
        }
        enable(window, DPI_EDIT, idle && dialog.dpi_preset == 5);
        enable(
            window,
            QUALITY,
            idle && matches!(dialog.format, ImageFormat::Jpeg),
        );
        enable(window, PAGE_MODE, idle);
        enable(window, PAGE_FIRST, idle);
        enable(window, PAGE_LAST, idle);
        enable(window, PAGE_LIST, idle);
        enable(window, FOLDER, idle);
        enable(window, BASE, idle);
        enable(window, COLLIDE, idle);
        let (primary, secondary) = match (&dialog.outcome, dialog.running, dialog.cancelling) {
            (_, true, true) => (
                label(dialog.english, "Exportando…", "Exporting…"),
                label(dialog.english, "Cancelando…", "Cancelling…"),
            ),
            (_, true, false) => (
                label(dialog.english, "Exportando…", "Exporting…"),
                label(dialog.english, "Cancelar", "Cancel"),
            ),
            (Some(Outcome::Done(_, _)), false, _) => (
                label(dialog.english, "Exportar de nuevo", "Export again"),
                label(dialog.english, "Cerrar", "Close"),
            ),
            _ => (
                label(dialog.english, "Exportar", "Export"),
                label(dialog.english, "Cerrar", "Close"),
            ),
        };
        set_text(window, PRIMARY, primary);
        set_text(window, SECONDARY, secondary);
        enable(window, PRIMARY, !dialog.running && !dialog.cancelling);
        enable(window, SECONDARY, !dialog.cancelling);
        dialog.picker.visibility(window, dialog.english);
        (dialog.dpi_preset == 5).then(|| dialog.dpi_value.to_string())
    });
    if let Some(text) = dpi_text {
        let already =
            DIALOG.with_borrow(|state| state.as_ref().is_some_and(|dialog| dialog.syncing));
        if !already {
            DIALOG.with_borrow_mut(|state| {
                if let Some(dialog) = state.as_mut() {
                    dialog.syncing = true;
                }
            });
            set_text(window, DPI_EDIT, &text);
            DIALOG.with_borrow_mut(|state| {
                if let Some(dialog) = state.as_mut() {
                    dialog.syncing = false;
                }
            });
        }
    }
}

fn choose_format(window: H, format: ImageFormat) {
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut()
            && !dialog.running
        {
            dialog.format = format;
            dialog.outcome = None;
        }
    });
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            enable(
                window,
                QUALITY,
                !dialog.running && matches!(dialog.format, ImageFormat::Jpeg),
            );
        }
    });
    sync_controls(window);
    // SAFETY: repaint format selection.
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn choose_dpi(window: H, index: usize) {
    let text = DIALOG.with_borrow_mut(|state| {
        let dialog = state.as_mut()?;
        if dialog.running || dialog.cancelling {
            return None;
        }
        dialog.dpi_preset = index.min(5);
        let value = PRESETS.get(dialog.dpi_preset).copied();
        if let Some(value) = value {
            dialog.dpi_value = value;
        }
        dialog.outcome = None;
        if index < 5 {
            value.map(|value| value.to_string())
        } else {
            None
        }
    });
    if let Some(text) = text {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.syncing = true;
            }
        });
        set_text(window, DPI_EDIT, &text);
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.syncing = false;
            }
        });
    }
    sync_controls(window);
    // SAFETY: repaint DPI selection and preview dimensions.
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn choose_folder(window: H) {
    let english = DIALOG.with_borrow(|state| state.as_ref().map(|d| d.english).unwrap_or(false));
    let idle = DIALOG.with_borrow(|state| {
        state
            .as_ref()
            .is_some_and(|dialog| !dialog.running && !dialog.cancelling)
    });
    if !idle {
        return;
    }
    if let Some(folder) = tools::pick_folder(window, english)
        && folder.is_dir()
    {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.folder = folder;
                dialog.outcome = None;
            }
        });
        sync_controls(window);
        // SAFETY: repaint destination path.
        unsafe {
            InvalidateRect(window, null(), 0);
        }
    }
}

fn clear_result() {
    RESULT.with(|slot| *slot.borrow_mut() = None);
}

fn cancel_job() {
    let ticket =
        DIALOG.with_borrow(|state| state.as_ref().and_then(|dialog| dialog.started_ticket));
    let Some(ticket) = ticket else {
        return;
    };
    APP.with_borrow_mut(|app| {
        if app.export_ticket == Some(ticket)
            && let Some(cancel) = app.export_cancel.as_ref()
        {
            cancel.cancel();
        }
    });
}

fn start_export(window: H) {
    let plan = DIALOG.with_borrow_mut(|state| {
        let Some(dialog) = state.as_mut() else {
            return Err(label(
                false,
                "No se pudo iniciar la exportación.",
                "Could not start the export.",
            )
            .to_owned());
        };
        if dialog.running || dialog.cancelling {
            return Err(String::new());
        }
        let base = field(window, BASE);
        let base = base.trim().to_string();
        if !valid_base(&base) {
            return Err(label(
                dialog.english,
                "El nombre base no es válido. No uses rutas ni caracteres reservados.",
                "The base name is not valid. Do not use paths or reserved characters.",
            )
            .to_owned());
        }
        let Some(pages) = dialog.picker.pages(window) else {
            return Err(label(
                dialog.english,
                "Selecciona una página o rango válido.",
                "Select a valid page or range.",
            )
            .to_owned());
        };
        if dialog.dpi_preset == 5 {
            let Ok(value) = field(window, DPI_EDIT).trim().parse::<u32>() else {
                return Err(label(
                    dialog.english,
                    "DPI personalizado: 72 a 600.",
                    "Custom DPI: 72 to 600.",
                )
                .to_owned());
            };
            if !(72..=600).contains(&value) {
                return Err(label(
                    dialog.english,
                    "DPI personalizado: 72 a 600.",
                    "Custom DPI: 72 to 600.",
                )
                .to_owned());
            }
            dialog.dpi_value = value;
        }
        if matches!(dialog.format, ImageFormat::Jpeg) {
            let Ok(value) = field(window, QUALITY).trim().parse::<u8>() else {
                return Err(label(
                    dialog.english,
                    "Calidad JPEG: 40 a 100.",
                    "JPEG quality: 40 to 100.",
                )
                .to_owned());
            };
            if !(40..=100).contains(&value) {
                return Err(label(
                    dialog.english,
                    "Calidad JPEG: 40 a 100.",
                    "JPEG quality: 40 to 100.",
                )
                .to_owned());
            }
            dialog.quality = value;
        }
        if !dialog.folder.is_dir() {
            return Err(label(
                dialog.english,
                "La carpeta de destino no existe.",
                "The destination folder does not exist.",
            )
            .to_owned());
        }
        let planned = targets(&dialog.folder, &base, &pages, dialog.format);
        let collisions: Vec<String> = planned
            .iter()
            .filter(|path| path.exists())
            .filter_map(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .collect();
        if !collisions.is_empty() && !dialog.overwrite {
            let shown = collisions
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            let more = collisions.len().saturating_sub(3);
            return Err(if dialog.english {
                format!(
                    "Existing files: {shown}{}. Choose another folder or enable replacing existing files.",
                    if more > 0 { format!(" (+{more})") } else { String::new() }
                )
            } else {
                format!(
                    "Ya existen archivos: {shown}{}. Elige otra carpeta o activa reemplazar archivos existentes.",
                    if more > 0 { format!(" (+{more})") } else { String::new() }
                )
            });
        }
        dialog.base = base.clone();
        Ok((
            dialog.folder.join(&base),
            pages,
            dialog.format,
            dialog.dpi_value,
            dialog.quality,
            dialog.overwrite,
        ))
    });
    let (output, pages, format, dpi, quality, overwrite) = match plan {
        Ok(plan) => plan,
        Err(message) if message.is_empty() => return,
        Err(message) => {
            DIALOG.with_borrow_mut(|state| {
                if let Some(dialog) = state.as_mut() {
                    dialog.outcome = Some(Outcome::Failed(message));
                }
            });
            sync_controls(window);
            // SAFETY: repaint error status.
            unsafe {
                InvalidateRect(window, null(), 0);
            }
            return;
        }
    };
    let total = pages.len() as u32;
    clear_result();
    let result = APP.with_borrow_mut(|app| {
        app.start_unified_image_export(output, pages, format, dpi, quality, overwrite)
    });
    match result {
        Ok(ticket) => {
            DIALOG.with_borrow_mut(|state| {
                if let Some(dialog) = state.as_mut() {
                    dialog.running = true;
                    dialog.cancelling = false;
                    dialog.started_ticket = Some(ticket);
                    dialog.progress = (0, total);
                    dialog.outcome = None;
                    dialog.anim = 0;
                }
            });
            sync_controls(window);
            // SAFETY: start cooperative polling of the worker result.
            unsafe {
                InvalidateRect(window, null(), 0);
                SetTimer(window, 1, 80, 0);
            }
        }
        Err(message) => {
            DIALOG.with_borrow_mut(|state| {
                if let Some(dialog) = state.as_mut() {
                    dialog.outcome = Some(Outcome::Failed(message));
                }
            });
            sync_controls(window);
            // SAFETY: repaint error status.
            unsafe {
                InvalidateRect(window, null(), 0);
            }
        }
    }
}

fn poll(window: H) {
    APP.with_borrow_mut(|app| app.receive());
    let progress = APP.with_borrow(|app| app.export_progress);
    let result = RESULT.with(|slot| slot.borrow_mut().take());
    let finished = DIALOG.with_borrow_mut(|state| {
        let Some(dialog) = state.as_mut() else {
            return false;
        };
        if !dialog.running {
            return false;
        }
        if let Some(value) = progress {
            dialog.progress = value;
        }
        if let Some(value) = result {
            dialog.running = false;
            let cancelled = dialog.cancelling;
            dialog.cancelling = false;
            dialog.outcome = Some(match value {
                Ok(path) => {
                    let count = if path.is_dir() {
                        dialog.progress.1 as usize
                    } else {
                        1
                    };
                    Outcome::Done(path, count)
                }
                Err(_) if cancelled => Outcome::Cancelled,
                Err(message) if message == "__rspdf_cancelled__" => Outcome::Cancelled,
                Err(message) => Outcome::Failed(message),
            });
            return true;
        }
        dialog.anim = dialog.anim.wrapping_add(1);
        false
    });
    if finished {
        // SAFETY: one-shot timer no longer needed after a result.
        unsafe {
            KillTimer(window, 1);
        }
        sync_controls(window);
    }
    // SAFETY: repaint progress or finished status.
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn request_close(window: H) {
    let (running, cancelling) = DIALOG.with_borrow(|state| {
        state
            .as_ref()
            .map_or((false, false), |dialog| (dialog.running, dialog.cancelling))
    });
    if running {
        if !cancelling {
            cancel_job();
            DIALOG.with_borrow_mut(|state| {
                if let Some(dialog) = state.as_mut() {
                    dialog.cancelling = true;
                }
            });
            sync_controls(window);
            // SAFETY: show cancelling state while the current page ends.
            unsafe {
                InvalidateRect(window, null(), 0);
            }
        }
        return;
    }
    // SAFETY: dialog no longer owns a running job.
    unsafe {
        DestroyWindow(window);
    }
}

fn paint_button(item: &DrawItem, dialog: &Dialog) {
    let colors = PALETTE.get();
    let px = |v| pixels(v, dpi_of(item.window));
    let id = item.control as usize;
    let text = {
        let mut buf = [0u16; 200];
        // SAFETY: bounded buffer for the live button label.
        let len = unsafe { GetWindowTextW(item.window, buf.as_mut_ptr(), buf.len() as i32) };
        String::from_utf16_lossy(&buf[..len.max(0) as usize])
    };
    if id == FORMAT_PNG || id == FORMAT_JPEG {
        let selected = matches!(
            (id, dialog.format),
            (FORMAT_PNG, ImageFormat::Png) | (FORMAT_JPEG, ImageFormat::Jpeg)
        );
        crate::draw_dialog_button(item, &text, selected, colors);
        return;
    }
    if (DPI_PRESET..=DPI_CUSTOM).contains(&id) {
        let selected = dialog.dpi_preset == id - DPI_PRESET;
        let active = !dialog.running && !dialog.cancelling;
        let bg = if selected || (active && item.state & 1 != 0) {
            colors.selection
        } else {
            colors.panel
        };
        chrome::fill(item.dc, item.rect, colors.surface);
        chrome::rounded(item.dc, item.rect, bg, px(10));
        let ink = if selected {
            colors.selection_text
        } else if !active {
            colors.secondary_text
        } else {
            colors.text
        };
        chrome::label(
            item.dc,
            [item.rect[0], item.rect[1], item.rect[2], item.rect[3]],
            &text,
            ink,
            0x25,
        );
        return;
    }
    if id == COLLIDE {
        crate::draw_dialog_button(item, &text, dialog.overwrite, colors);
        return;
    }
    if id == PAGE_MODE {
        crate::draw_dialog_button(item, "", false, colors);
        chrome::label(
            item.dc,
            [
                item.rect[0] + px(11),
                item.rect[1],
                item.rect[2] - px(24),
                item.rect[3],
            ],
            &text,
            colors.text,
            0x8024,
        );
        chrome::label(
            item.dc,
            [
                item.rect[2] - px(22),
                item.rect[1],
                item.rect[2],
                item.rect[3],
            ],
            "⌄",
            colors.secondary_text,
            0x25,
        );
        return;
    }
    let idle = id == PRIMARY && !dialog.running && !dialog.cancelling;
    crate::draw_dialog_button(item, &text, idle, colors);
    if item.state & 0x10 != 0 {
        // SAFETY: draws focus within the owner-draw rectangle.
        unsafe {
            DrawFocusRect(
                item.dc,
                &[
                    item.rect[0] + 2,
                    item.rect[1] + 2,
                    item.rect[2] - 2,
                    item.rect[3] - 2,
                ],
            );
        }
    }
}

fn paint(window: H, dc: H, dialog: &Dialog) {
    let dpi = dpi_of(window);
    let px = |v| pixels(v, dpi);
    let colors = PALETTE.get();
    let text_color = colors.text;
    let muted = colors.secondary_text;
    chrome::fill(dc, [0, 0, px(WIDTH), px(HEIGHT)], colors.surface);
    chrome::label(
        dc,
        [px(20), px(16), px(440), px(38)],
        label(dialog.english, "Exportar como imágenes", "Export as images"),
        text_color,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(42), px(440), px(62)],
        label(
            dialog.english,
            "PNG sin pérdida o JPEG con calidad ajustable.",
            "Lossless PNG or JPEG with adjustable quality.",
        ),
        muted,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(74), px(200), px(94)],
        label(dialog.english, "Formato", "Format"),
        text_color,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(134), px(440), px(154)],
        label(dialog.english, "Resolución", "Resolution"),
        text_color,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(196), px(210), px(216)],
        label(
            dialog.english,
            "DPI personalizado (72–600)",
            "Custom DPI (72–600)",
        ),
        text_color,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(224), px(210), px(244)],
        label(
            dialog.english,
            "Calidad JPEG (40–100)",
            "JPEG quality (40–100)",
        ),
        text_color,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(256), px(440), px(276)],
        label(dialog.english, "Páginas", "Pages"),
        text_color,
        0x24,
    );
    let mode = choice(window, PAGE_MODE);
    if mode == 2 {
        chrome::label(
            dc,
            [px(20), px(316), px(200), px(336)],
            label(dialog.english, "Página (ej. 01)", "Page (e.g. 01)"),
            muted,
            0x24,
        );
    } else if mode == 3 {
        chrome::label(
            dc,
            [px(20), px(316), px(140), px(336)],
            label(dialog.english, "Desde", "From"),
            muted,
            0x24,
        );
        chrome::label(
            dc,
            [px(158), px(316), px(140), px(336)],
            label(dialog.english, "Hasta", "To"),
            muted,
            0x24,
        );
    } else if mode == 4 {
        chrome::label(
            dc,
            [px(20), px(316), px(440), px(336)],
            label(
                dialog.english,
                "Páginas (ej. 1,3,5-7; ceros permitidos)",
                "Pages (e.g. 1,3,5-7; leading zeros allowed)",
            ),
            muted,
            0x24,
        );
    }
    chrome::label(
        dc,
        [px(20), px(366), px(300), px(386)],
        label(dialog.english, "Carpeta de destino", "Destination folder"),
        text_color,
        0x24,
    );
    let folder_text = dialog.folder.to_string_lossy().into_owned();
    chrome::label(
        dc,
        [px(20), px(386), px(302), px(408)],
        &folder_text,
        muted,
        0x8024,
    );
    chrome::label(
        dc,
        [px(20), px(412), px(130), px(432)],
        label(dialog.english, "Nombre base", "Base name"),
        text_color,
        0x24,
    );
    let selected_count = dialog
        .picker
        .pages(window)
        .map(|pages| pages.len())
        .unwrap_or(0);
    let extension = dialog.format.extension();
    let example = if selected_count > 1 {
        format!("→ documento-001.{extension}")
    } else {
        format!("→ documento.{extension}")
    };
    chrome::label(
        dc,
        [px(246), px(438), px(440), px(460)],
        &example,
        muted,
        0x8024,
    );
    // Preview card.
    let card = [px(458), px(16), px(860), px(590)];
    chrome::rounded(dc, card, colors.panel, px(18));
    chrome::label(
        dc,
        [px(472), px(26), px(846), px(48)],
        label(dialog.english, "Vista previa", "Preview"),
        text_color,
        0x24,
    );
    let [pw, ph] = dialog.page;
    let factor = (f64::from(px(316)) / pw.max(1.0)).min(f64::from(px(410)) / ph.max(1.0));
    let width = (pw * factor).round() as i32;
    let height = (ph * factor).round() as i32;
    let x = (card[0] + card[2] - width) / 2;
    let y = card[1] + px(48) + (px(440) - height) / 2;
    let sheet = [x, y, x + width, y + height];
    chrome::fill(
        dc,
        [x - 1, y - 1, x + width + 1, y + height + 1],
        colors.border,
    );
    chrome::fill(dc, sheet, 0x00FF_FFFF);
    if let Some(thumbnail) = &dialog.page_thumbnail {
        thumbnail.paint(dc, sheet, 255, false);
    } else {
        chrome::label(
            dc,
            sheet,
            label(dialog.english, "Sin vista previa", "No preview"),
            muted,
            0x25,
        );
    }
    let dpi_now = dialog.dpi_value.max(1);
    let est_w = (pw * f64::from(dpi_now) / 72.0).round() as i64;
    let est_h = (ph * f64::from(dpi_now) / 72.0).round() as i64;
    let info = if dialog.english {
        format!(
            "Cached page · {selected_count} page(s) selected · approx. {est_w} × {est_h} px at {dpi_now} DPI"
        )
    } else {
        format!(
            "Página en caché · {selected_count} página(s) seleccionada(s) · aprox. {est_w} × {est_h} px a {dpi_now} DPI"
        )
    };
    chrome::label(
        dc,
        [px(474), px(516), px(846), px(536)],
        &info,
        text_color,
        0x8024,
    );
    let note = label(
        dialog.english,
        "Páginas con otro tamaño, rotación o CropBox pueden dar dimensiones distintas. El PDF original no se modifica.",
        "Pages with another size, rotation, or CropBox can produce different dimensions. The original PDF is not modified.",
    );
    chrome::label(dc, [px(474), px(542), px(846), px(582)], note, muted, 0x10);
    // Progress card.
    let progress_card = [px(20), px(500), px(440), px(590)];
    chrome::rounded(dc, progress_card, colors.panel, px(14));
    let (status, fraction) = match (&dialog.outcome, dialog.running, dialog.cancelling) {
        (Some(Outcome::Done(path, count)), _, _) => {
            let name = path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
            let text = if dialog.english {
                if path.is_dir() {
                    format!("Done: {count} images exported to {name}.")
                } else {
                    format!("Done: image exported as {name}.")
                }
            } else if path.is_dir() {
                format!("Listo: {count} imágenes exportadas en {name}.")
            } else {
                format!("Listo: imagen exportada como {name}.")
            };
            (text, 1.0_f64)
        }
        (Some(Outcome::Cancelled), _, _) => (
            label(
                dialog.english,
                "Export cancelled. Files from this job were removed.",
                "Exportación cancelada. Se eliminaron los archivos de este trabajo.",
            )
            .to_owned(),
            0.0,
        ),
        (Some(Outcome::Failed(message)), _, _) => (
            format!(
                "{}: {message}",
                label(dialog.english, "No se pudo exportar", "Could not export")
            ),
            0.0,
        ),
        (_, true, true) => (
            label(
                dialog.english,
                "Cancelling — waiting for the current page to finish…",
                "Cancelando: se espera a que termine la página actual…",
            )
            .to_owned(),
            if dialog.progress.1 > 0 {
                f64::from(dialog.progress.0) / f64::from(dialog.progress.1)
            } else {
                0.0
            },
        ),
        (_, true, false) => {
            let (done, total) = dialog.progress;
            let text = if done == 0 {
                label(
                    dialog.english,
                    "Preparing image export…",
                    "Preparando la exportación de imágenes…",
                )
                .to_owned()
            } else if dialog.english {
                format!("Exporting page {done} of {total}…")
            } else {
                format!("Exportando página {done} de {total}…")
            };
            (
                text,
                if total > 0 {
                    f64::from(done) / f64::from(total)
                } else {
                    0.0
                },
            )
        }
        _ => (
            label(
                dialog.english,
                "Choose format, resolution, pages, and destination. The original PDF is never modified.",
                "Elige formato, resolución, páginas y destino. El archivo PDF original nunca se modifica.",
            )
            .to_owned(),
            0.0,
        ),
    };
    chrome::label(
        dc,
        [px(34), px(512), px(426), px(554)],
        &status,
        text_color,
        0x10,
    );
    let bar = [px(34), px(564), px(426), px(574)];
    chrome::rounded(dc, bar, colors.surface, px(5));
    let width = bar[2] - bar[0];
    if dialog.running && !dialog.cancelling && fraction <= 0.0 {
        let segment = width / 5;
        let offset = ((dialog.anim as i64 * 18) % i64::from(width + segment)) as i32;
        let left = bar[0] + offset - segment;
        let left = left.max(bar[0]);
        let right = (bar[0] + offset).min(bar[2]);
        if right > left + 2 {
            chrome::rounded(dc, [left, bar[1], right, bar[3]], colors.accent, px(5));
        }
    } else if fraction > 0.0 {
        let right = bar[0] + ((width as f64 * fraction.clamp(0.0, 1.0)).round() as i32);
        if right > bar[0] + 1 {
            chrome::rounded(dc, [bar[0], bar[1], right, bar[3]], colors.accent, px(5));
        }
    }
}

pub unsafe extern "system" fn handle(window: H, message: u32, w: usize, l: H) -> H {
    match message {
        0x14 => 1,
        0x0F => {
            // SAFETY: DC and clip are live for this paint session.
            unsafe {
                let mut ps = [0; 9];
                let mut rect = [0; 4];
                let dc = BeginPaint(window, &mut ps);
                GetClientRect(window, &mut rect);
                let mut dirty = rect;
                GetClipBox(dc, &mut dirty);
                DIALOG.with_borrow_mut(|state| {
                    if let Some(dialog) = state {
                        let mut buffer = dialog.paint_buffer.take();
                        PaintBuffer::resize(&mut buffer, dc, rect[2], rect[3]);
                        let paint_fn = |dc| {
                            paint(window, dc, dialog);
                            true
                        };
                        if buffer
                            .as_ref()
                            .and_then(|buffer| buffer.present(dc, dirty, paint_fn))
                            .is_none()
                        {
                            paint(window, dc, dialog);
                        }
                        dialog.paint_buffer = buffer;
                    } else {
                        chrome::fill(dc, rect, PALETTE.get().surface);
                    }
                });
                EndPaint(window, &ps);
            }
            0
        }
        0x0132..=0x0138 => {
            let colors = PALETTE.get();
            // SAFETY: standard control color message.
            unsafe {
                let color = if matches!(message, 0x0133 | 0x0134) {
                    colors.panel
                } else {
                    colors.surface
                };
                SetBkColor(w as H, color);
                SetDCBrushColor(w as H, color);
                SetTextColor(w as H, colors.text);
                GetStockObject(18)
            }
        }
        0x2B if l != 0 => {
            // SAFETY: owner-draw message owns DRAWITEMSTRUCT.
            let item = unsafe { &*(l as *const DrawItem) };
            DIALOG.with_borrow(|state| {
                if let Some(dialog) = state {
                    paint_button(item, dialog);
                }
            });
            1
        }
        0x111 => {
            let id = w & 0xffff;
            let notification = w >> 16;
            match (id, notification) {
                (PRIMARY, 0) => start_export(window),
                (SECONDARY, 0) => {
                    let running = DIALOG.with_borrow(|state| {
                        state
                            .as_ref()
                            .is_some_and(|dialog| dialog.running || dialog.cancelling)
                    });
                    if running {
                        request_close(window);
                    } else {
                        // SAFETY: dialog no longer owns a running job.
                        unsafe {
                            DestroyWindow(window);
                        }
                    }
                }
                (FORMAT_PNG, 0) => choose_format(window, ImageFormat::Png),
                (FORMAT_JPEG, 0) => choose_format(window, ImageFormat::Jpeg),
                (DPI_PRESET..=DPI_CUSTOM, 0) => choose_dpi(window, id - DPI_PRESET),
                (DPI_EDIT | QUALITY, 0x300) => {
                    let syncing = DIALOG
                        .with_borrow(|state| state.as_ref().is_some_and(|dialog| dialog.syncing));
                    if !syncing
                        && !DIALOG.with_borrow(|state| {
                            state
                                .as_ref()
                                .is_some_and(|dialog| dialog.running || dialog.cancelling)
                        })
                    {
                        if id == DPI_EDIT {
                            if let Ok(value) = field(window, DPI_EDIT).trim().parse::<u32>()
                                && (72..=600).contains(&value)
                            {
                                DIALOG.with_borrow_mut(|state| {
                                    if let Some(dialog) = state.as_mut() {
                                        dialog.dpi_value = value;
                                        dialog.dpi_preset = 5;
                                        dialog.outcome = None;
                                    }
                                });
                            }
                        } else if let Ok(value) = field(window, QUALITY).trim().parse::<u8>()
                            && (40..=100).contains(&value)
                        {
                            DIALOG.with_borrow_mut(|state| {
                                if let Some(dialog) = state.as_mut() {
                                    dialog.quality = value;
                                    dialog.outcome = None;
                                }
                            });
                        }
                        clear_outcome(window);
                    }
                }
                (PAGE_MODE, 0) => {
                    let en = DIALOG
                        .with_borrow(|state| state.as_ref().is_some_and(|dialog| dialog.english));
                    // SAFETY: live child button of this dialog.
                    let button = unsafe { GetDlgItem(window, PAGE_MODE as i32) };
                    let entries: Vec<_> = page_options(en)
                        .into_iter()
                        .enumerate()
                        .map(|(index, name)| {
                            (
                                PAGE_OPTION + index,
                                name,
                                true,
                                choice(window, PAGE_MODE) == index,
                            )
                        })
                        .collect();
                    crate::overflow::show(window, button, &entries);
                }
                (PAGE_OPTION..=124, 0) => {
                    let index = id - PAGE_OPTION;
                    let info = DIALOG.with_borrow_mut(|state| {
                        let dialog = state.as_mut()?;
                        if dialog.running || dialog.cancelling {
                            return None;
                        }
                        dialog.outcome = None;
                        Some((dialog.english, dialog.picker.current, dialog.picker.total))
                    });
                    if let Some((en, current, total)) = info {
                        set_page_mode(window, index, en, current, total);
                        sync_controls(window);
                        // SAFETY: repaint page-mode fields and preview count.
                        unsafe {
                            InvalidateRect(window, null(), 0);
                        }
                    }
                }
                (PAGE_FIRST | PAGE_LAST | PAGE_LIST | BASE, 0x300) => {
                    let syncing = DIALOG
                        .with_borrow(|state| state.as_ref().is_some_and(|dialog| dialog.syncing));
                    if !syncing {
                        clear_outcome(window);
                    }
                }
                (FOLDER, 0) => choose_folder(window),
                (COLLIDE, 0) => {
                    let idle = DIALOG.with_borrow(|state| {
                        state
                            .as_ref()
                            .is_some_and(|dialog| !dialog.running && !dialog.cancelling)
                    });
                    if idle {
                        DIALOG.with_borrow_mut(|state| {
                            if let Some(dialog) = state.as_mut() {
                                dialog.overwrite = !dialog.overwrite;
                                dialog.outcome = None;
                            }
                        });
                        sync_controls(window);
                        // SAFETY: repaint replacement toggle.
                        unsafe {
                            InvalidateRect(window, null(), 0);
                        }
                    }
                }
                _ => {}
            }
            0
        }
        0x113 => {
            if w == 1 {
                poll(window);
            }
            0
        }
        0x02E0 => {
            let next = (w as u16 as i32).max(1);
            let old = DIALOG
                .with_borrow_mut(|state| {
                    state.as_mut().map(|dialog| {
                        let previous = dialog.dpi;
                        dialog.dpi = next;
                        previous
                    })
                })
                .unwrap_or(next)
                .max(1);
            // SAFETY: Windows supplies suggested bounds and children belong to this dialog.
            unsafe {
                let [l, t, r, b] = *(l as *const [i32; 4]);
                SetWindowPos(window, 0, l, t, r - l, b - t, 0x14);
                let scale = |value: i32| {
                    (f64::from(value) * f64::from(next) / f64::from(old)).round() as i32
                };
                let mut child = GetWindow(window, 5);
                while child != 0 {
                    let mut rect = [0; 4];
                    GetWindowRect(child, &mut rect);
                    let mut point = [rect[0], rect[1]];
                    ScreenToClient(window, &mut point);
                    SetWindowPos(
                        child,
                        0,
                        scale(point[0]),
                        scale(point[1]),
                        scale(rect[2] - rect[0]),
                        scale(rect[3] - rect[1]),
                        0x14,
                    );
                    child = GetWindow(child, 2);
                }
                InvalidateRect(window, null(), 0);
            }
            0
        }
        0x100 if w == 27 => {
            request_close(window);
            0
        }
        0x0010 => {
            // SAFETY: timer and running worker job belong to this dialog.
            unsafe {
                KillTimer(window, 1);
                ACTIVE.with(|cell| cell.set(false));
                DIALOG.with_borrow_mut(|state| {
                    if let Some(dialog) = state.take()
                        && dialog.running
                        && let Some(ticket) = dialog.started_ticket
                    {
                        APP.with_borrow_mut(|app| {
                            if app.export_ticket == Some(ticket)
                                && let Some(cancel) = app.export_cancel.as_ref()
                            {
                                cancel.cancel();
                            }
                        });
                    }
                });
            }
            0
        }
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetWindow(window: H, command: u32) -> H;
    fn SetTimer(window: H, id: usize, milliseconds: u32, callback: H) -> usize;
    fn KillTimer(window: H, id: usize) -> i32;
}

pub fn open(owner: H) -> bool {
    let Some((
        english,
        effective,
        colors,
        path,
        stem,
        pages,
        current,
        page,
        thumbnail,
        initial_dpi,
    )) = APP.with_borrow(|app| {
        if app.showing_home() {
            return None;
        }
        let frame = app.frame.as_ref()?;
        let path = app.tabs.path()?.to_path_buf();
        let stem = path.file_stem().map_or_else(
            || "documento".into(),
            |stem| stem.to_string_lossy().into_owned(),
        );
        let (w, h) = app.document_size(frame);
        Some((
            app.english,
            app.effective,
            app.colors,
            path,
            stem,
            frame.count,
            app.view.page,
            [w, h],
            chrome::PreviewBitmap::page_thumbnail(frame),
            app.effective_image_dpi(),
        ))
    })
    else {
        return false;
    };
    let style = 0x82C80000;
    let bounds = fit_window(owner, style, 0, WIDTH, HEIGHT, None);
    // SAFETY: class registered at startup; modal loop owns focus.
    unsafe {
        let hwnd = app_popup(
            owner,
            "RSPDFExport",
            label(english, "Exportar como imágenes", "Export as images"),
            style,
            bounds,
            null_mut(),
        );
        if hwnd == 0 {
            return false;
        }
        let folder = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        let preset = PRESETS
            .iter()
            .position(|value| *value == initial_dpi)
            .unwrap_or(5);
        DIALOG.with_borrow_mut(|state| {
            *state = Some(Dialog {
                english,
                dpi: dpi_of(hwnd),
                picker: PagePicker {
                    total: pages,
                    current,
                },
                page,
                page_thumbnail: thumbnail,
                paint_buffer: None,
                format: ImageFormat::Png,
                dpi_preset: preset,
                dpi_value: initial_dpi.clamp(72, 600),
                quality: 90,
                folder,
                base: stem.clone(),
                overwrite: false,
                syncing: true,
                running: false,
                cancelling: false,
                started_ticket: None,
                progress: (0, 0),
                outcome: None,
                anim: 0,
            });
        });
        ACTIVE.with(|cell| cell.set(true));
        clear_result();
        button(hwnd, "PNG", [20, 96, 84, 30], FORMAT_PNG);
        button(hwnd, "JPEG", [112, 96, 84, 30], FORMAT_JPEG);
        for (index, value) in PRESETS.iter().enumerate() {
            button(
                hwnd,
                &value.to_string(),
                [20 + index as i32 * 66, 158, 62, 30],
                DPI_PRESET + index,
            );
        }
        button(
            hwnd,
            label(english, "Personalizado", "Custom"),
            [338, 158, 96, 30],
            DPI_CUSTOM,
        );
        edit(
            hwnd,
            &initial_dpi.clamp(72, 600).to_string(),
            [220, 194, 60, 22],
            DPI_EDIT,
        );
        edit(hwnd, "90", [220, 224, 60, 22], QUALITY);
        button(
            hwnd,
            page_options(english)[0],
            [20, 280, 410, 30],
            PAGE_MODE,
        );
        let _ = edit(hwnd, "1", [20, 336, 120, 22], PAGE_FIRST);
        let _ = edit(hwnd, "1", [150, 336, 120, 22], PAGE_LAST);
        let _ = edit(hwnd, "", [20, 336, 410, 22], PAGE_LIST);
        button(
            hwnd,
            label(english, "Cambiar…", "Change…"),
            [330, 372, 100, 28],
            FOLDER,
        );
        edit(hwnd, &stem, [20, 432, 190, 24], BASE);
        button(
            hwnd,
            label(
                english,
                "Reemplazar archivos existentes",
                "Replace existing files",
            ),
            [20, 466, 410, 26],
            COLLIDE,
        );
        button(
            hwnd,
            label(english, "Exportar", "Export"),
            [620, 610, 128, 34],
            PRIMARY,
        );
        button(
            hwnd,
            label(english, "Cerrar", "Close"),
            [758, 610, 82, 34],
            SECONDARY,
        );
        for (id, value) in [
            (FORMAT_PNG, 0),
            (FORMAT_JPEG, 1),
            (DPI_PRESET, 0),
            (DPI_PRESET + 1, 1),
            (DPI_PRESET + 2, 2),
            (DPI_PRESET + 3, 3),
            (DPI_PRESET + 4, 4),
            (DPI_CUSTOM, 5),
            (PAGE_MODE, 0),
        ] {
            set_choice(hwnd, id, value);
        }
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.syncing = false;
            }
        });
        sync_controls(hwnd);
        crate::theme::caption(hwnd, effective, colors);
        EnableWindow(owner, 0);
        ShowWindow(hwnd, 5);
        let mut msg = Msg::default();
        while IsWindow(hwnd) != 0 {
            let result = GetMessageW(&mut msg, 0, 0, 0);
            if result <= 0 {
                if result == 0 {
                    PostQuitMessage(msg.w as i32);
                }
                if IsWindow(hwnd) != 0 {
                    DestroyWindow(hwnd);
                }
                break;
            }
            if msg.id == 0x100
                && msg.w == 27
                && (msg.window == hwnd || IsChild(hwnd, msg.window) != 0)
            {
                request_close(hwnd);
            } else if IsDialogMessageW(hwnd, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
        true
    }
}
