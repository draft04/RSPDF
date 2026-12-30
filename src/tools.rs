//! Native Win32 dialogs for combining and dividing PDF documents.
//!
//! Both dialogs use standard controls and send worker requests with the tool
//! ticket generation; the worker performs every PDF operation and validation.

use crate::wide;
use crate::win::*;
use rspdf::engine::{Cancellation, PdfError};
use rspdf::transaction::validate_target;
use std::ffi::c_void;
use std::path::{Path, PathBuf};

use super::reader_worker::{DivideOutcome, Request, ResultMessage};
use super::tabs::Ticket;
use super::{APP, Reader, choose_pdf_save_path, take_dropped};

pub const GENERATION: u64 = 1 << 62;
const REFRESH: u32 = 0x8001;
const WM_COMMAND: u32 = 0x111;
const WM_CLOSE: u32 = 0x10;
const WM_DESTROY: u32 = 2;
const WM_DROPFILES: u32 = 0x233;
const WM_SETFONT: u32 = 0x30;
const WM_GETTEXT: u32 = 0x0D;
const WM_GETTEXTLENGTH: u32 = 0x0E;
const WM_SETREDRAW: u32 = 0x0B;
const LB_ADDSTRING: u32 = 0x180;
const LB_RESETCONTENT: u32 = 0x184;
const LB_SETCURSEL: u32 = 0x186;
const LB_GETCURSEL: u32 = 0x188;
const LB_SETTOPINDEX: u32 = 0x197;
const BM_SETCHECK: u32 = 0x0F1;
const BM_GETCHECK: u32 = 0x0F0;
const EN_CHANGE: usize = 0x0300;
const BN_CLICKED: usize = 0;
const LBN_SELCHANGE: usize = 1;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDlgItem(dialog: H, id: i32) -> H;
}
#[link(name = "shell32")]
unsafe extern "system" {
    fn DragAcceptFiles(window: H, accept: i32);
    fn SHBrowseForFolderW(info: *mut BrowseInfo) -> *mut c_void;
    fn SHGetPathFromIDListW(pidl: *const c_void, path: *mut u16) -> i32;
}
#[link(name = "ole32")]
unsafe extern "system" {
    fn CoTaskMemFree(ptr: *mut c_void);
}

#[repr(C)]
struct BrowseInfo {
    owner: H,
    root: *const c_void,
    display: *mut u16,
    title: *const u16,
    flags: u32,
    callback: *const c_void,
    param: isize,
    image: i32,
}

pub fn ticket_of(message: &ResultMessage) -> Option<Ticket> {
    match message {
        ResultMessage::Edited { id, .. }
        | ResultMessage::PdfInfo { id, .. }
        | ResultMessage::DivideProgress { id, .. }
        | ResultMessage::DivideDone { id, .. } => Some(*id),
        _ => None,
    }
}

#[derive(Default)]
pub struct CombineDialog {
    pub hwnd: H,
    pub english: bool,
    pub entries: Vec<CombineEntry>,
    pub selection: Option<usize>,
    pub pending: Option<(Ticket, Cancellation)>,
    pub closing: bool,
    pub status: String,
    list: H,
    edit: H,
    start: H,
    status_h: H,
}

#[derive(Default)]
pub struct CombineEntry {
    pub path: PathBuf,
    pub pages: Option<u32>,
    pub range: String,
    pub inspect_failed: bool,
}

impl CombineDialog {
    fn label(&self, es: &str, en: &str) -> String {
        if self.english { en.into() } else { es.into() }
    }
    fn display(&self, index: usize) -> String {
        let Some(entry) = self.entries.get(index) else {
            return String::new();
        };
        let name = entry
            .path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let pages = match (entry.pages, entry.inspect_failed) {
            (Some(count), _) => {
                if self.english {
                    format!("{count} pages")
                } else {
                    format!("{count} págs.")
                }
            }
            (None, true) => self.label("no se pudo leer", "cannot read"),
            (None, false) => self.label("leyendo…", "reading…"),
        };
        let range = if entry.range.trim().is_empty() {
            String::new()
        } else {
            format!("  [{}]", entry.range.trim())
        };
        format!("{name}  ({pages}){range}")
    }
}

#[derive(Default)]
pub struct DivideDialog {
    pub hwnd: H,
    pub english: bool,
    pub document: u64,
    pub path: PathBuf,
    pub page_count: u32,
    document_available: bool,
    pub destination: Option<PathBuf>,
    pub pending: Option<(Ticket, Cancellation)>,
    pub closing: bool,
    pub status: String,
    range_edit: H,
    n_edit: H,
    folder_edit: H,
    preview: H,
    start: H,
    status_h: H,
    radio_range: H,
    radio_every: H,
    radio_single: H,
}

fn px(dpi: i32, value: i32) -> i32 {
    (value * dpi + 48) / 96
}

fn set_text(hwnd: H, text: &str) {
    // SAFETY: SetWindowTextW copies the NUL-terminated string.
    unsafe {
        SetWindowTextW(hwnd, wide(text).as_ptr());
    }
}

fn get_text(hwnd: H) -> String {
    // SAFETY: queries length and copies UTF-16 into a buffer sized for it.
    unsafe {
        let length = SendMessageW(hwnd, WM_GETTEXTLENGTH, 0, 0) as usize;
        let mut buf = vec![0u16; length + 1];
        SendMessageW(hwnd, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize);
        let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }
}

fn set_checked(hwnd: H, checked: bool) {
    // SAFETY: BM_SETCHECK takes a boolean state for a live button.
    unsafe {
        SendMessageW(hwnd, BM_SETCHECK, usize::from(checked), 0);
    }
}

fn is_checked(hwnd: H) -> bool {
    // SAFETY: BM_GETCHECK reads the button state.
    unsafe { SendMessageW(hwnd, BM_GETCHECK, 0, 0) != 0 }
}

