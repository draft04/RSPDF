//! Premium native print dialog with real page preview and spooler progress.

use crate::print::{self, DeviceMetrics, PrintPlan, Scale};
use crate::{APP, PALETTE, chrome, design::metrics::pixels, tools, wide, win::*};
use rspdf::engine::PdfError;
use std::cell::RefCell;
use std::ptr::{null, null_mut};

const TAB: u32 = 0x10000;
const EDIT: u32 = TAB | 0x80;
const COMBO: u32 = 0x0020_0003; // CBS_DROPDOWNLIST | WS_VSCROLL
const CHECK: u32 = 0x10003; // BS_AUTOCHECKBOX | WS_TABSTOP

const PRIMARY: usize = 1;
const SECONDARY: usize = 2;
const PRINTER: usize = 20;
const PROPERTIES: usize = 21;
const PAGES_ALL: usize = 22;
const PAGES_CURRENT: usize = 23;
const PAGES_CUSTOM: usize = 24;
const PAGES_EDIT: usize = 25;
const COPIES: usize = 26;
const PAPER: usize = 27;
const ORIENT_AUTO: usize = 28;
const ORIENT_PORTRAIT: usize = 29;
const ORIENT_LANDSCAPE: usize = 30;
const SCALE_FIT: usize = 31;
const SCALE_ACTUAL: usize = 32;
const SCALE_CUSTOM: usize = 33;
const SCALE_EDIT: usize = 34;
const GRAYSCALE: usize = 35;
const ANNOTATIONS: usize = 36;
const PREVIOUS: usize = 37;
const NEXT: usize = 38;
const REFRESH: usize = 39;

const WIDTH: i32 = 920;
const HEIGHT: i32 = 610;
const PREVIEW_DPI: u32 = 96;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDlgItem(window: H, id: i32) -> H;
    fn IsWindow(window: H) -> i32;
    fn GetWindowTextLengthW(window: H) -> i32;
    fn GetWindow(window: H, command: u32) -> H;
    fn SetTimer(window: H, id: usize, milliseconds: u32, callback: H) -> usize;
    fn KillTimer(window: H, id: usize) -> i32;
}

fn label(en: bool, es: &'static str, english: &'static str) -> &'static str {
    if en { english } else { es }
}

struct Dialog {
    english: bool,
    dpi: i32,
    document_name: String,
    total_pages: u32,
    current_page: u32,
    high_quality: bool,
    auto_landscape: bool,
    printers: Vec<String>,
    printer_index: Option<usize>,
    devmode: Vec<u8>,
    papers: Vec<(u16, String)>,
    paper_index: usize,
    metrics: Option<DeviceMetrics>,
    orientation: usize,
    page_mode: usize,
    scale_mode: usize,
    preview: Option<chrome::PreviewBitmap>,
    preview_page: Option<u32>,
    preview_ticket: Option<crate::tabs::Ticket>,
    preview_index: usize,
    preview_dirty: bool,
    preview_error: bool,
    running: bool,
    cancelling: bool,
    job_ticket: Option<crate::tabs::Ticket>,
    progress: (u32, u32),
    sent: u32,
    outcome: Option<Outcome>,
    error: String,
    pages_message: String,
    valid: bool,
    close_after_done: bool,
    paint_buffer: Option<PaintBuffer>,
}

#[derive(Clone)]
enum Outcome {
    Done(u32),
    Cancelled(u32),
    Failed(u32, String),
}

thread_local! { static DIALOG: RefCell<Option<Dialog>> = const { RefCell::new(None) }; }

fn dpi_of(window: H) -> i32 {
    // SAFETY: live window handle.
    unsafe { GetDpiForWindow(window).max(96) as i32 }
}

fn field_text(window: H, id: usize) -> String {
    // SAFETY: bounded buffer for a live child control.
    unsafe {
        let edit = GetDlgItem(window, id as i32);
        let length = GetWindowTextLengthW(edit).clamp(0, 4096) as usize;
        let mut buffer = vec![0u16; length + 1];
        let count = GetWindowTextW(edit, buffer.as_mut_ptr(), buffer.len() as i32);
        String::from_utf16_lossy(&buffer[..count.max(0) as usize])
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

fn checked(window: H, id: usize) -> bool {
    // SAFETY: BM_GETCHECK reads a live checkbox state.
    unsafe { SendMessageW(GetDlgItem(window, id as i32), 0xF0, 0, 0) != 0 }
}

fn set_checked(window: H, id: usize, value: bool) {
    // SAFETY: BM_SETCHECK writes a live checkbox state.
    unsafe {
        SendMessageW(GetDlgItem(window, id as i32), 0xF1, usize::from(value), 0);
    }
}

fn combo_clear(combo: H) {
    // SAFETY: CB_RESETCONTENT clears a live combo box.
    unsafe {
        SendMessageW(combo, 0x14B, 0, 0);
    }
}

fn combo_add(combo: H, text: &str) {
    // SAFETY: Windows copies the terminated string synchronously.
    unsafe {
        SendMessageW(combo, 0x143, 0, wide(text).as_ptr() as H);
    }
}

fn combo_selected(window: H, id: usize) -> Option<usize> {
    // SAFETY: CB_GETCURSEL returns -1 or a live index.
    let index = unsafe { SendMessageW(GetDlgItem(window, id as i32), 0x147, 0, 0) };
    (index >= 0).then_some(index as usize)
}

fn combo_select(window: H, id: usize, index: usize) {
    // SAFETY: CB_SETCURSEL selects an existing item.
    unsafe {
        SendMessageW(GetDlgItem(window, id as i32), 0x14E, index, 0);
    }
}

fn button(window: H, text: &str, rect: [i32; 4], id: usize) -> H {
    let [x, y, w, h] = rect;
    // SAFETY: dialog owns its child controls.
    unsafe { tools::control(window, "BUTTON", text, TAB, x, y, w, h, id) }
}

fn edit(window: H, text: &str, rect: [i32; 4], id: usize) -> H {
    let [x, y, w, h] = rect;
    // SAFETY: dialog owns its child controls.
    unsafe { tools::control(window, "EDIT", text, EDIT, x, y, w, h, id) }
}

fn combo(window: H, rect: [i32; 4], id: usize) -> H {
    let [x, y, w, h] = rect;
    // SAFETY: dialog owns its child controls.
    unsafe { tools::control(window, "COMBOBOX", "", COMBO, x, y, w, h, id) }
}

fn checkbox(window: H, text: &str, rect: [i32; 4], id: usize) -> H {
    let [x, y, w, h] = rect;
    // SAFETY: dialog owns its child controls.
    let control = unsafe { tools::control(window, "BUTTON", text, CHECK, x, y, w, h, id) };
    crate::toolbar::attach_checkbox(control);
    control
}

fn page_mode_label(en: bool, index: usize) -> &'static str {
    match (en, index) {
        (false, 0) => "Todas las páginas",
        (false, 1) => "Página actual",
        (false, 2) => "Personalizado",
        (true, 0) => "All pages",
        (true, 1) => "Current page",
        _ => "Custom",
    }
}

fn orientation_label(en: bool, index: usize) -> &'static str {
    match (en, index) {
        (false, 0) => "Automática",
        (false, 1) => "Vertical",
        (false, 2) => "Horizontal",
        (true, 0) => "Automatic",
        (true, 1) => "Portrait",
        _ => "Landscape",
    }
}