fn set_redraw(hwnd: H, on: bool) {
    // SAFETY: standard WM_SETREDRAW for a live control.
    unsafe {
        SendMessageW(hwnd, WM_SETREDRAW, usize::from(on), 0);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn control(
    parent: H,
    class: &str,
    text: &str,
    style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: usize,
) -> H {
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let c = wide(class);
    let t = wide(text);
    let dpi = dpi_of(parent);
    let owner_draw = class == "BUTTON" && matches!(style & 0xF, 0 | 1);
    let style = if owner_draw {
        (style & !0xF) | 0xB
    } else {
        style
    };
    // SAFETY: class and text live through the call; IDs are dialog control IDs.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            c.as_ptr(),
            t.as_ptr(),
            style | 0x4000_0000 | 0x1000_0000,
            dip(dpi, x),
            dip(dpi, y),
            dip(dpi, w),
            dip(dpi, h),
            parent,
            id as H,
            instance,
            std::ptr::null_mut(),
        )
    };
    if hwnd != 0 {
        // SAFETY: a stock font remains valid for the lifetime of the control.
        unsafe {
            SendMessageW(
                hwnd,
                WM_SETFONT,
                GetStockObject(crate::design::NATIVE_UI_FONT) as usize,
                1,
            );
        }
        if owner_draw {
            crate::toolbar::attach_hover(hwnd);
        } else if class == "BUTTON" && style & 0xF == 9 {
            crate::toolbar::attach_radio(hwnd);
        }
    }
    hwnd
}

pub(crate) fn open_dialog_window(class: &str, title: &str, owner: H, w: i32, h: i32) -> H {
    let bounds = fit_window(owner, 0x80C8_0000 | 0x1000_0000, 0, w, h, None);
    // SAFETY: class name lives during registration and window creation.
    unsafe {
        let window = app_popup(
            owner,
            class,
            title,
            0x90C8_0000,
            bounds,
            std::ptr::null_mut(),
        );
        if window != 0 {
            let (effective, colors) = APP.with_borrow(|app| (app.effective, app.colors));
            crate::theme::caption(window, effective, colors);
        }
        window
    }
}

pub(crate) fn pick_pdfs(owner: H) -> Vec<PathBuf> {
    let mut buf = vec![0u16; 65_536];
    let filter = wide("PDF\0*.pdf\0");
    // SAFETY: buffer capacity and filter pointer are valid for the call.
    unsafe {
        let mut open = Open {
            size: std::mem::size_of::<Open>() as u32,
            owner,
            file: buf.as_mut_ptr(),
            max: buf.len() as u32,
            filter: filter.as_ptr(),
            // ALLOWMULTISELECT | EXPLORER | FILEMUSTEXIST | PATHMUSTEXIST | HIDEREADONLY | NOCHANGEDIR
            flags: 0x200 | 0x80000 | 0x1000 | 0x800 | 0x4 | 0x8,
            ..Default::default()
        };
        if GetOpenFileNameW(&mut open) == 0 {
            return Vec::new();
        }
    }
    let mut parts = Vec::new();
    let mut start = 0;
    for index in 0..buf.len() {
        if buf[index] == 0 {
            if index == start {
                break;
            }
            parts.push(String::from_utf16_lossy(&buf[start..index]));
            start = index + 1;
        }
    }
    if parts.is_empty() {
        return Vec::new();
    }
    if parts.len() == 1 {
        return vec![PathBuf::from(&parts[0])];
    }
    let directory = PathBuf::from(&parts[0]);
    parts[1..].iter().map(|name| directory.join(name)).collect()
}

pub(crate) fn pick_folder(owner: H, english: bool) -> Option<PathBuf> {
    let mut display = vec![0u16; 260];
    let title = wide(if english {
        "Choose destination folder"
    } else {
        "Elegir carpeta de destino"
    });
    let mut info = BrowseInfo {
        owner,
        root: std::ptr::null(),
        display: display.as_mut_ptr(),
        title: title.as_ptr(),
        // RETURNONLYFSDIRS | NEWDIALOGSTYLE | EDITBOX
        flags: 0x1 | 0x40 | 0x10,
        callback: std::ptr::null(),
        param: 0,
        image: 0,
    };
    // SAFETY: BrowseInfo and buffers live through the modal picker.
    unsafe {
        let pidl = SHBrowseForFolderW(&mut info);
        if pidl.is_null() {
            return None;
        }
        let mut path = vec![0u16; 32_768];
        let ok = SHGetPathFromIDListW(pidl, path.as_mut_ptr());
        CoTaskMemFree(pidl);
        if ok == 0 {
            return None;
        }
        let end = path.iter().position(|c| *c == 0).unwrap_or(path.len());
        Some(PathBuf::from(String::from_utf16_lossy(&path[..end])))
    }
}

/// Parses a 1-based page selection such as `1-3,5` into zero-based indices.
pub fn parse_selection(text: &str, count: u32) -> Result<Vec<u32>, String> {
    if count == 0 {
        return Err("El documento no tiene páginas".into());
    }
    let text = text.trim();
    if text.is_empty() {
        return Ok((0..count).collect());
    }
    let mut pages = Vec::new();
    for part in text.split([',', ';']) {
        let part = part.trim();
        if part.is_empty() {
            return Err(format!("Rango vacío en «{text}»"));
        }
        let (start, end) = if let Some((a, b)) = part.split_once('-') {
            let a: u32 = a
                .trim()
                .parse()
                .map_err(|_| format!("Rango inválido: «{part}»"))?;
            let b: u32 = b
                .trim()
                .parse()
                .map_err(|_| format!("Rango inválido: «{part}»"))?;
            (a, b)
        } else {
            let page: u32 = part
                .parse()
                .map_err(|_| format!("Página inválida: «{part}»"))?;
            (page, page)
        };
        if start == 0 || end == 0 || start > end || end > count {
            return Err(format!("Rango fuera de 1..{count}: «{part}»"));
        }
        for page in start..=end {
            let zero = page - 1;
            if pages.contains(&zero) {
                return Err(format!("Página repetida: {page}"));
            }
            pages.push(zero);
        }
    }
    Ok(pages)
}

/// Parses divide groups where each comma-separated range makes one file.
pub fn parse_groups(text: &str, count: u32) -> Result<Vec<Vec<u32>>, String> {
    if count == 0 {
        return Err("El documento no tiene páginas".into());
    }
    let text = text.trim();
    if text.is_empty() {
        return Err("Escribe al menos un rango (ej. 1-2,3-5)".into());
    }
    let mut groups = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for part in text.split([',', ';']) {
        let part = part.trim();
        if part.is_empty() {
            return Err(format!("Rango vacío en «{text}»"));
        }
        let (start, end) = if let Some((a, b)) = part.split_once('-') {
            let a: u32 = a
                .trim()
                .parse()
                .map_err(|_| format!("Rango inválido: «{part}»"))?;
            let b: u32 = b
                .trim()
                .parse()
                .map_err(|_| format!("Rango inválido: «{part}»"))?;
            (a, b)
        } else {
            let page: u32 = part
                .parse()
                .map_err(|_| format!("Página inválida: «{part}»"))?;
            (page, page)
        };
        if start == 0 || end == 0 || start > end || end > count {
            return Err(format!("Rango fuera de 1..{count}: «{part}»"));
        }
        let mut group = Vec::new();
        for page in start..=end {
            if !seen.insert(page - 1) {
                return Err(format!("Página repetida: {page}"));
            }
            group.push(page - 1);
        }
        groups.push(group);
    }
    Ok(groups)
}