fn scale_label(en: bool, index: usize) -> &'static str {
    match (en, index) {
        (false, 0) => "Ajustar al papel",
        (false, 1) => "Tamaño real",
        (false, 2) => "Personalizada",
        (true, 0) => "Fit to page",
        (true, 1) => "Actual size",
        _ => "Custom",
    }
}

impl Dialog {
    fn effective_devmode(&self) -> Vec<u8> {
        let mut data = self.devmode.clone();
        let orientation = match self.orientation {
            0 => {
                if self.auto_landscape {
                    print::ORIENT_LANDSCAPE
                } else {
                    print::ORIENT_PORTRAIT
                }
            }
            1 => print::ORIENT_PORTRAIT,
            _ => print::ORIENT_LANDSCAPE,
        };
        let _ = print::set_orientation(&mut data, orientation);
        data
    }

    fn printer_name(&self) -> Option<&str> {
        self.printer_index
            .and_then(|index| self.printers.get(index))
            .map(String::as_str)
    }

    fn reprobe(&mut self) {
        self.metrics = self
            .printer_name()
            .zip(
                print::validate_devmode(&self.devmode)
                    .ok()
                    .map(|()| self.effective_devmode()),
            )
            .and_then(|(name, devmode)| print::probe_device(name, &devmode).ok());
    }
}

fn selection(window: H) -> Result<Vec<u32>, String> {
    let (mode, total, current, english) = DIALOG.with_borrow(|state| {
        let dialog = state.as_ref().expect("dialog state");
        (
            dialog.page_mode,
            dialog.total_pages,
            dialog.current_page,
            dialog.english,
        )
    });
    match mode {
        0 => {
            if total == 0 || total > 10_000 {
                Err(label(
                    english,
                    "No hay páginas para imprimir.",
                    "There are no pages to print.",
                )
                .into())
            } else {
                Ok((0..total).collect())
            }
        }
        1 => {
            if current < total {
                Ok(vec![current])
            } else {
                Err(label(
                    english,
                    "La página actual no es válida.",
                    "The current page is not valid.",
                )
                .into())
            }
        }
        _ => {
            let text = field_text(window, PAGES_EDIT);
            crate::parse_page_range(&text, total).ok_or_else(|| {
                label(
                    english,
                    "Rango no válido. Ejemplo: 1-5, 8, 10-12.",
                    "Invalid range. Example: 1-5, 8, 10-12.",
                )
                .to_owned()
            })
        }
    }
}

fn validation(window: H) -> (bool, String, String, Option<PrintPlan>, Option<usize>) {
    let (
        english,
        printers_empty,
        printer_missing,
        has_metrics,
        printer_name,
        devmode,
        dpi,
        grayscale,
        scale,
    ) = DIALOG.with_borrow(|state| {
        let dialog = state.as_ref().expect("dialog state");
        let printer_name = dialog.printer_name().map(str::to_owned);
        let scale = match dialog.scale_mode {
            0 => Some(Scale::Fit),
            1 => Some(Scale::Actual),
            _ => field_text(window, SCALE_EDIT)
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite() && (10.0..=400.0).contains(value))
                .map(Scale::Custom),
        };
        (
            dialog.english,
            dialog.printers.is_empty(),
            dialog.printer_index.is_none(),
            dialog.metrics.is_some(),
            printer_name,
            dialog.effective_devmode(),
            if dialog.high_quality {
                PrintPlan::STANDARD_DPI
            } else {
                PrintPlan::RESTRICTED_DPI
            },
            checked(window, GRAYSCALE),
            scale,
        )
    });
    if printers_empty {
        return (
            false,
            label(
                english,
                "No hay impresoras instaladas.",
                "No printers are installed.",
            )
            .into(),
            String::new(),
            None,
            None,
        );
    }
    if printer_missing || !has_metrics {
        return (
            false,
            label(
                english,
                "No se pudo configurar la impresora seleccionada.",
                "The selected printer could not be configured.",
            )
            .into(),
            String::new(),
            None,
            None,
        );
    }
    let pages = match selection(window) {
        Ok(pages) => pages,
        Err(message) => return (false, String::new(), message, None, None),
    };
    if !matches!(
        scale,
        Some(Scale::Fit) | Some(Scale::Actual) | Some(Scale::Custom(_))
    ) {
        return (
            false,
            label(
                english,
                "Escala personalizada: 10 a 400 %.",
                "Custom scale: 10 to 400%.",
            )
            .into(),
            String::new(),
            None,
            None,
        );
    }
    let Ok(copies_value) = field_text(window, COPIES).trim().parse::<i16>() else {
        return (
            false,
            label(english, "Copias: 1 a 99.", "Copies: 1 to 99.").into(),
            String::new(),
            None,
            None,
        );
    };
    if !(1..=99).contains(&copies_value) {
        return (
            false,
            label(english, "Copias: 1 a 99.", "Copies: 1 to 99.").into(),
            String::new(),
            None,
            None,
        );
    }
    let Some(printer) = printer_name else {
        return (false, String::new(), String::new(), None, None);
    };
    let mut devmode = devmode;
    if print::set_copies(&mut devmode, copies_value).is_err() {
        return (
            false,
            label(
                english,
                "No se pudo configurar la impresora.",
                "Could not configure the printer.",
            )
            .into(),
            String::new(),
            None,
            None,
        );
    }
    let count = pages.len();
    let pages_message = if english {
        if count == 1 {
            "1 page selected.".into()
        } else {
            format!("{count} pages selected.")
        }
    } else if count == 1 {
        "1 página seleccionada.".into()
    } else {
        format!("{count} páginas seleccionadas.")
    };
    let plan = PrintPlan {
        printer,
        devmode,
        pages,
        dpi,
        grayscale,
        scale: scale.unwrap_or(Scale::Fit),
    };
    let preview_len = DIALOG.with_borrow(|state| state.as_ref().map(|dialog| dialog.preview_index));
    (true, String::new(), pages_message, Some(plan), preview_len)
}

fn sync_controls(window: H) {
    let (valid, error, pages_message, plan, _) = validation(window);
    let (running, cancelling, outcome, english, printer_count) = DIALOG.with_borrow_mut(|state| {
        let dialog = state.as_mut().expect("dialog state");
        dialog.valid = valid;
        dialog.error = error.clone();
        dialog.pages_message = pages_message.clone();
        (
            dialog.running,
            dialog.cancelling,
            dialog.outcome.clone(),
            dialog.english,
            dialog.printers.len(),
        )
    });
    let idle = !running && !cancelling;
    for id in [
        PRINTER,
        PROPERTIES,
        REFRESH,
        PAGES_ALL,
        PAGES_CURRENT,
        PAGES_CUSTOM,
        PAGES_EDIT,
        COPIES,
        PAPER,
        ORIENT_AUTO,
        ORIENT_PORTRAIT,
        ORIENT_LANDSCAPE,
        SCALE_FIT,
        SCALE_ACTUAL,
        SCALE_CUSTOM,
        SCALE_EDIT,
        GRAYSCALE,
        PREVIOUS,
        NEXT,
    ] {
        enable(window, id, idle && printer_count > 0);
    }
    // Disabled controls stay readable; annotations follow the renderer policy.
    enable(window, ANNOTATIONS, false);
    enable(
        window,
        PAGES_EDIT,
        idle && printer_count > 0
            && DIALOG
                .with_borrow(|state| state.as_ref().is_some_and(|dialog| dialog.page_mode == 2)),
    );
    enable(
        window,
        SCALE_EDIT,
        idle && printer_count > 0
            && DIALOG
                .with_borrow(|state| state.as_ref().is_some_and(|dialog| dialog.scale_mode == 2)),
    );
    enable(window, PROPERTIES, idle && printer_count > 0);
    let pages_count = plan.as_ref().map_or(0, |plan| plan.pages.len());
    let index = DIALOG.with_borrow(|state| state.as_ref().map_or(0, |dialog| dialog.preview_index));
    enable(window, PREVIOUS, idle && printer_count > 0 && index > 0);
    enable(
        window,
        NEXT,
        idle && printer_count > 0 && index + 1 < pages_count,
    );
    let (primary, secondary) = match (&outcome, running, cancelling) {
        (_, true, true) => (
            label(english, "Cancelando…", "Cancelling…"),
            label(english, "Cancelando…", "Cancelling…"),
        ),
        (_, true, false) => (
            label(english, "Imprimiendo…", "Printing…"),
            label(english, "Cancelar", "Cancel"),
        ),
        (Some(Outcome::Done(_)), _, _) => (
            label(english, "Imprimir", "Print"),
            label(english, "Cerrar", "Close"),
        ),
        (Some(Outcome::Cancelled(_)), _, _) => (
            label(english, "Imprimir", "Print"),
            label(english, "Cerrar", "Close"),
        ),
        (Some(Outcome::Failed(_, _)), _, _) => (
            label(english, "Imprimir", "Print"),
            label(english, "Cerrar", "Close"),
        ),
        _ => (
            label(english, "Imprimir", "Print"),
            label(english, "Cancelar", "Cancel"),
        ),
    };
    set_text(window, PRIMARY, primary);
    set_text(window, SECONDARY, secondary);
    enable(window, PRIMARY, idle && valid && printer_count > 0);
    enable(window, SECONDARY, !cancelling);
}

fn set_page_mode(window: H, mode: usize) {
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            dialog.page_mode = mode.min(2);
            dialog.preview_index = 0;
            dialog.preview_dirty = true;
            dialog.outcome = None;
        }
    });
    if mode == 1 {
        let current =
            DIALOG.with_borrow(|state| state.as_ref().map_or(0, |dialog| dialog.current_page));
        set_text(window, PAGES_EDIT, &(current + 1).to_string());
    } else if mode == 2 {
        // Keep a useful starting range without blocking further edits.
        let total =
            DIALOG.with_borrow(|state| state.as_ref().map_or(0, |dialog| dialog.total_pages));
        set_text(window, PAGES_EDIT, &format!("1-{}", total.max(1)));
    }
    sync_controls(window);
    // SAFETY: owner-draw buttons need repaint after selection change.
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn set_scale_mode(window: H, mode: usize) {
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            dialog.scale_mode = mode.min(2);
            dialog.outcome = None;
        }
    });
    if mode < 2 {
        // Keep the previous custom value untouched.
        let _ = window;
    }
    sync_controls(window);
    // SAFETY: repaint scale selection and preview.
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn set_orientation(window: H, mode: usize) {
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            dialog.orientation = mode.min(2);
            dialog.outcome = None;
            dialog.reprobe();
        }
    });
    sync_controls(window);
    // SAFETY: repaint orientation selection and preview.
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn paper_label(id: u16, driver_name: &str, english: bool) -> String {
    // DMPAPER values from wingdi.h. Keep unknown and driver-defined forms verbatim.
    let names = match id {
        1 => ("Carta", "Letter"), // DMPAPER_LETTER
        2 => ("Carta pequeña", "Letter Small"),
        3 => ("Tabloide", "Tabloid"),
        4 => ("Libro mayor", "Ledger"),
        5 => ("Legal", "Legal"), // 8.5 x 14 in
        6 => ("Media carta", "Statement"),
        7 => ("Ejecutivo", "Executive"),
        14 => ("Oficio", "Folio"), // DMPAPER_FOLIO, 8.5 x 13 in
        15 => ("Cuarto", "Quarto"),
        47 => ("Sobre de invitación", "Envelope Invite"),
        50 => ("Carta extra", "Letter Extra"),
        51 => ("Legal extra", "Legal Extra"),
        52 => ("Tabloide extra", "Tabloid Extra"),
        54 => ("Carta transversal", "Letter Transverse"),
        56 => ("Carta extra transversal", "Letter Extra Transverse"),
        59 => ("Carta plus", "Letter Plus"),
        75 => ("Carta girada", "Letter Rotated"),
        _ => {
            let envelope = match id {
                19 => "#9",
                20 => "#10",
                21 => "#11",
                22 => "#12",
                23 => "#14",
                27 => "DL",
                28 => "C5",
                29 => "C3",
                30 => "C4",
                31 => "C6",
                32 => "C65",
                33 => "B4",
                34 => "B5",
                35 => "B6",
                36 => "Italy",
                37 => "Monarch",
                38 => "6 3/4",
                91 => "Kaku 2",
                92 => "Kaku 3",
                93 => "Chou 3",
                94 => "Chou 4",
                104 => "Kaku 2",
                105 => "Kaku 3",
                106 => "Chou 3",
                107 => "Chou 4",
                111 | 112 => "You 4",
                116..=125 | 129..=138 => "",
                _ => return driver_name.to_owned(),
            };
            let prefix = label(english, "Sobre", "Envelope");
            let rotated = matches!(id, 104..=107 | 112 | 129..=138);
            let suffix = if rotated {
                label(english, " girado", " Rotated")
            } else {
                ""
            };
            return match id {
                36 if !english => format!("{prefix} italiano"),
                116..=125 => format!("{prefix} PRC {}", id - 115),
                129..=138 => format!("{prefix} PRC {}{suffix}", id - 128),
                _ => format!("{prefix} {envelope}{suffix}"),
            };
        }
    };
    label(english, names.0, names.1).to_owned()
}

fn fill_papers(window: H) {
    let (papers, index, english) = DIALOG.with_borrow(|state| {
        let dialog = state.as_ref().expect("dialog state");
        (dialog.papers.clone(), dialog.paper_index, dialog.english)
    });
    let Ok(combo_handle) = combo_handle(window) else {
        return;
    };
    combo_clear(combo_handle);
    for (id, name) in &papers {
        combo_add(combo_handle, &paper_label(*id, name, english));
    }
    if !papers.is_empty() {
        combo_select(window, PAPER, index.min(papers.len() - 1));
    }
}

fn combo_handle(window: H) -> Result<H, ()> {
    // SAFETY: live child control.
    let handle = unsafe { GetDlgItem(window, PAPER as i32) };
    if handle == 0 { Err(()) } else { Ok(handle) }
}