fn safe_stem(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map_or_else(|| "documento".into(), |s| s.to_string_lossy().into_owned());
    stem.chars()
        .map(|c| {
            if "<>:\"/\\|?*".contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect()
}

fn range_name(stem: &str, group: &[u32]) -> String {
    let Some(first) = group.first() else {
        return format!("{stem}.pdf");
    };
    let last = group.last().copied().unwrap_or(*first);
    if *first == last {
        format!("{stem}-p{}.pdf", first + 1)
    } else {
        format!("{stem}-p{}-{}.pdf", first + 1, last + 1)
    }
}

fn groups_for(mode: u8, range: &str, n: u32, count: u32) -> Result<Vec<Vec<u32>>, String> {
    match mode {
        0 => parse_groups(range, count),
        1 => {
            if n == 0 || n > count {
                return Err(format!("N debe estar entre 1 y {count}"));
            }
            let mut groups = Vec::new();
            let mut start = 0u32;
            while start < count {
                let end = (start + n).min(count);
                groups.push((start..end).collect());
                start = end;
            }
            Ok(groups)
        }
        _ => Ok((0..count).map(|page| vec![page]).collect()),
    }
}

pub fn open_combine(owner: H, english: bool) {
    if APP.with_borrow(|a| a.combine.is_some()) {
        return;
    }
    let title = if english {
        "Combine PDFs"
    } else {
        "Combinar PDFs"
    };
    let hwnd = open_dialog_window("RSPDFCombine", title, owner, 680, 540);
    if hwnd == 0 {
        return;
    }
    let dialog = CombineDialog {
        hwnd,
        english,
        ..Default::default()
    };
    // SAFETY: standard controls on this dialog window.
    unsafe {
        control(
            hwnd,
            "STATIC",
            if english {
                "Add PDFs, set their order and optional page ranges (e.g. 1-3,5). Empty = all pages."
            } else {
                "Añade PDFs, ajusta su orden y rangos opcionales (ej. 1-3,5). Vacío = todas las páginas."
            },
            0,
            12,
            10,
            636,
            34,
            0,
        );
        let list = control(
            hwnd,
            "LISTBOX",
            "",
            0x1 | 0x100 | 0x800000 | 0x200000 | 0x10000,
            12,
            48,
            430,
            230,
            101,
        );
        control(
            hwnd,
            "BUTTON",
            if english {
                "Add PDFs…"
            } else {
                "Añadir PDFs…"
            },
            0,
            454,
            48,
            190,
            30,
            102,
        );
        control(
            hwnd,
            "BUTTON",
            if english { "Remove" } else { "Eliminar" },
            0,
            454,
            84,
            190,
            30,
            103,
        );
        control(
            hwnd,
            "BUTTON",
            if english { "Move up" } else { "Subir" },
            0,
            454,
            120,
            190,
            30,
            104,
        );
        control(
            hwnd,
            "BUTTON",
            if english { "Move down" } else { "Bajar" },
            0,
            454,
            156,
            190,
            30,
            105,
        );
        control(
            hwnd,
            "STATIC",
            if english {
                "Pages of the selected PDF (e.g. 1-3,5; empty = all):"
            } else {
                "Páginas del PDF seleccionado (ej. 1-3,5; vacío = todas):"
            },
            0,
            12,
            292,
            600,
            20,
            0,
        );
        let edit = control(
            hwnd,
            "EDIT",
            "",
            0x800000 | 0x10000 | 0x80,
            12,
            316,
            320,
            26,
            106,
        );
        control(
            hwnd,
            "BUTTON",
            if english {
                "Apply range"
            } else {
                "Aplicar rango"
            },
            0,
            340,
            314,
            130,
            30,
            107,
        );
        let status_h = control(hwnd, "STATIC", "", 0, 12, 356, 636, 70, 108);
        let start = control(
            hwnd,
            "BUTTON",
            if english {
                "Start combine"
            } else {
                "Iniciar combinación"
            },
            0,
            380,
            438,
            160,
            32,
            109,
        );
        let _close = control(
            hwnd,
            "BUTTON",
            if english { "Close" } else { "Cerrar" },
            0,
            550,
            438,
            98,
            32,
            110,
        );
        DragAcceptFiles(hwnd, 1);
        APP.with_borrow_mut(|a| {
            a.combine = Some(CombineDialog {
                list,
                edit,
                start,
                status_h,
                ..dialog
            });
        });
        ShowWindow(hwnd, 5);
        UpdateWindow(hwnd);
    }
}

pub fn open_divide(owner: H, document: u64, path: PathBuf, page_count: u32, english: bool) {
    if APP.with_borrow(|a| a.divide.is_some()) {
        return;
    }
    let title = if english { "Divide PDF" } else { "Dividir PDF" };
    let hwnd = open_dialog_window("RSPDFDivide", title, owner, 680, 600);
    if hwnd == 0 {
        return;
    }
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let source = if english {
        format!("Source: {name} ({page_count} pages)")
    } else {
        format!("Origen: {name} ({page_count} páginas)")
    };
    let dpi = {
        let dpi = unsafe { GetDpiForWindow(hwnd) } as i32;
        dpi.max(96)
    };
    let _ = px(dpi, 1);
    // SAFETY: standard controls on this dialog window.
    unsafe {
        control(hwnd, "STATIC", &source, 0, 12, 10, 630, 20, 0);
        control(
            hwnd,
            "STATIC",
            if english { "Mode" } else { "Modo" },
            0,
            12,
            38,
            200,
            18,
            0,
        );
        let radio_range = control(
            hwnd,
            "BUTTON",
            if english {
                "Custom ranges (1-2,3-5)"
            } else {
                "Por rangos (1-2,3-5)"
            },
            0x30009,
            12,
            60,
            222,
            25,
            201,
        );
        let radio_every = control(
            hwnd,
            "BUTTON",
            if english {
                "Every N pages"
            } else {
                "Cada N páginas"
            },
            0x9,
            12,
            88,
            222,
            25,
            202,
        );
        let radio_single = control(
            hwnd,
            "BUTTON",
            if english {
                "One page per file"
            } else {
                "Una página por archivo"
            },
            0x9,
            12,
            116,
            222,
            25,
            203,
        );
        set_checked(radio_range, true);
        control(
            hwnd,
            "STATIC",
            if english { "Ranges:" } else { "Rangos:" },
            0x20000,
            250,
            62,
            70,
            20,
            0,
        );
        let range_edit = control(
            hwnd,
            "EDIT",
            "1-2,3-5",
            0x800000 | 0x10000 | 0x80,
            330,
            58,
            310,
            24,
            204,
        );
        control(hwnd, "STATIC", "N:", 0, 250, 88, 60, 20, 0);
        let n_edit = control(
            hwnd,
            "EDIT",
            "2",
            0x800000 | 0x10000 | 0x80,
            330,
            84,
            80,
            24,
            205,
        );
        control(
            hwnd,
            "STATIC",
            if english {
                "Destination folder:"
            } else {
                "Carpeta de destino:"
            },
            0,
            12,
            146,
            130,
            20,
            0,
        );
        let folder_edit = control(
            hwnd,
            "EDIT",
            "",
            0x800000 | 0x10000 | 0x80,
            150,
            142,
            390,
            24,
            207,
        );
        control(
            hwnd,
            "BUTTON",
            if english {
                "Choose folder…"
            } else {
                "Elegir carpeta…"
            },
            0,
            548,
            140,
            100,
            28,
            206,
        );
        control(
            hwnd,
            "STATIC",
            if english {
                "Preview (file names):"
            } else {
                "Vista previa (nombres):"
            },
            0,
            12,
            180,
            300,
            20,
            0,
        );
        let preview = control(
            hwnd,
            "LISTBOX",
            "",
            0x1 | 0x100 | 0x800000 | 0x200000,
            12,
            204,
            636,
            240,
            208,
        );
        let status_h = control(hwnd, "STATIC", "", 0, 12, 452, 636, 44, 209);
        let start = control(
            hwnd,
            "BUTTON",
            if english { "Divide" } else { "Dividir" },
            0,
            360,
            508,
            150,
            32,
            210,
        );
        let _cancel_button = control(
            hwnd,
            "BUTTON",
            if english { "Cancel" } else { "Cancelar" },
            0,
            530,
            508,
            118,
            32,
            211,
        );
        APP.with_borrow_mut(|a| {
            a.divide = Some(DivideDialog {
                hwnd,
                english,
                document,
                path,
                page_count,
                document_available: true,
                range_edit,
                n_edit,
                folder_edit,
                preview,
                start,
                status_h,
                radio_range,
                radio_every,
                radio_single,
                ..Default::default()
            });
        });
        ShowWindow(hwnd, 5);
        UpdateWindow(hwnd);
    }
    update_divide(hwnd);
}

fn refresh_combine(_hwnd: H) {
    let data = APP.with_borrow(|a| {
        a.combine.as_ref().map(|d| {
            (
                (0..d.entries.len())
                    .map(|i| d.display(i))
                    .collect::<Vec<_>>(),
                d.selection,
                d.selection
                    .and_then(|i| d.entries.get(i))
                    .map(|e| e.range.clone())
                    .unwrap_or_default(),
                d.status.clone(),
                d.pending.is_some(),
                d.list,
                d.edit,
                d.start,
                d.status_h,
            )
        })
    });
    let Some((labels, selection, range, status, pending, list, edit, start, status_h)) = data
    else {
        return;
    };
    set_redraw(list, false);
    // SAFETY: list box messages with a live buffer.
    unsafe {
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        for label in &labels {
            SendMessageW(list, LB_ADDSTRING, 0, wide(label).as_ptr() as isize);
        }
        SendMessageW(list, LB_SETCURSEL, selection.unwrap_or(usize::MAX), 0);
        SendMessageW(list, LB_SETTOPINDEX, selection.unwrap_or(0), 0);
    }
    set_redraw(list, true);
    set_text(edit, &range);
    set_text(status_h, &status);
    // SAFETY: enable/disable the start button.
    unsafe {
        EnableWindow(start, i32::from(!pending));
    }
    // SAFETY: forced repaint of the list after a batch update.
    unsafe {
        InvalidateRect(list, std::ptr::null(), 1);
    }
}

pub(crate) fn sync_divide_document() {
    let update = APP.with_borrow_mut(|a| {
        let ready = a.command_available(24);
        let active = a.tabs.active;
        let divide = a.divide.as_mut()?;
        let available = ready && active == Some(divide.document);
        if available == divide.document_available {
            return None;
        }
        divide.document_available = available;
        Some((
            divide.hwnd,
            divide.start,
            available,
            divide.pending.is_some(),
        ))
    });
    if let Some((hwnd, start, ready, pending)) = update {
        if ready {
            update_divide(hwnd);
        } else if !pending {
            // SAFETY: start is a button owned by the live Divide dialog.
            unsafe {
                EnableWindow(start, 0);
            }
        }
    }
}

pub fn update_divide(hwnd: H) {
    let data = APP.with_borrow(|a| {
        a.divide.as_ref().map(|d| {
            (
                d.english,
                d.page_count,
                d.path.clone(),
                d.destination.clone(),
                d.folder_edit,
                d.status.clone(),
                d.pending.is_some() || !d.document_available,
                d.preview,
                d.start,
                d.status_h,
                d.radio_range,
                d.radio_every,
                d.radio_single,
                d.range_edit,
                d.n_edit,
            )
        })
    });
    let Some((
        english,
        count,
        path,
        destination,
        folder_edit,
        status,
        pending,
        preview,
        start,
        status_h,
        radio_range,
        radio_every,
        _radio_single,
        range_edit,
        n_edit,
    )) = data
    else {
        return;
    };
    if hwnd == 0 {
        return;
    }
    let mode = if is_checked(radio_range) {
        0
    } else if is_checked(radio_every) {
        1
    } else {
        2
    };
    let range = get_text(range_edit);
    let n = get_text(n_edit).trim().parse::<u32>().unwrap_or(0);
    let typed_folder = get_text(folder_edit);
    let trimmed_folder = typed_folder.trim();
    let destination = if trimmed_folder.is_empty() {
        destination
    } else {
        Some(PathBuf::from(trimmed_folder))
    };
    let mut status = status;
    let names = match groups_for(mode, &range, n, count) {
        Ok(groups) => {
            let stem = safe_stem(&path);
            let mut names = Vec::new();
            for group in &groups {
                names.push(range_name(&stem, group));
            }
            if let Some(folder) = &destination {
                let mut collision = None;
                let lower: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
                for (i, name) in names.iter().enumerate() {
                    if lower[..i].contains(&name.to_lowercase()) {
                        collision = Some(format!("Colisión de nombres: {name}"));
                        break;
                    }
                    if folder.join(name).exists() {
                        collision = Some(if english {
                            format!("Already exists: {name}")
                        } else {
                            format!("Ya existe: {name}")
                        });
                        break;
                    }
                }
                if let Some(message) = collision
                    && status.is_empty()
                {
                    status = message;
                }
                if status.is_empty()
                    || status.starts_with("Progreso")
                    || status.starts_with("Progress")
                    || status.starts_with("Cancel")
                {
                    status = format!(
                        "{}{} {}",
                        status,
                        if status.is_empty() { "" } else { " · " },
                        if english {
                            format!("{} file(s)", names.len())
                        } else {
                            format!("{} archivo(s)", names.len())
                        }
                    );
                }
            } else if status.is_empty() {
                status = if english {
                    format!("{} file(s). Choose a destination folder.", names.len())
                } else {
                    format!("{} archivo(s). Elige una carpeta de destino.", names.len())
                };
            }
            names
        }
        Err(error) => {
            if status.is_empty() {
                status = error;
            }
            Vec::new()
        }
    };
    set_text(status_h, &status);
    set_redraw(preview, false);
    // SAFETY: list box updates with live strings.
    unsafe {
        SendMessageW(preview, LB_RESETCONTENT, 0, 0);
        for name in &names {
            SendMessageW(preview, LB_ADDSTRING, 0, wide(name).as_ptr() as isize);
        }
        EnableWindow(start, i32::from(!pending));
    }
    set_redraw(preview, true);
    // SAFETY: repaint after batch update.
    unsafe {
        InvalidateRect(preview, std::ptr::null(), 1);
    }
}

fn add_combine_paths(hwnd: H, paths: Vec<PathBuf>) {
    let english = APP.with_borrow(|a| a.combine.as_ref().is_some_and(|d| d.english));
    let mut added = 0usize;
    for path in paths {
        if !path.is_file() {
            continue;
        }
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_none_or(|e| !e.eq_ignore_ascii_case("pdf"))
        {
            continue;
        }
        let ticket = APP.with_borrow_mut(|a| {
            if a.combine.as_ref().is_none_or(|d| d.pending.is_some()) {
                return None;
            }
            let document = a.tabs.active.unwrap_or(0);
            let request = a.next_request();
            let ticket = Ticket {
                document,
                generation: GENERATION,
                request,
            };
            let jobs = a.jobs.as_ref()?;
            let cancel = Cancellation::default();
            jobs.send(Request::InspectPdf {
                id: ticket,
                path: path.clone(),
                cancel,
            })
            .ok()?;
            let d = a.combine.as_mut()?;
            d.entries.push(CombineEntry {
                path: path.clone(),
                ..Default::default()
            });
            d.selection = Some(d.entries.len() - 1);
            Some(ticket)
        });
        if ticket.is_some() {
            added += 1;
        }
    }
    if added > 0 {
        APP.with_borrow_mut(|a| {
            if let Some(d) = a.combine.as_mut() {
                d.status = if english {
                    format!("{added} PDF(s) added; reading page counts…")
                } else {
                    format!("{added} PDF(s) añadido(s); leyendo páginas…")
                };
            }
        });
        refresh_combine(hwnd);
    }
}

fn apply_combine_range(hwnd: H) {
    let text = APP.with_borrow(|a| a.combine.as_ref().map(|d| d.edit).map(get_text));
    let Some(text) = text else {
        return;
    };
    let applied = APP.with_borrow_mut(|a| {
        let d = a.combine.as_mut()?;
        let Some(index) = d.selection else {
            d.status = if d.english {
                "Select a PDF first".into()
            } else {
                "Selecciona primero un PDF".into()
            };
            return Some(false);
        };
        let count = d.entries.get(index).and_then(|e| e.pages);
        let trimmed = text.trim().to_string();
        if trimmed.is_empty() {
            d.entries[index].range.clear();
            d.status = if d.english {
                "Range cleared: all pages".into()
            } else {
                "Rango vacío: todas las páginas".into()
            };
            return Some(true);
        }
        let Some(count) = count else {
            d.status = if d.english {
                "Page count is not ready yet".into()
            } else {
                "El número de páginas aún no está listo".into()
            };
            return Some(false);
        };
        match parse_selection(&trimmed, count) {
            Ok(pages) => {
                d.entries[index].range = trimmed;
                d.status = if d.english {
                    format!("Range applied: {} page(s)", pages.len())
                } else {
                    format!("Rango aplicado: {} página(s)", pages.len())
                };
                Some(true)
            }
            Err(error) => {
                d.status = error;
                Some(false)
            }
        }
    });
    if applied.is_some() {
        refresh_combine(hwnd);
    }
}

fn start_combine(hwnd: H) {
    let snapshot = APP.with_borrow(|a| {
        a.combine.as_ref().map(|d| {
            (
                d.english,
                d.pending.is_some(),
                d.entries
                    .iter()
                    .map(|e| (e.path.clone(), e.pages, e.range.clone(), e.inspect_failed))
                    .collect::<Vec<_>>(),
                d.selection,
                d.edit,
            )
        })
    });
    let Some((english, pending, mut entries, selection, edit)) = snapshot else {
        return;
    };
    if pending {
        return;
    }
    let edit_text = get_text(edit);
    if let Some(index) = selection
        && let Some(entry) = entries.get_mut(index)
    {
        entry.2 = edit_text.trim().to_string();
    }
    if entries.is_empty() {
        let message = if english {
            "Add at least one PDF".into()
        } else {
            "Añade al menos un PDF".into()
        };
        APP.with_borrow_mut(|a| {
            if let Some(d) = a.combine.as_mut() {
                d.status = message;
            }
        });
        refresh_combine(hwnd);
        return;
    }
    let mut sources = Vec::new();
    for (path, pages, range, failed) in &entries {
        if *failed {
            let message = if english {
                format!("Cannot read {}", path.display())
            } else {
                format!("No se pudo leer {}", path.display())
            };
            APP.with_borrow_mut(|a| {
                if let Some(d) = a.combine.as_mut() {
                    d.status = message;
                }
            });
            refresh_combine(hwnd);
            return;
        }
        let Some(count) = pages else {
            let message = if english {
                "Wait for page counts before combining".into()
            } else {
                "Espera a la lectura de páginas antes de combinar".into()
            };
            APP.with_borrow_mut(|a| {
                if let Some(d) = a.combine.as_mut() {
                    d.status = message;
                }
            });
            refresh_combine(hwnd);
            return;
        };
        match parse_selection(range, *count) {
            Ok(indices) => sources.push((path.clone(), indices)),
            Err(error) => {
                APP.with_borrow_mut(|a| {
                    if let Some(d) = a.combine.as_mut() {
                        d.status = error;
                    }
                });
                refresh_combine(hwnd);
                return;
            }
        }
    }
    // Reflect the applied range text in the edited entry.
    APP.with_borrow_mut(|a| {
        if let Some(d) = a.combine.as_mut() {
            d.entries = entries
                .iter()
                .map(|(path, pages, range, failed)| CombineEntry {
                    path: path.clone(),
                    pages: *pages,
                    range: range.clone(),
                    inspect_failed: *failed,
                })
                .collect();
        }
    });
    let default_dir = entries[0].0.parent().map(Path::to_path_buf);
    let Some(destination) =
        choose_pdf_save_path(hwnd, english, "combinado.pdf", default_dir.as_deref())
    else {
        return;
    };
    let sent = APP.with_borrow_mut(|a| {
        let document = a.tabs.active.unwrap_or(0);
        let request = a.next_request();
        let ticket = Ticket {
            document,
            generation: GENERATION,
            request,
        };
        let cancel = Cancellation::default();
        let jobs = a.jobs.as_ref()?;
        let mut protected: Vec<PathBuf> = a.tabs.items.iter().map(|tab| tab.path.clone()).collect();
        if let Some(org) = &a.organizer {
            protected.push(org.original.clone());
        }
        jobs.send(Request::CombineDocuments {
            id: ticket,
            sources,
            destination,
            overwrite: true,
            protected,
            cancel: cancel.clone(),
        })
        .ok()?;
        let d = a.combine.as_mut()?;
        d.pending = Some((ticket, cancel));
        d.status = if d.english {
            "Combining…".into()
        } else {
            "Combinando…".into()
        };
        Some(())
    });
    if sent.is_some() {
        refresh_combine(hwnd);
    }
}

fn start_divide(hwnd: H) {
    if !APP.with_borrow(|a| {
        a.command_available(24)
            && a.divide
                .as_ref()
                .is_some_and(|d| a.tabs.active == Some(d.document))
    }) {
        return;
    }
    let snapshot = APP.with_borrow(|a| {
        a.divide.as_ref().map(|d| {
            (
                d.english,
                d.pending.is_some(),
                d.document,
                d.path.clone(),
                d.page_count,
                d.destination.clone(),
                d.folder_edit,
                d.radio_range,
                d.radio_every,
                d.radio_single,
                d.range_edit,
                d.n_edit,
            )
        })
    });
    let Some((
        english,
        pending,
        document,
        path,
        count,
        _destination,
        folder_edit,
        r0,
        r1,
        _r2,
        range_edit,
        n_edit,
    )) = snapshot
    else {
        return;
    };
    if pending {
        return;
    }
    let set_status = |message: String| {
        APP.with_borrow_mut(|a| {
            if let Some(d) = a.divide.as_mut() {
                d.status = message;
            }
        });
        update_divide(hwnd);
    };
    let mode = if is_checked(r0) {
        0
    } else if is_checked(r1) {
        1
    } else {
        2
    };
    let range = get_text(range_edit);
    let n = get_text(n_edit).trim().parse::<u32>().unwrap_or(0);
    let groups = match groups_for(mode, &range, n, count) {
        Ok(groups) => groups,
        Err(error) => {
            if !english {
                set_status(error);
            } else {
                set_status("Invalid range or page count".into());
            }
            return;
        }
    };
    let typed_folder = get_text(folder_edit);
    let typed_folder = typed_folder.trim();
    if typed_folder.is_empty() {
        set_status(if english {
            "Choose a destination folder".into()
        } else {
            "Elige una carpeta de destino".into()
        });
        return;
    }
    let folder = PathBuf::from(typed_folder);
    if !folder.is_dir() {
        set_status(if english {
            "The destination folder does not exist".into()
        } else {
            "La carpeta de destino no existe".into()
        });
        return;
    }
    let stem = safe_stem(&path);
    let outputs: Vec<PathBuf> = groups
        .iter()
        .map(|group| folder.join(range_name(&stem, group)))
        .collect();
    let protected: Vec<PathBuf> = APP.with_borrow(|a| {
        let mut paths: Vec<PathBuf> = a.tabs.items.iter().map(|tab| tab.path.clone()).collect();
        if let Some(org) = &a.organizer {
            paths.push(org.original.clone());
        }
        paths
    });
    for (index, output) in outputs.iter().enumerate() {
        if let Err(error) = validate_target(output, false, &protected) {
            set_status(format!("{error}"));
            return;
        }
        for previous in &outputs[..index] {
            if rspdf::transaction::same_file(previous, output) {
                set_status(if english {
                    "Duplicate output name".into()
                } else {
                    "Nombre de salida duplicado".into()
                });
                return;
            }
        }
    }
    let sent = APP.with_borrow_mut(|a| {
        let request = a.next_request();
        let ticket = Ticket {
            document,
            generation: GENERATION,
            request,
        };
        let cancel = Cancellation::default();
        let jobs = a.jobs.as_ref()?;
        jobs.send(Request::DivideDocument {
            id: ticket,
            path,
            groups,
            outputs,
            protected,
            cancel: cancel.clone(),
        })
        .ok()?;
        let d = a.divide.as_mut()?;
        d.pending = Some((ticket, cancel));
        d.status = if d.english {
            format!("Dividing: 0/{}…", d.preview_count())
        } else {
            format!("Dividiendo: 0/{}…", d.preview_count())
        };
        Some(())
    });
    if sent.is_some() {
        update_divide(hwnd);
    }
}

impl DivideDialog {
    fn preview_count(&self) -> usize {
        // SAFETY: LB_GETCOUNT on the live preview control.
        unsafe { SendMessageW(self.preview, 0x18B, 0, 0) as usize }
    }
}

pub fn receive(reader: &mut Reader, message: ResultMessage) {
    match message {
        ResultMessage::PdfInfo { path, result, .. } => {
            let Some(d) = reader.combine.as_mut() else {
                return;
            };
            let hwnd = d.hwnd;
            let mut changed = false;
            for entry in &mut d.entries {
                if entry.path == path && entry.pages.is_none() && !entry.inspect_failed {
                    match &result {
                        Ok(pages) => entry.pages = Some(*pages),
                        Err(_) => entry.inspect_failed = true,
                    }
                    changed = true;
                    break;
                }
            }
            if changed
                && d.entries
                    .iter()
                    .all(|e| e.pages.is_some() || e.inspect_failed)
            {
                d.status = d.label("Listo para combinar", "Ready to combine");
            }
            if changed && hwnd != 0 {
                // SAFETY: posts a refresh to the live dialog window.
                unsafe {
                    PostMessageW(hwnd, REFRESH, 0, 0);
                }
            }
        }
        ResultMessage::Edited { id, result, .. } => {
            let Some(d) = reader.combine.as_mut() else {
                return;
            };
            if !d.pending.as_ref().is_some_and(|(ticket, _)| *ticket == id) {
                return;
            }
            let hwnd = d.hwnd;
            let closing = d.closing;
            d.pending = None;
            d.status = match result {
                Ok(()) => d.label("Copia combinada guardada", "Combined copy saved"),
                Err(error) => {
                    let error = crate::visible_error(error, d.english);
                    if d.english {
                        format!("Could not combine: {error}")
                    } else {
                        format!("No se pudo combinar: {error}")
                    }
                }
            };
            // SAFETY: posts refresh or close; no RefCell borrow is held by the
            // caller (this runs inside Reader::receive).
            unsafe {
                if closing {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                } else {
                    PostMessageW(hwnd, REFRESH, 0, 0);
                }
            }
        }
        ResultMessage::DivideProgress { id, done, total } => {
            let Some(d) = reader.divide.as_mut() else {
                return;
            };
            if !d.pending.as_ref().is_some_and(|(ticket, _)| *ticket == id) {
                return;
            }
            d.status = if d.english {
                format!("Progress: {done}/{total}")
            } else {
                format!("Progreso: {done}/{total}")
            };
            let hwnd = d.hwnd;
            // SAFETY: posts a refresh to the live dialog.
            unsafe {
                PostMessageW(hwnd, REFRESH, 0, 0);
            }
        }
        ResultMessage::DivideDone { id, outcome } => {
            let Some(d) = reader.divide.as_mut() else {
                return;
            };
            if !d.pending.as_ref().is_some_and(|(ticket, _)| *ticket == id) {
                return;
            }
            let hwnd = d.hwnd;
            d.pending = None;
            d.closing = false;
            d.status = describe_divide(d.english, outcome);
            // SAFETY: posts a refresh to the live dialog.
            unsafe {
                PostMessageW(hwnd, REFRESH, 0, 0);
            }
        }
        _ => {}
    }
}

fn describe_divide(english: bool, outcome: Result<DivideOutcome, PdfError>) -> String {
    match outcome {
        Ok(report) => {
            let published = report.published.len();
            let failed = report.failures.len();
            let mut text = if english {
                format!("Published {published} file(s); not created: {failed}")
            } else {
                format!("Publicados {published} archivo(s); no creados: {failed}")
            };
            for (path, reason) in report.failures.iter().take(3) {
                let name = path
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                let reason = if !english && reason == "Cancelled" {
                    "Cancelado"
                } else {
                    reason.as_str()
                };
                let reason = crate::visible_error(reason, english);
                text.push_str(&format!(" | {name}: {reason}"));
            }
            text
        }
        Err(error) => {
            let error = crate::visible_error(error, english);
            if english {
                format!("Could not divide: {error}")
            } else {
                format!("No se pudo dividir: {error}")
            }
        }
    }
}

unsafe fn combine_command(hwnd: H, id: usize, code: usize) {
    match id {
        101 if code == LBN_SELCHANGE => {
            let selection = unsafe { SendMessageW(GetDlgItem(hwnd, 101), LB_GETCURSEL, 0, 0) };
            let selected = if selection >= 0 {
                Some(selection as usize)
            } else {
                None
            };
            let edit_text = APP.with_borrow_mut(|a| {
                let d = a.combine.as_mut()?;
                d.selection = selected;
                let text = selected
                    .and_then(|i| d.entries.get(i))
                    .map(|e| e.range.clone())
                    .unwrap_or_default();
                Some(text)
            });
            if let Some(text) = edit_text
                && let Some(d) = APP.with_borrow(|a| a.combine.as_ref().map(|d| d.edit))
            {
                set_text(d, &text);
            }
        }
        102 if code == BN_CLICKED => {
            let owner = hwnd;
            let paths = pick_pdfs(owner);
            if !paths.is_empty() {
                add_combine_paths(hwnd, paths);
            }
        }
        103 if code == BN_CLICKED => {
            let changed = APP.with_borrow_mut(|a| {
                let d = a.combine.as_mut()?;
                if d.pending.is_some() {
                    return None;
                }
                let index = d.selection?;
                if index < d.entries.len() {
                    d.entries.remove(index);
                    d.selection = if d.entries.is_empty() {
                        None
                    } else {
                        Some(index.min(d.entries.len() - 1))
                    };
                    d.status.clear();
                }
                Some(())
            });
            if changed.is_some() {
                refresh_combine(hwnd);
            }
        }
        104 | 105 if code == BN_CLICKED => {
            let changed = APP.with_borrow_mut(|a| {
                let d = a.combine.as_mut()?;
                if d.pending.is_some() {
                    return None;
                }
                let index = d.selection?;
                let target = if id == 104 {
                    index.checked_sub(1)?
                } else if index + 1 < d.entries.len() {
                    index + 1
                } else {
                    return None;
                };
                d.entries.swap(index, target);
                d.selection = Some(target);
                Some(())
            });
            if changed.is_some() {
                refresh_combine(hwnd);
            }
        }
        106 if code == EN_CHANGE => {}
        107 if code == BN_CLICKED => apply_combine_range(hwnd),
        109 if code == BN_CLICKED => start_combine(hwnd),
        110 if code == BN_CLICKED => {
            // SAFETY: posts WM_CLOSE to self.
            unsafe {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
        _ => {}
    }
}

unsafe fn divide_command(hwnd: H, id: usize, code: usize) {
    match id {
        204 | 205 if code == EN_CHANGE => update_divide(hwnd),
        201..=203 if code == BN_CLICKED => {
            let handles = APP.with_borrow(|a| {
                a.divide
                    .as_ref()
                    .map(|d| (d.radio_range, d.radio_every, d.radio_single))
            });
            if let Some((r0, r1, r2)) = handles {
                set_checked(r0, id == 201);
                set_checked(r1, id == 202);
                set_checked(r2, id == 203);
            }
            update_divide(hwnd);
        }
        206 if code == BN_CLICKED => {
            let english = APP.with_borrow(|a| a.divide.as_ref().is_some_and(|d| d.english));
            if let Some(folder) = pick_folder(hwnd, english) {
                APP.with_borrow_mut(|a| {
                    if let Some(d) = a.divide.as_mut() {
                        d.destination = Some(folder);
                        d.status.clear();
                    }
                });
                update_divide(hwnd);
            }
        }
        210 if code == BN_CLICKED => start_divide(hwnd),
        211 if code == BN_CLICKED => {
            let pending =
                APP.with_borrow(|a| a.divide.as_ref().is_some_and(|d| d.pending.is_some()));
            if pending {
                let handled = APP.with_borrow_mut(|a| {
                    let d = a.divide.as_mut()?;
                    if let Some((_, cancel)) = &d.pending {
                        cancel.cancel();
                    }
                    d.closing = true;
                    d.status = if d.english {
                        "Cancelling…".into()
                    } else {
                        "Cancelando…".into()
                    };
                    Some(())
                });
                if handled.is_some() {
                    update_divide(hwnd);
                }
            } else {
                // SAFETY: posts WM_CLOSE to self.
                unsafe {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
            }
        }
        _ => {}
    }
}

pub unsafe extern "system" fn combine_handle(hwnd: H, id: u32, w: usize, l: H) -> H {
    match id {
        0x0F | 0x0132..=0x0138 | 0x2B => crate::paint_dialog_control(hwnd, id, w, l)
            .unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, id, w, l) }),
        WM_COMMAND => {
            let control_id = w & 0xFFFF;
            let code = (w >> 16) & 0xFFFF;
            // SAFETY: forwards to the dialog command handler.
            unsafe {
                combine_command(hwnd, control_id, code);
            }
            0
        }
        WM_DROPFILES => {
            // SAFETY: HDROP is valid during this message; take_dropped frees it.
            let paths = take_dropped(l);
            add_combine_paths(hwnd, paths);
            0
        }
        REFRESH => {
            refresh_combine(hwnd);
            0
        }
        WM_CLOSE => {
            let action = APP.with_borrow_mut(|a| {
                let d = a.combine.as_mut()?;
                if d.pending.is_some() {
                    if let Some((_, cancel)) = &d.pending {
                        cancel.cancel();
                    }
                    d.closing = true;
                    d.status = d.label("Cancelling…", "Cancelling…");
                    Some(false)
                } else {
                    Some(true)
                }
            });
            match action {
                Some(true) => {
                    // SAFETY: destroys this dialog window.
                    unsafe {
                        DestroyWindow(hwnd);
                    }
                }
                Some(false) => refresh_combine(hwnd),
                None => {
                    // SAFETY: destroys this dialog window.
                    unsafe {
                        DestroyWindow(hwnd);
                    }
                }
            }
            0
        }
        WM_DESTROY => {
            APP.with_borrow_mut(|a| {
                if a.combine.as_ref().is_some_and(|d| d.hwnd == hwnd) {
                    a.combine = None;
                }
            });
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, id, w, l) },
    }
}

pub unsafe extern "system" fn divide_handle(hwnd: H, id: u32, w: usize, l: H) -> H {
    match id {
        0x0F | 0x0132..=0x0138 | 0x2B => {
            if matches!(id, 0x0135 | 0x0138) {
                crate::toolbar::clip_native_button_face(w as H, l);
            }
            crate::paint_dialog_control(hwnd, id, w, l)
                .unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, id, w, l) })
        }
        WM_COMMAND => {
            let control_id = w & 0xFFFF;
            let code = (w >> 16) & 0xFFFF;
            // SAFETY: forwards to the dialog command handler.
            unsafe {
                divide_command(hwnd, control_id, code);
            }
            0
        }
        REFRESH => {
            update_divide(hwnd);
            0
        }
        WM_CLOSE => {
            let (pending, destroy) = APP.with_borrow(|a| {
                a.divide
                    .as_ref()
                    .map_or((false, true), |d| (d.pending.is_some(), d.closing))
            });
            if pending && !destroy {
                let handled = APP.with_borrow_mut(|a| {
                    let d = a.divide.as_mut()?;
                    if let Some((_, cancel)) = &d.pending {
                        cancel.cancel();
                    }
                    d.closing = true;
                    d.status = if d.english {
                        "Cancelling…".into()
                    } else {
                        "Cancelando…".into()
                    };
                    Some(())
                });
                if handled.is_some() {
                    update_divide(hwnd);
                }
            } else {
                // SAFETY: destroys this dialog window.
                unsafe {
                    DestroyWindow(hwnd);
                }
            }
            0
        }
        WM_DESTROY => {
            APP.with_borrow_mut(|a| {
                if a.divide.as_ref().is_some_and(|d| d.hwnd == hwnd) {
                    a.divide = None;
                }
            });
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, id, w, l) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_page_selection_and_rejects_invalid_ranges() {
        assert_eq!(parse_selection("", 3).unwrap(), vec![0, 1, 2]);
        assert_eq!(
            parse_selection("2,1-2", 3).unwrap_err(),
            "Página repetida: 2"
        );
        assert_eq!(parse_selection("1-3,5", 5).unwrap(), vec![0, 1, 2, 4]);
        assert!(parse_selection("4-2", 5).is_err());
        assert!(parse_selection("0", 5).is_err());
        assert!(parse_selection("1-9", 5).is_err());
    }

    #[test]
    fn parses_divide_groups_and_names() {
        let groups = parse_groups("1-2,3-5", 5).unwrap();
        assert_eq!(groups, vec![vec![0, 1], vec![2, 3, 4]]);
        assert!(parse_groups("1-2,2-3", 5).is_err());
        assert!(parse_groups("", 5).is_err());
        assert_eq!(range_name("doc", &[0, 1]), "doc-p1-2.pdf");
        assert_eq!(range_name("doc", &[4]), "doc-p5.pdf");
        let every = groups_for(1, "", 2, 5).unwrap();
        assert_eq!(every, vec![vec![0, 1], vec![2, 3], vec![4]]);
        let single = groups_for(2, "", 0, 3).unwrap();
        assert_eq!(single.len(), 3);
        assert_eq!(
            groups_for(1, "", 0, 5).unwrap_err(),
            "N debe estar entre 1 y 5"
        );
    }
}