fn load_printer(window: H, index: usize) {
    let name = DIALOG.with_borrow(|state| {
        state
            .as_ref()
            .and_then(|dialog| dialog.printers.get(index).cloned())
    });
    let Some(name) = name else {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.printer_index = None;
                dialog.devmode.clear();
                dialog.papers.clear();
                dialog.metrics = None;
                dialog.preview_dirty = true;
            }
        });
        sync_controls(window);
        return;
    };
    let loaded = print::default_devmode(&name);
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            dialog.outcome = None;
            match loaded {
                Ok(devmode) => {
                    let papers = print::papers(&name, &devmode);
                    let selected_paper = print::paper_size(&devmode);
                    let paper_index = papers
                        .iter()
                        .position(|(id, _)| *id as i16 == selected_paper)
                        .unwrap_or(0);
                    dialog.printer_index = Some(index);
                    dialog.papers = papers;
                    dialog.paper_index = paper_index;
                    dialog.devmode = devmode;
                    dialog.reprobe();
                }
                Err(ref error) => {
                    eprintln!("PRINTDBG load error {error}");
                    dialog.printer_index = None;
                    dialog.devmode.clear();
                    dialog.papers.clear();
                    dialog.metrics = None;
                }
            }
            dialog.preview_dirty = true;
        }
    });
    fill_papers(window);
    sync_controls(window);
    // SAFETY: repaint dialog with new device metrics.
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn choose_paper(window: H, index: usize) {
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            let Some(id) = dialog.papers.get(index).map(|(id, _)| *id) else {
                return;
            };
            dialog.paper_index = index;
            let _ = print::set_paper(&mut dialog.devmode, id as i16);
            dialog.reprobe();
            dialog.outcome = None;
        }
    });
    sync_controls(window);
    // SAFETY: repaint dialog with updated printable area.
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn open_properties(window: H) {
    let (idle, name, devmode) = DIALOG.with_borrow(|state| {
        let dialog = state.as_ref().expect("dialog state");
        (
            !dialog.running && !dialog.cancelling,
            dialog.printer_name().map(str::to_owned),
            dialog.devmode.clone(),
        )
    });
    if !idle {
        return;
    }
    let Some(name) = name else {
        return;
    };
    // SAFETY: modal driver dialog is owned by this window.
    let result = print::edit_devmode(window, &name, &devmode);
    match result {
        Ok(Some(updated)) => {
            DIALOG.with_borrow_mut(|state| {
                if let Some(dialog) = state.as_mut() {
                    let papers = print::papers(&name, &updated);
                    let selected_paper = print::paper_size(&updated);
                    dialog.paper_index = papers
                        .iter()
                        .position(|(id, _)| *id as i16 == selected_paper)
                        .unwrap_or(0);
                    dialog.papers = papers;
                    dialog.orientation = if print::orientation(&updated) == print::ORIENT_LANDSCAPE
                    {
                        2
                    } else {
                        1
                    };
                    dialog.devmode = updated;
                    dialog.reprobe();
                    dialog.outcome = None;
                    dialog.preview_dirty = true;
                }
            });
            fill_papers(window);
        }
        Ok(None) => {}
        Err(message) => {
            DIALOG.with_borrow_mut(|state| {
                if let Some(dialog) = state.as_mut() {
                    dialog.error = crate::visible_error(message, dialog.english);
                }
            });
        }
    }
    sync_controls(window);
    // SAFETY: repaint dialog after property changes.
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn refresh_printers(window: H) {
    let idle = DIALOG.with_borrow(|state| {
        state
            .as_ref()
            .is_some_and(|dialog| !dialog.running && !dialog.cancelling)
    });
    if !idle {
        return;
    }
    let printers = print::printers();
    let previous = DIALOG.with_borrow(|state| {
        state
            .as_ref()
            .and_then(|dialog| dialog.printer_name().map(str::to_owned))
    });
    let default = print::default_printer();
    let preferred = previous
        .or(default)
        .and_then(|name| printers.iter().position(|item| *item == name))
        .unwrap_or(0);
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            dialog.printers = printers.clone();
            dialog.printer_index = None;
        }
    });
    let Some(handle) = ({
        // SAFETY: live child control.
        let handle = unsafe { GetDlgItem(window, PRINTER as i32) };
        (handle != 0).then_some(handle)
    }) else {
        return;
    };
    combo_clear(handle);
    for printer in &printers {
        combo_add(handle, printer);
    }
    if printers.is_empty() {
        sync_controls(window);
        unsafe {
            InvalidateRect(window, null(), 0);
        }
        return;
    }
    combo_select(window, PRINTER, preferred);
    load_printer(window, preferred);
}

fn preview_page_number(window: H) -> Option<(usize, usize, u32)> {
    let pages = selection(window).ok()?;
    if pages.is_empty() {
        return None;
    }
    let index = DIALOG.with_borrow(|state| state.as_ref().map_or(0, |dialog| dialog.preview_index));
    let index = index.min(pages.len() - 1);
    Some((index, pages.len(), pages[index]))
}

fn request_preview(window: H) {
    let Some((index, _, page)) = preview_page_number(window) else {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.preview = None;
                dialog.preview_page = None;
                dialog.preview_error = false;
                dialog.preview_dirty = false;
            }
        });
        return;
    };
    let (grayscale, running) = DIALOG.with_borrow(|state| {
        let dialog = state.as_ref().expect("dialog state");
        (
            checked(window, GRAYSCALE),
            dialog.running || dialog.cancelling,
        )
    });
    if running {
        return;
    }
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            dialog.preview_index = index;
            dialog.preview_dirty = false;
            dialog.preview_error = false;
            dialog.preview_ticket = None;
        }
    });
    let ticket = APP.with_borrow_mut(|app| app.start_print_preview(page, PREVIEW_DPI, grayscale));
    if ticket.is_some() {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.preview_ticket = ticket;
            }
        });
    }
}

fn poll(window: H) {
    APP.with_borrow_mut(|app| app.receive());
    let mut finished = None;
    let mut progress = None;
    let mut preview_result = None;
    let ticket = DIALOG.with_borrow(|state| state.as_ref().and_then(|dialog| dialog.job_ticket));
    let preview_ticket =
        DIALOG.with_borrow(|state| state.as_ref().and_then(|dialog| dialog.preview_ticket));
    APP.with_borrow_mut(|app| {
        if let Some(job) = app.print_job.as_mut() {
            progress = Some((job.done, job.total));
            if Some(job.ticket) == ticket
                && let Some(result) = job.result.take()
            {
                finished = Some((job.ticket, job.sent, result));
            }
        }
        if let Some(preview) = app.print_preview.as_mut()
            && Some(preview.ticket) == preview_ticket
            && let Some(result) = preview.result.take()
        {
            preview_result = Some((preview.ticket, preview.page, result));
        }
        if finished.is_some() {
            app.print_job = None;
        }
        if preview_result.is_some() {
            app.print_preview = None;
        }
    });
    if let Some((done, total)) = progress {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut()
                && dialog.running
            {
                dialog.progress = (done, total);
            }
        });
    }
    if let Some((_, _, result)) = preview_result {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.preview_ticket = None;
                match result {
                    Ok(frame) => {
                        let stride = frame.width.max(1) as usize * 4;
                        let mut top = vec![0u8; frame.pixels.len()];
                        for (dst, src) in top
                            .chunks_exact_mut(stride)
                            .zip(frame.pixels.chunks_exact(stride).rev())
                        {
                            dst.copy_from_slice(src);
                        }
                        dialog.preview = chrome::PreviewBitmap::from_bgra(
                            frame.width,
                            frame.height,
                            &top,
                            false,
                        );
                        dialog.preview_page = Some(frame.page);
                        dialog.preview_error = dialog.preview.is_none();
                    }
                    Err(PdfError::Cancelled) => {}
                    Err(_) => {
                        dialog.preview = None;
                        dialog.preview_page = None;
                        dialog.preview_error = true;
                    }
                }
            }
        });
    }
    let mut close_now = false;
    if let Some((_, sent, result)) = finished {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.running = false;
                dialog.cancelling = false;
                dialog.job_ticket = None;
                dialog.sent = sent;
                dialog.outcome = Some(match result {
                    Ok(()) => Outcome::Done(sent),
                    Err(PdfError::Cancelled) => Outcome::Cancelled(sent),
                    Err(error) => {
                        let message = crate::visible_error(error, dialog.english);
                        Outcome::Failed(sent, message)
                    }
                });
                close_now = dialog.close_after_done;
            }
        });
        if close_now {
            // SAFETY: the job finished and the dialog can close.
            unsafe {
                DestroyWindow(window);
            }
            return;
        }
        sync_controls(window);
    }
    let (dirty, pending, running) = DIALOG.with_borrow(|state| {
        state.as_ref().map_or((false, false, false), |dialog| {
            (
                dialog.preview_dirty,
                dialog.preview_ticket.is_some(),
                dialog.running || dialog.cancelling,
            )
        })
    });
    if dirty && pending && !running {
        // Cancel the obsolete preview request and start the latest one.
        APP.with_borrow_mut(|app| {
            if let Some(preview) = app.print_preview.take() {
                preview.cancel.cancel();
            }
        });
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.preview_ticket = None;
            }
        });
    }
    if dirty && !running {
        request_preview(window);
    }
    // SAFETY: repaint progress, preview and status.
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn start_print(window: H) {
    let (valid, error, _, plan, _) = validation(window);
    if !valid {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.error = error;
                dialog.outcome = None;
            }
        });
        sync_controls(window);
        unsafe {
            InvalidateRect(window, null(), 0);
        }
        return;
    }
    let Some(plan) = plan else {
        return;
    };
    let started = APP.with_borrow_mut(|app| app.start_print_job(plan));
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            if started {
                dialog.running = true;
                dialog.cancelling = false;
                dialog.outcome = None;
                dialog.error.clear();
                dialog.progress = (0, 0);
                dialog.job_ticket =
                    APP.with_borrow(|app| app.print_job.as_ref().map(|job| job.ticket));
            } else {
                dialog.outcome = Some(Outcome::Failed(
                    0,
                    label(
                        dialog.english,
                        "No se pudo iniciar el trabajo de impresión.",
                        "Could not start the print job.",
                    )
                    .into(),
                ));
            }
        }
    });
    sync_controls(window);
    // SAFETY: repaint progress state.
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn cancel_job() {
    APP.with_borrow_mut(|app| app.cancel_print_job());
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
            // SAFETY: repaint the cancelling state.
            unsafe {
                InvalidateRect(window, null(), 0);
            }
        }
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.close_after_done = true;
            }
        });
        return;
    }
    // SAFETY: dialog owns this window and has no active spooler job.
    unsafe {
        DestroyWindow(window);
    }
}

fn paint_button(item: &DrawItem, dialog: &Dialog) {
    let colors = PALETTE.get();
    let id = item.control as usize;
    let mut buffer = [0u16; 160];
    // SAFETY: bounded buffer for the live button label.
    let len = unsafe { GetWindowTextW(item.window, buffer.as_mut_ptr(), buffer.len() as i32) };
    let text = String::from_utf16_lossy(&buffer[..len.max(0) as usize]);
    let active = if id == PRIMARY {
        dialog.valid && !dialog.running && !dialog.cancelling
    } else if matches!(
        id,
        PAGES_ALL
            | PAGES_CURRENT
            | PAGES_CUSTOM
            | ORIENT_AUTO
            | ORIENT_PORTRAIT
            | ORIENT_LANDSCAPE
            | SCALE_FIT
            | SCALE_ACTUAL
            | SCALE_CUSTOM
    ) {
        match id {
            PAGES_ALL | PAGES_CURRENT | PAGES_CUSTOM => dialog.page_mode == id - PAGES_ALL,
            ORIENT_AUTO | ORIENT_PORTRAIT | ORIENT_LANDSCAPE => {
                dialog.orientation + ORIENT_AUTO == id
            }
            _ => dialog.scale_mode + SCALE_FIT == id,
        }
    } else {
        false
    };
    crate::draw_dialog_button(item, &text, active, colors);
}

fn paint(window: H, dc: H, dialog: &Dialog, preview_info: Option<(usize, usize, u32)>) {
    let dpi = dialog.dpi;
    let px = |value: i32| pixels(value, dpi);
    let colors = PALETTE.get();
    let width = px(WIDTH);
    let height = px(HEIGHT);
    chrome::fill(dc, [0, 0, width, height], colors.surface);
    chrome::label(
        dc,
        [px(20), px(8), px(900), px(28)],
        &dialog.document_name,
        colors.secondary_text,
        0x24,
    );
    // Left column labels.
    chrome::label(
        dc,
        [px(20), px(26), px(300), px(44)],
        label(dialog.english, "Impresora", "Printer"),
        colors.text,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(74), px(300), px(92)],
        label(dialog.english, "Páginas", "Pages"),
        colors.text,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(128), px(470), px(148)],
        if dialog.pages_message.is_empty() {
            label(
                dialog.english,
                "Selecciona las páginas a imprimir.",
                "Choose the pages to print.",
            )
        } else {
            &dialog.pages_message
        },
        colors.secondary_text,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(152), px(100), px(172)],
        label(dialog.english, "Copias", "Copies"),
        colors.text,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(184), px(300), px(202)],
        label(dialog.english, "Tamaño de papel", "Paper size"),
        colors.text,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(240), px(300), px(258)],
        label(dialog.english, "Orientación", "Orientation"),
        colors.text,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(300), px(300), px(318)],
        label(dialog.english, "Escala", "Scale"),
        colors.text,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(390), px(470), px(430)],
        label(
            dialog.english,
            "Las anotaciones y formularios se imprimen tal como aparecen en el estado confirmado del documento. El archivo original no se modifica.",
            "Annotations and forms print as they appear in the document's confirmed state. The original file is not modified.",
        ),
        colors.secondary_text,
        0x10,
    );
    if !dialog.high_quality {
        chrome::label(
            dc,
            [px(20), px(436), px(470), px(456)],
            label(
                dialog.english,
                "Permisos del PDF: calidad de impresión restringida (150 DPI).",
                "PDF permissions: print quality restricted (150 DPI).",
            ),
            colors.secondary_text,
            0x24,
        );
    }
    // Status / validation message.
    let message = if !dialog.error.is_empty() {
        dialog.error.clone()
    } else {
        match &dialog.outcome {
            Some(Outcome::Done(sent)) => {
                if *sent <= 1 {
                    label(
                        dialog.english,
                        "1 página enviada a la impresora.",
                        "1 page sent to the printer.",
                    )
                    .into()
                } else if dialog.english {
                    format!("{sent} pages sent to the printer.")
                } else {
                    format!("{sent} páginas enviadas a la impresora.")
                }
            }
            Some(Outcome::Cancelled(sent)) if *sent > 0 => {
                if dialog.english {
                    format!(
                        "Cancelled after sending {sent} page(s). Already spooled pages cannot be recalled."
                    )
                } else {
                    format!(
                        "Cancelado tras enviar {sent} página(s). Las páginas ya enviadas no se pueden retirar."
                    )
                }
            }
            Some(Outcome::Cancelled(_)) => label(
                dialog.english,
                "Impresión cancelada. No se envió ninguna página.",
                "Printing cancelled. No pages were sent.",
            )
            .into(),
            Some(Outcome::Failed(sent, detail)) => {
                if *sent > 0 {
                    if dialog.english {
                        format!("Could not finish printing ({sent} page(s) sent): {detail}")
                    } else {
                        format!(
                            "No se pudo completar la impresión ({sent} página(s) enviadas): {detail}"
                        )
                    }
                } else if dialog.english {
                    format!("Could not print: {detail}")
                } else {
                    format!("No se pudo imprimir: {detail}")
                }
            }
            None => String::new(),
        }
    };
    let status = if dialog.running {
        let done = dialog.progress.0.clamp(1, dialog.progress.1.max(1));
        if dialog.cancelling {
            label(
                dialog.english,
                "Cancelando el trabajo…",
                "Cancelling the job…",
            )
            .to_owned()
        } else if dialog.english {
            format!("Printing document… Page {done} of {}", dialog.progress.1)
        } else {
            format!(
                "Imprimiendo documento… Página {done} de {}",
                dialog.progress.1
            )
        }
    } else {
        message
    };
    chrome::label(
        dc,
        [px(20), px(462), px(470), px(520)],
        &status,
        colors.secondary_text,
        0x10,
    );
    // Footer status preserves the spooler distinction.
    let footer = if dialog.running {
        label(
            dialog.english,
            "Enviando páginas a la cola de impresión de Windows…",
            "Sending pages to the Windows print queue…",
        )
        .to_owned()
    } else if matches!(dialog.outcome, Some(Outcome::Done(_))) {
        label(
            dialog.english,
            "Trabajo enviado a la impresora. RSPDF no puede confirmar la impresión física.",
            "Job sent to the printer. RSPDF cannot confirm physical printing.",
        )
        .to_owned()
    } else {
        format!(
            "{} {} · {} {}",
            label(dialog.english, "Versión", "Version"),
            env!("CARGO_PKG_VERSION"),
            label(dialog.english, "Calidad", "Quality"),
            if dialog.high_quality {
                "300 DPI"
            } else {
                "150 DPI"
            }
        )
    };
    chrome::label(
        dc,
        [px(20), px(562), px(680), px(590)],
        &footer,
        colors.secondary_text,
        0x24,
    );
    // Preview card.
    let card = [px(490), px(32), px(900), px(552)];
    chrome::rounded(dc, card, colors.panel, px(12));
    chrome::label(
        dc,
        [px(506), px(42), px(884), px(62)],
        label(dialog.english, "Vista previa", "Preview"),
        colors.text,
        0x24,
    );
    let sheet_area = [px(506), px(62), px(884), px(466)];
    if let Some(metrics) = dialog.metrics
        && let Some(preview) = dialog.preview.as_ref()
        && let Some((index, count, page)) = preview_info
    {
        let [preview_width, preview_height] = preview.dimensions();
        let phys_w = f64::from(metrics.physical_width.max(1));
        let phys_h = f64::from(metrics.physical_height.max(1));
        let area_w = f64::from(sheet_area[2] - sheet_area[0]);
        let area_h = f64::from(sheet_area[3] - sheet_area[1]);
        let scale = (area_w / phys_w).min(area_h / phys_h);
        let sheet_w = (phys_w * scale).round().max(1.0) as i32;
        let sheet_h = (phys_h * scale).round().max(1.0) as i32;
        let sheet_x = sheet_area[0] + (sheet_area[2] - sheet_area[0] - sheet_w) / 2;
        let sheet_y = sheet_area[1] + (sheet_area[3] - sheet_area[1] - sheet_h) / 2;
        // White paper is drawn regardless of the application theme.
        chrome::fill(
            dc,
            [sheet_x, sheet_y, sheet_x + sheet_w, sheet_y + sheet_h],
            0x00FF_FFFF,
        );
        for line in [
            [sheet_x, sheet_y, sheet_x + sheet_w, sheet_y + 1],
            [
                sheet_x,
                sheet_y + sheet_h - 1,
                sheet_x + sheet_w,
                sheet_y + sheet_h,
            ],
            [sheet_x, sheet_y, sheet_x + 1, sheet_y + sheet_h],
            [
                sheet_x + sheet_w - 1,
                sheet_y,
                sheet_x + sheet_w,
                sheet_y + sheet_h,
            ],
        ] {
            chrome::fill(dc, line, colors.border);
        }
        let printable_x = sheet_x + (f64::from(metrics.offset_x) * scale).round() as i32;
        let printable_y = sheet_y + (f64::from(metrics.offset_y) * scale).round() as i32;
        let printable_w = (f64::from(metrics.width) * scale).round().max(1.0) as i32;
        let printable_h = (f64::from(metrics.height) * scale).round().max(1.0) as i32;
        for line in [
            [
                printable_x,
                printable_y,
                printable_x + printable_w,
                printable_y + 1,
            ],
            [
                printable_x,
                printable_y + printable_h - 1,
                printable_x + printable_w,
                printable_y + printable_h,
            ],
            [
                printable_x,
                printable_y,
                printable_x + 1,
                printable_y + printable_h,
            ],
            [
                printable_x + printable_w - 1,
                printable_y,
                printable_x + printable_w,
                printable_y + printable_h,
            ],
        ] {
            chrome::fill(dc, line, colors.border);
        }
        let scale_mode = match dialog.scale_mode {
            0 => Some(Scale::Fit),
            1 => Some(Scale::Actual),
            _ => field_text(window, SCALE_EDIT)
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite() && (10.0..=400.0).contains(value))
                .map(Scale::Custom),
        };
        if let Some(scale_mode) = scale_mode
            && let Some(rect) = print::layout_page(
                &metrics,
                preview_width,
                preview_height,
                PREVIEW_DPI,
                scale_mode,
            )
        {
            let target = [
                printable_x + (f64::from(rect[0]) * scale).round() as i32,
                printable_y + (f64::from(rect[1]) * scale).round() as i32,
                printable_x + (f64::from(rect[2]) * scale).round() as i32,
                printable_y + (f64::from(rect[3]) * scale).round() as i32,
            ];
            // Clip to the printable area to represent unintended cropping.
            // SAFETY: dc is this paint DC; SaveDC/RestoreDC restore its state.
            unsafe {
                let saved = SaveDC(dc);
                if saved != 0 {
                    IntersectClipRect(
                        dc,
                        printable_x,
                        printable_y,
                        printable_x + printable_w,
                        printable_y + printable_h,
                    );
                }
                preview.paint(dc, target, 255, false);
                if saved != 0 {
                    RestoreDC(dc, saved);
                }
            }
            if print::is_cropped(&metrics, rect) {
                chrome::label(
                    dc,
                    [px(506), px(470), px(884), px(492)],
                    label(
                        dialog.english,
                        "El contenido excede el área imprimible y se recortará.",
                        "Content exceeds the printable area and will be cropped.",
                    ),
                    colors.secondary_text,
                    0x24,
                );
            }
            let indicator = if dialog.english {
                format!("{} / {} · Page {}", index + 1, count, page + 1)
            } else {
                format!("{} / {} · Página {}", index + 1, count, page + 1)
            };
            chrome::label(
                dc,
                [px(560), px(506), px(832), px(534)],
                &indicator,
                colors.text,
                0x26,
            );
        }
    } else {
        let text = if dialog.preview_error {
            label(
                dialog.english,
                "No se pudo generar la vista previa.",
                "Could not generate the preview.",
            )
        } else {
            label(
                dialog.english,
                "Preparando vista previa…",
                "Preparing preview…",
            )
        };
        chrome::label(dc, sheet_area, text, colors.secondary_text, 0x25);
        if let Some((index, count, page)) = preview_info {
            let indicator = if dialog.english {
                format!("{} / {} · Page {}", index + 1, count, page + 1)
            } else {
                format!("{} / {} · Página {}", index + 1, count, page + 1)
            };
            chrome::label(
                dc,
                [px(560), px(506), px(832), px(534)],
                &indicator,
                colors.text,
                0x26,
            );
        }
    }
}

pub unsafe extern "system" fn handle(window: H, message: u32, w: usize, l: H) -> H {
    match message {
        0x14 => 1,
        0x0F => {
            // SAFETY: paint DC and clip are supplied by Windows for this paint.
            unsafe {
                let mut ps = [0; 9];
                let mut rect = [0; 4];
                let dc = BeginPaint(window, &mut ps);
                GetClientRect(window, &mut rect);
                let mut dirty = rect;
                GetClipBox(dc, &mut dirty);
                let preview_info = preview_page_number(window);
                DIALOG.with_borrow_mut(|state| {
                    if let Some(dialog) = state {
                        let mut buffer = dialog.paint_buffer.take();
                        PaintBuffer::resize(&mut buffer, dc, rect[2], rect[3]);
                        let paint_fn = |dc| {
                            paint(window, dc, dialog, preview_info);
                            true
                        };
                        if buffer
                            .as_ref()
                            .and_then(|buffer| buffer.present(dc, dirty, paint_fn))
                            .is_none()
                        {
                            paint(window, dc, dialog, preview_info);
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
                crate::toolbar::clip_native_button_face(w as H, l);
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
                (PRIMARY, 0) => {
                    let running = DIALOG.with_borrow(|state| {
                        state
                            .as_ref()
                            .is_some_and(|dialog| dialog.running || dialog.cancelling)
                    });
                    if !running {
                        start_print(window);
                    }
                }
                (SECONDARY, 0) => {
                    let running = DIALOG
                        .with_borrow(|state| state.as_ref().is_some_and(|dialog| dialog.running));
                    if running {
                        cancel_job();
                        DIALOG.with_borrow_mut(|state| {
                            if let Some(dialog) = state.as_mut() {
                                dialog.cancelling = true;
                            }
                        });
                        sync_controls(window);
                        unsafe {
                            InvalidateRect(window, null(), 0);
                        }
                    } else {
                        // SAFETY: closes the dialog without an active job.
                        unsafe {
                            DestroyWindow(window);
                        }
                    }
                }
                (PRINTER, 1) => {
                    if let Some(index) = combo_selected(window, PRINTER) {
                        load_printer(window, index);
                    }
                }
                (PROPERTIES, 0) => open_properties(window),
                (REFRESH, 0) => refresh_printers(window),
                (PAPER, 1) => {
                    if let Some(index) = combo_selected(window, PAPER) {
                        choose_paper(window, index);
                    }
                }
                (PAGES_ALL, 0) => set_page_mode(window, 0),
                (PAGES_CURRENT, 0) => set_page_mode(window, 1),
                (PAGES_CUSTOM, 0) => set_page_mode(window, 2),
                (PAGES_EDIT, 0x300) => {
                    let idle = DIALOG.with_borrow(|state| {
                        state
                            .as_ref()
                            .is_some_and(|dialog| !dialog.running && !dialog.cancelling)
                    });
                    if idle {
                        DIALOG.with_borrow_mut(|state| {
                            if let Some(dialog) = state.as_mut() {
                                dialog.preview_index = 0;
                                dialog.preview_dirty = true;
                                dialog.outcome = None;
                            }
                        });
                        sync_controls(window);
                        unsafe {
                            InvalidateRect(window, null(), 0);
                        }
                    }
                }
                (COPIES, 0x300) => {
                    DIALOG.with_borrow_mut(|state| {
                        if let Some(dialog) = state.as_mut() {
                            dialog.outcome = None;
                        }
                    });
                    sync_controls(window);
                }
                (ORIENT_AUTO, 0) => set_orientation(window, 0),
                (ORIENT_PORTRAIT, 0) => set_orientation(window, 1),
                (ORIENT_LANDSCAPE, 0) => set_orientation(window, 2),
                (SCALE_FIT, 0) => set_scale_mode(window, 0),
                (SCALE_ACTUAL, 0) => set_scale_mode(window, 1),
                (SCALE_CUSTOM, 0) => set_scale_mode(window, 2),
                (SCALE_EDIT, 0x300) => {
                    DIALOG.with_borrow_mut(|state| {
                        if let Some(dialog) = state.as_mut() {
                            dialog.outcome = None;
                        }
                    });
                    sync_controls(window);
                    unsafe {
                        InvalidateRect(window, null(), 0);
                    }
                }
                (GRAYSCALE, 0) | (ANNOTATIONS, 0) => {
                    DIALOG.with_borrow_mut(|state| {
                        if let Some(dialog) = state.as_mut() {
                            dialog.preview_dirty = true;
                            dialog.outcome = None;
                        }
                    });
                    sync_controls(window);
                    unsafe {
                        InvalidateRect(window, null(), 0);
                    }
                }
                (PREVIOUS, 0) | (NEXT, 0) => {
                    let Ok(pages) = selection(window) else {
                        return 0;
                    };
                    if pages.is_empty() {
                        return 0;
                    }
                    DIALOG.with_borrow_mut(|state| {
                        if let Some(dialog) = state.as_mut() {
                            if id == PREVIOUS {
                                dialog.preview_index = dialog.preview_index.saturating_sub(1);
                            } else {
                                dialog.preview_index =
                                    (dialog.preview_index + 1).min(pages.len() - 1);
                            }
                            dialog.preview_dirty = true;
                            dialog.outcome = None;
                        }
                    });
                    sync_controls(window);
                    unsafe {
                        InvalidateRect(window, null(), 0);
                    }
                }
                _ => {}
            }
            0
        }
        0x113 => {
            poll(window);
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
                let [left, top, right, bottom] = *(l as *const [i32; 4]);
                SetWindowPos(window, 0, left, top, right - left, bottom - top, 0x14);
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
            request_close(window);
            0
        }
        0x0002 => {
            // SAFETY: release timer and dialog state; pending worker replies are ignored.
            unsafe {
                KillTimer(window, 1);
                DIALOG.with_borrow_mut(|state| {
                    if let Some(dialog) = state.take()
                        && dialog.running
                    {
                        APP.with_borrow_mut(|app| app.cancel_print_job());
                    }
                });
                APP.with_borrow_mut(|app| {
                    if let Some(preview) = app.print_preview.take() {
                        preview.cancel.cancel();
                    }
                });
            }
            0
        }
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}

pub fn open(owner: H) -> bool {
    let Some((
        english,
        effective,
        colors,
        document_name,
        total_pages,
        current_page,
        high_quality,
        auto_landscape,
    )) = APP.with_borrow(|app| {
        if app.showing_home() || !app.native || !app.capabilities.print {
            return None;
        }
        if app.pending_edit.is_some() || app.pending {
            return None;
        }
        let frame = app.frame.as_ref()?;
        let path = app.tabs.path()?.to_path_buf();
        let name = path.file_name().map_or_else(
            || "documento.pdf".into(),
            |name| name.to_string_lossy().into_owned(),
        );
        let (w, h) = app.document_size(frame);
        Some((
            app.english,
            app.effective,
            app.colors,
            name,
            frame.count,
            app.view.page.min(frame.count.saturating_sub(1)),
            app.capabilities.print_high_quality,
            w > h,
        ))
    })
    else {
        return false;
    };
    let style = 0x82C8_0000;
    let bounds = fit_window(owner, style, 0, WIDTH, HEIGHT, None);
    let title = label(english, "Imprimir", "Print");
    // SAFETY: class registered at startup; modal loop owns focus.
    unsafe {
        let window = app_popup(owner, "RSPDFPrint", title, style, bounds, null_mut());
        if window == 0 {
            return false;
        }
        DIALOG.with_borrow_mut(|state| {
            *state = Some(Dialog {
                english,
                dpi: dpi_of(window),
                document_name,
                total_pages,
                current_page,
                high_quality,
                auto_landscape,
                printers: Vec::new(),
                printer_index: None,
                devmode: Vec::new(),
                papers: Vec::new(),
                paper_index: 0,
                metrics: None,
                orientation: 0,
                page_mode: 0,
                scale_mode: 0,
                preview: None,
                preview_page: None,
                preview_ticket: None,
                preview_index: 0,
                preview_dirty: true,
                preview_error: false,
                running: false,
                cancelling: false,
                job_ticket: None,
                progress: (0, 0),
                sent: 0,
                outcome: None,
                error: String::new(),
                pages_message: String::new(),
                valid: false,
                close_after_done: false,
                paint_buffer: None,
            });
        });
        combo(window, [20, 44, 250, 200], PRINTER);
        button(
            window,
            label(english, "Propiedades", "Properties"),
            [278, 44, 100, 28],
            PROPERTIES,
        );
        button(
            window,
            label(english, "Actualizar", "Refresh"),
            [386, 44, 84, 28],
            REFRESH,
        );
        for (index, id) in [PAGES_ALL, PAGES_CURRENT, PAGES_CUSTOM]
            .into_iter()
            .enumerate()
        {
            button(
                window,
                page_mode_label(english, index),
                [20 + index as i32 * 106, 96, 100, 28],
                id,
            );
        }
        edit(window, "", [336, 96, 134, 24], PAGES_EDIT);
        edit(window, "1", [110, 146, 64, 24], COPIES);
        combo(window, [20, 202, 280, 200], PAPER);
        for (index, id) in [ORIENT_AUTO, ORIENT_PORTRAIT, ORIENT_LANDSCAPE]
            .into_iter()
            .enumerate()
        {
            button(
                window,
                orientation_label(english, index),
                [20 + index as i32 * 100, 258, 96, 28],
                id,
            );
        }
        for (index, id) in [SCALE_FIT, SCALE_ACTUAL, SCALE_CUSTOM]
            .into_iter()
            .enumerate()
        {
            let x = match index {
                0 => 20,
                1 => 142,
                _ => 258,
            };
            let w = match index {
                0 => 114,
                1 => 108,
                _ => 108,
            };
            button(window, scale_label(english, index), [x, 318, w, 28], id);
        }
        edit(window, "100", [374, 318, 62, 24], SCALE_EDIT);
        checkbox(
            window,
            label(english, "Escala de grises", "Grayscale"),
            [20, 358, 180, 24],
            GRAYSCALE,
        );
        checkbox(
            window,
            label(english, "Imprimir anotaciones", "Print annotations"),
            [220, 358, 240, 24],
            ANNOTATIONS,
        );
        set_checked(window, ANNOTATIONS, true);
        button(window, "‹", [508, 502, 40, 30], PREVIOUS);
        button(window, "›", [844, 502, 40, 30], NEXT);
        button(
            window,
            label(english, "Cancelar", "Cancel"),
            [700, 556, 96, 34],
            SECONDARY,
        );
        button(
            window,
            label(english, "Imprimir", "Print"),
            [804, 556, 96, 34],
            PRIMARY,
        );
        // Enumerate real printers and select the system default when present.
        let printers = print::printers();
        let default = print::default_printer();
        let preferred = default
            .and_then(|name| printers.iter().position(|item| *item == name))
            .unwrap_or(0);
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.printers = printers.clone();
            }
        });
        let combo_handle = GetDlgItem(window, PRINTER as i32);
        if combo_handle != 0 {
            combo_clear(combo_handle);
            for printer in &printers {
                combo_add(combo_handle, printer);
            }
        }
        if !printers.is_empty() {
            combo_select(window, PRINTER, preferred);
            load_printer(window, preferred);
        } else {
            sync_controls(window);
        }
        sync_controls(window);
        crate::theme::caption(window, effective, colors);
        EnableWindow(owner, 0);
        ShowWindow(window, 5);
        SetTimer(window, 1, 80, 0);
        let mut msg = Msg::default();
        while IsWindow(window) != 0 {
            let received = GetMessageW(&mut msg, 0, 0, 0);
            if received <= 0 {
                if received == 0 {
                    PostQuitMessage(msg.w as i32);
                }
                if IsWindow(window) != 0 {
                    DestroyWindow(window);
                }
                break;
            }
            if msg.id == 0x100
                && msg.w == 27
                && (msg.window == window || IsChild(window, msg.window) != 0)
            {
                request_close(window);
            } else if IsDialogMessageW(window, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
        true
    }
}
