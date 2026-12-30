use crate::{
    APP, OCR_ERROR, OCR_LAYER, OCR_PAGES, OCR_PROGRESS, OCR_RUNNING, PALETTE, chrome,
    design::metrics::pixels, tools, wide, win::*,
};
use crate::{GetDlgItem, GetWindowTextLengthW, IsWindow};
use std::{
    cell::RefCell,
    fs,
    path::PathBuf,
    process::{Command, Stdio},
    ptr::{null, null_mut},
};

const TAB: u32 = 0x10000;
const EDIT: u32 = TAB | 0x80;
const PRIMARY: usize = 1;
const SECONDARY: usize = 2;
const COPY: usize = 3;
const EXPORT: usize = 4;
const LANG_ES: usize = 20;
const LANG_EN: usize = 21;
const PAGE_MODE: usize = 60;
const PAGE_FIRST: usize = 61;
const PAGE_LAST: usize = 62;
const PAGE_LIST: usize = 65;
const RESULTS: usize = 80;
const PAGE_OPTION: usize = 120;
const WIDTH: i32 = 840;
const HEIGHT: i32 = 600;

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

fn language_name(en: bool, index: usize) -> &'static str {
    match (en, index) {
        (false, 0) => "Español",
        (false, _) => "English",
        (true, 0) => "Spanish",
        _ => "English",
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

fn control(window: H, class: &str, text: &str, style: u32, rect: [i32; 4], id: usize) -> H {
    let [x, y, w, h] = rect;
    // SAFETY: dialog owns its child controls.
    unsafe { tools::control(window, class, text, style, x, y, w, h, id) }
}

fn button(window: H, text: &str, rect: [i32; 4], id: usize) -> H {
    control(window, "BUTTON", text, TAB, rect, id)
}

fn edit(window: H, text: &str, rect: [i32; 4], id: usize) -> H {
    control(window, "EDIT", text, EDIT, rect, id)
}

struct Dialog {
    english: bool,
    dpi: i32,
    source: PathBuf,
    total: u32,
    current: u32,
    installed: [bool; 2],
    language: usize,
    running: bool,
    cancelling: bool,
    phase: u8,
    progress: Option<(u32, u32)>,
    result_ready: bool,
    layer_ready: bool,
    saving: Option<PathBuf>,
    status: String,
    outcome_ok: bool,
    paint_buffer: Option<PaintBuffer>,
}

thread_local! { static DIALOG: RefCell<Option<Dialog>> = const { RefCell::new(None) }; }

fn detect_languages() -> [bool; 2] {
    let Ok(helper) = crate::ocr_helper::materialize() else {
        return [false, false];
    };
    let Ok(powershell) = crate::ocr_helper::powershell() else {
        return [false, false];
    };
    let child = match Command::new(powershell)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(helper.script())
        .arg("-ListLanguages")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return [false, false],
    };
    let output = match child.wait_with_output() {
        Ok(output) => output,
        Err(_) => return [false, false],
    };
    let text = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
    let es = text.lines().any(|line| line.trim().starts_with("es-"));
    let en = text.lines().any(|line| line.trim().starts_with("en-"));
    [es, en]
}

fn pages(window: H) -> Option<Vec<u32>> {
    DIALOG.with_borrow(|state| {
        let dialog = state.as_ref()?;
        let page = |value: &str| {
            let one = value.trim().parse::<u32>().ok()?;
            (1..=dialog.total).contains(&one).then(|| one - 1)
        };
        let mut selected = match choice(window, PAGE_MODE) {
            0 if dialog.total <= 1_000 => (0..dialog.total).collect(),
            1 if dialog.current < dialog.total => vec![dialog.current],
            2 => vec![page(&field(window, PAGE_FIRST))?],
            3 => {
                let start = page(&field(window, PAGE_FIRST))?;
                let end = page(&field(window, PAGE_LAST))?;
                if end < start || end - start >= 1_000 {
                    return None;
                }
                (start..=end).collect()
            }
            4 => field(window, PAGE_LIST)
                .split(',')
                .map(page)
                .collect::<Option<Vec<_>>>()?,
            _ => return None,
        };
        selected.sort_unstable();
        selected.dedup();
        (!selected.is_empty()).then_some(selected)
    })
}

fn sync_page_visibility(window: H) {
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

fn results_text(pages: &[crate::reader_worker::OcrPage], en: bool) -> String {
    let mut out = String::new();
    for page in pages {
        out.push_str(&format!(
            "=== {} {} ===\r\n{}\r\n\r\n",
            label(en, "Página", "Page"),
            page.page + 1,
            page.text.replace('\n', "\r\n")
        ));
    }
    out
}

fn refresh_controls(window: H) {
    DIALOG.with_borrow(|state| {
        let Some(dialog) = state else {
            return;
        };
        let idle = !dialog.running;
        enable(window, LANG_ES, idle && dialog.installed[0]);
        enable(window, LANG_EN, idle && dialog.installed[1]);
        enable(window, PAGE_MODE, idle);
        enable(window, COPY, idle && dialog.result_ready);
        enable(window, EXPORT, idle && dialog.result_ready);
        let primary = if dialog.layer_ready {
            label(dialog.english, "Guardar copia PDF", "Save PDF copy")
        } else if dialog.result_ready {
            label(
                dialog.english,
                "Crear PDF buscable",
                "Create searchable PDF",
            )
        } else {
            label(dialog.english, "Reconocer texto", "Recognize text")
        };
        let (secondary, secondary_enabled) = if dialog.running {
            if dialog.phase == 3 {
                (label(dialog.english, "Guardando…", "Saving…"), false)
            } else if dialog.cancelling {
                (label(dialog.english, "Cancelando…", "Cancelling…"), false)
            } else {
                (label(dialog.english, "Cancelar", "Cancel"), true)
            }
        } else {
            (label(dialog.english, "Cerrar", "Close"), true)
        };
        set_text(window, PRIMARY, primary);
        set_text(window, SECONDARY, secondary);
        enable(
            window,
            PRIMARY,
            idle && (dialog.installed[0] || dialog.installed[1]),
        );
        enable(window, SECONDARY, secondary_enabled);
    });
}

fn choose_language(window: H, index: usize) {
    DIALOG.with_borrow_mut(|state| {
        let Some(dialog) = state.as_mut() else {
            return;
        };
        if !dialog.running && dialog.installed[index] {
            dialog.language = index;
            dialog.status = label(
                dialog.english,
                "Idioma listo. Elige páginas y pulsa Reconocer texto.",
                "Language ready. Choose pages and press Recognize text.",
            )
            .into();
        }
    });
    refresh_controls(window);
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn show_menu(window: H, id: usize, names: &[&'static str]) {
    let current = choice(window, id);
    let entries: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(index, &name)| (PAGE_OPTION + index, name, true, current == index))
        .collect();
    // SAFETY: live child button of this dialog.
    let button = unsafe { GetDlgItem(window, id as i32) };
    crate::overflow::show(window, button, &entries);
}

fn start_ocr(window: H) {
    let Some(selected) = pages(window) else {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.status = label(
                    dialog.english,
                    "Selecciona páginas válidas (1 a 1 000 por operación).",
                    "Choose valid pages (1 to 1,000 per operation).",
                )
                .into();
                dialog.outcome_ok = false;
            }
        });
        unsafe {
            InvalidateRect(window, null(), 0);
        }
        return;
    };
    let (language, english) = DIALOG
        .with_borrow(|state| {
            let dialog = state.as_ref()?;
            Some((dialog.language, dialog.english))
        })
        .unwrap_or((0, false));
    if !DIALOG.with_borrow(|state| {
        state
            .as_ref()
            .is_some_and(|dialog| dialog.installed[dialog.language])
    }) {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.status = label(
                    english,
                    "El idioma OCR no está instalado en Windows.",
                    "The OCR language is not installed in Windows.",
                )
                .into();
                dialog.outcome_ok = false;
            }
        });
        unsafe {
            InvalidateRect(window, null(), 0);
        }
        return;
    }
    OCR_PAGES.with(|slot| slot.borrow_mut().clear());
    OCR_ERROR.with(|slot| *slot.borrow_mut() = None);
    OCR_LAYER.with(|slot| *slot.borrow_mut() = None);
    OCR_PROGRESS.with(|slot| *slot.borrow_mut() = None);
    let lang = if language == 0 { "es-ES" } else { "en-US" };
    APP.with_borrow_mut(|app| app.start_ocr(selected, lang));
    let running = OCR_RUNNING.with(|slot| *slot.borrow());
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            dialog.running = running;
            dialog.cancelling = false;
            dialog.phase = u8::from(running);
            dialog.progress = None;
            dialog.result_ready = false;
            dialog.layer_ready = false;
            dialog.outcome_ok = false;
            dialog.status = if running {
                label(
                    dialog.english,
                    "Reconociendo texto con Windows OCR…",
                    "Recognizing text with Windows OCR…",
                )
                .into()
            } else {
                label(
                    dialog.english,
                    "No se pudo iniciar el OCR.",
                    "Could not start OCR.",
                )
                .into()
            };
        }
    });
    if running {
        unsafe {
            SetTimer(window, 1, 80, 0);
        }
    }
    refresh_controls(window);
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn start_layer(window: H) {
    OCR_LAYER.with(|slot| *slot.borrow_mut() = None);
    OCR_ERROR.with(|slot| *slot.borrow_mut() = None);
    APP.with_borrow_mut(|app| app.apply_ocr_layer_now());
    let running = OCR_RUNNING.with(|slot| *slot.borrow());
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            dialog.running = running;
            dialog.cancelling = false;
            dialog.phase = if running { 2 } else { dialog.phase };
            dialog.outcome_ok = false;
            dialog.status = if running {
                label(
                    dialog.english,
                    "Añadiendo capa de texto invisible…",
                    "Adding invisible text layer…",
                )
                .into()
            } else {
                label(
                    dialog.english,
                    "No se pudo crear la capa OCR.",
                    "Could not create the OCR layer.",
                )
                .into()
            };
        }
    });
    if running {
        unsafe {
            SetTimer(window, 1, 80, 0);
        }
    }
    refresh_controls(window);
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn save_pdf_copy(window: H) {
    let info = DIALOG.with_borrow(|state| {
        let dialog = state.as_ref()?;
        let stem = dialog
            .source
            .file_stem()
            .map_or_else(|| "documento".into(), |s| s.to_string_lossy().into_owned());
        Some((
            dialog.english,
            dialog.source.clone(),
            format!("{stem}-buscable.pdf"),
        ))
    });
    let Some((english, source, name)) = info else {
        return;
    };
    let Some(destination) = crate::choose_pdf_save_path(window, english, &name, source.parent())
    else {
        return;
    };
    let same = destination == source
        || destination.canonicalize().ok().is_some_and(|target| {
            target == source.canonicalize().unwrap_or_else(|_| source.clone())
        });
    if same {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.status = label(
                    dialog.english,
                    "Elige un destino distinto del PDF original.",
                    "Choose a destination different from the original PDF.",
                )
                .into();
                dialog.outcome_ok = false;
            }
        });
        unsafe {
            InvalidateRect(window, null(), 0);
        }
        return;
    }
    APP.with_borrow_mut(|app| app.save_reader_as_to(destination.clone()));
    let ok = APP.with_borrow(|app| app.pending_edit.is_some());
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            dialog.running = ok;
            dialog.phase = if ok { 3 } else { dialog.phase };
            dialog.saving = ok.then_some(destination);
            dialog.cancelling = false;
            dialog.outcome_ok = false;
            dialog.status =
                label(dialog.english, "Guardando copia PDF…", "Saving PDF copy…").into();
        }
    });
    if ok {
        unsafe {
            SetTimer(window, 1, 80, 0);
        }
    }
    refresh_controls(window);
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn cancel_work(window: H) {
    let phase = DIALOG.with_borrow(|state| state.as_ref().map(|dialog| dialog.phase).unwrap_or(0));
    if !matches!(phase, 1 | 2) {
        return;
    }
    APP.with_borrow_mut(|app| app.cancel_ocr());
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            dialog.cancelling = true;
            dialog.status = label(
                dialog.english,
                "Cancelando OCR… se espera a la página actual.",
                "Cancelling OCR… waiting for the current page.",
            )
            .into();
        }
    });
    refresh_controls(window);
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn poll(window: H) {
    APP.with_borrow_mut(|app| app.receive());
    let running = OCR_RUNNING.with(|slot| *slot.borrow());
    let progress = OCR_PROGRESS.with(|slot| *slot.borrow());
    let error = OCR_ERROR.with(|slot| slot.borrow().clone());
    let layer = OCR_LAYER.with(|slot| slot.borrow().clone());
    let pages = OCR_PAGES.with(|slot| slot.borrow().clone());
    let mut close_after_save = false;
    DIALOG.with_borrow_mut(|state| {
        let Some(dialog) = state.as_mut() else { return; };
        if !dialog.running {
            return;
        }
        dialog.progress = progress;
        if running {
            return;
        }
        dialog.running = false;
        dialog.cancelling = false;
        // SAFETY: one-shot timer no longer needed while idle.
        unsafe { KillTimer(window, 1); }
        match dialog.phase {
            1 => {
                if let Some(error) = error {
                    if error == "cancelled" {
                        dialog.status = label(dialog.english, "OCR cancelado. No se modificó el documento.", "OCR cancelled. The document was not modified.").into();
                    } else {
                        let error = crate::visible_error(error, dialog.english);
                        dialog.status = format!("{}: {error}", label(dialog.english, "El OCR falló", "OCR failed"));
                    }
                    set_text(window, RESULTS, "");
                    dialog.outcome_ok = false;
                } else {
                    dialog.result_ready = true;
                    let text = results_text(&pages, dialog.english);
                    set_text(window, RESULTS, &text);
                    let pages_done = pages.len();
                    dialog.status = if pages_done == 0 {
                        label(dialog.english, "OCR terminado sin texto reconocido.", "OCR finished with no recognized text.").into()
                    } else if dialog.english {
                        format!("OCR finished: {pages_done} pages. Review the text or create a searchable PDF.")
                    } else {
                        format!("OCR finalizado: {pages_done} páginas. Revisa el texto o crea un PDF buscable.")
                    };
                    dialog.outcome_ok = true;
                    dialog.layer_ready = false;
                }
            }
            2 => match layer {
                Some(Ok((added, skipped, omitted, unrepresentable))) => {
                    dialog.layer_ready = true;
                    dialog.outcome_ok = true;
                    let mut status = if dialog.english {
                        format!("Searchable layer applied: {added} pages ({skipped} skipped).")
                    } else {
                        format!("Capa buscable aplicada: {added} páginas ({skipped} omitidas).")
                    };
                    if !omitted.is_empty() {
                        let details: Vec<String> = omitted
                            .iter()
                            .map(|(page, reason)| {
                                let reason = match (dialog.english, *reason) {
                                    (true, 0) => "already has text",
                                    (false, 0) => "ya tiene texto",
                                    (true, 1) => "no recognized words",
                                    (false, 1) => "sin palabras reconocidas",
                                    (true, _) => "characters outside WinAnsi",
                                    (false, _) => "caracteres fuera de WinAnsi",
                                };
                                if dialog.english {
                                    format!("page {page} ({reason})")
                                } else {
                                    format!("página {page} ({reason})")
                                }
                            })
                            .collect();
                        status.push_str(&if dialog.english {
                            format!(" Omitted: {}.", details.join(", "))
                        } else {
                            format!(" Omitidas: {}.", details.join(", "))
                        });
                    }
                    if unrepresentable > 0 {
                        status.push_str(&if dialog.english {
                            format!(
                                " {unrepresentable} word(s) were not added: characters outside WinAnsi. TXT keeps the full Unicode text."
                            )
                        } else {
                            format!(
                                " {unrepresentable} palabra(s) no se añadieron: caracteres fuera de WinAnsi. El TXT conserva todo el Unicode."
                            )
                        });
                    }
                    status.push_str(if dialog.english {
                        " You can save a PDF copy."
                    } else {
                        " Puedes guardar una copia PDF."
                    });
                    dialog.status = status;
                }
                Some(Err(error)) if error == "cancelled" => {
                    dialog.status = label(dialog.english, "Capa OCR cancelada. No se cambió el PDF.", "OCR layer cancelled. The PDF was not changed.").into();
                    dialog.outcome_ok = false;
                }
                Some(Err(error)) => {
                    let error = crate::visible_error(error, dialog.english);
                    dialog.status = format!("{}: {error}", label(dialog.english, "No se pudo crear la capa OCR", "Could not create the OCR layer"));
                    dialog.outcome_ok = false;
                }
                None => {
                    dialog.status = label(dialog.english, "No se pudo crear la capa OCR.", "Could not create the OCR layer.").into();
                    dialog.outcome_ok = false;
                }
            },
            3 => {
                let saved = dialog.saving.as_ref().is_some_and(|dest| dest.exists() && fs::metadata(dest).is_ok_and(|m| m.len() > 0))
                    && APP.with_borrow(|app| app.pending_edit.is_none());
                if saved {
                    let name = dialog.saving.as_ref().and_then(|p| p.file_name()).map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    APP.with_borrow_mut(|app| {
                        app.home_notice = Some(if app.english {
                            format!("Searchable PDF copy saved: {name}")
                        } else {
                            format!("Copia PDF buscable guardada: {name}")
                        });
                    });
                    close_after_save = true;
                } else if APP.with_borrow(|app| app.pending_edit.is_none()) {
                    dialog.status = label(dialog.english, "No se pudo guardar la copia PDF.", "Could not save the PDF copy.").into();
                    dialog.saving = None;
                    dialog.outcome_ok = false;
                }
            }
            _ => {}
        }
    });
    if close_after_save {
        // SAFETY: modal dialog finishes cleanly after saving.
        unsafe {
            DestroyWindow(window);
        }
        return;
    }
    refresh_controls(window);
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn close_request(window: H) {
    let (running, phase) = DIALOG.with_borrow(|state| {
        state
            .as_ref()
            .map_or((false, 0), |dialog| (dialog.running, dialog.phase))
    });
    if running && matches!(phase, 1 | 2) {
        cancel_work(window);
        return;
    }
    if running && phase == 3 {
        return;
    }
    // SAFETY: close modal dialog.
    unsafe {
        DestroyWindow(window);
    }
}

fn paint_button(item: &DrawItem, dialog: &Dialog) {
    let colors = PALETTE.get();
    let px = |v| pixels(v, dpi_of(item.window));
    let id = item.control as usize;
    let text = {
        let mut buf = [0u16; 160];
        // SAFETY: bounded buffer for the live button label.
        let len = unsafe { GetWindowTextW(item.window, buf.as_mut_ptr(), buf.len() as i32) };
        String::from_utf16_lossy(&buf[..len.max(0) as usize])
    };
    if id == LANG_ES || id == LANG_EN {
        let index = id - LANG_ES;
        let available = dialog.installed[index];
        let selected = dialog.language == index;
        let active = !dialog.running && available;
        let hot = item.state & 1 != 0;
        let bg = if selected || (active && hot) {
            colors.selection
        } else {
            colors.panel
        };
        chrome::fill(item.dc, item.rect, colors.surface);
        chrome::rounded(item.dc, item.rect, bg, px(10));
        let text = if available {
            language_name(dialog.english, index).to_owned()
        } else if dialog.english {
            format!("{} (not installed)", language_name(dialog.english, index))
        } else {
            format!("{} (no instalado)", language_name(dialog.english, index))
        };
        let ink = if selected {
            colors.selection_text
        } else if !available {
            colors.secondary_text
        } else {
            colors.text
        };
        chrome::label(
            item.dc,
            [
                item.rect[0] + px(4),
                item.rect[1],
                item.rect[2] - px(4),
                item.rect[3],
            ],
            &text,
            ink,
            0x25,
        );
        return;
    }
    if id == PAGE_MODE {
        crate::draw_dialog_button(item, "", false, colors);
        chrome::label(
            item.dc,
            [
                item.rect[0] + px(10),
                item.rect[1],
                item.rect[2] - px(22),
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
    let selected = id == PRIMARY && !dialog.running;
    crate::draw_dialog_button(item, &text, selected, colors);
}

fn paint(window: H, dc: H, dialog: &Dialog) {
    let dpi = dpi_of(window);
    let px = |v| pixels(v, dpi);
    let colors = PALETTE.get();
    let muted = colors.secondary_text;
    chrome::fill(dc, [0, 0, px(WIDTH), px(HEIGHT)], colors.surface);
    // Left column labels.
    chrome::label(
        dc,
        [px(20), px(18), px(320), px(38)],
        label(dialog.english, "Idiomas instalados", "Installed languages"),
        colors.text,
        0x24,
    );
    if !dialog.installed[0] && !dialog.installed[1] {
        chrome::label(
            dc,
            [px(20), px(82), px(332), px(108)],
            label(
                dialog.english,
                "No hay ningún idioma OCR instalado. Instálalo en Windows.",
                "No OCR language is installed. Add one in Windows.",
            ),
            muted,
            0x10,
        );
    } else {
        let hint = if dialog.installed[0] && dialog.installed[1] {
            label(
                dialog.english,
                "Español e inglés disponibles. No se descarga nada.",
                "Spanish and English available. Nothing is downloaded.",
            )
        } else if dialog.installed[0] {
            label(
                dialog.english,
                "Solo español disponible; instala inglés en Windows si lo necesitas.",
                "Only Spanish is available; add English in Windows if needed.",
            )
        } else {
            label(
                dialog.english,
                "Solo inglés disponible; instala español en Windows si lo necesitas.",
                "Only English is available; add Spanish in Windows if needed.",
            )
        };
        chrome::label(dc, [px(20), px(82), px(332), px(108)], hint, muted, 0x10);
    }
    chrome::label(
        dc,
        [px(20), px(122), px(320), px(142)],
        label(dialog.english, "Páginas", "Pages"),
        colors.text,
        0x24,
    );
    let mode = choice(window, PAGE_MODE);
    if mode == 2 {
        chrome::label(
            dc,
            [px(20), px(180), px(180), px(198)],
            label(dialog.english, "Página", "Page"),
            muted,
            0x24,
        );
    } else if mode == 3 {
        chrome::label(
            dc,
            [px(20), px(180), px(140), px(198)],
            label(dialog.english, "Desde", "From"),
            muted,
            0x24,
        );
        chrome::label(
            dc,
            [px(170), px(180), px(140), px(198)],
            label(dialog.english, "Hasta", "To"),
            muted,
            0x24,
        );
    } else if mode == 4 {
        chrome::label(
            dc,
            [px(20), px(180), px(320), px(198)],
            label(
                dialog.english,
                "Páginas (ej. 1,3,5-7)",
                "Pages (e.g. 1,3,5-7)",
            ),
            muted,
            0x24,
        );
    }
    // Progress card.
    let card = [px(20), px(250), px(320), px(480)];
    chrome::rounded(dc, card, colors.panel, px(14));
    chrome::label(
        dc,
        [px(36), px(262), px(300), px(282)],
        label(dialog.english, "Progreso", "Progress"),
        colors.text,
        0x24,
    );
    chrome::label(
        dc,
        [px(36), px(292), px(304), px(356)],
        &dialog.status,
        colors.text,
        0x10,
    );
    let bar = [px(36), px(374), px(304), px(388)];
    chrome::rounded(dc, bar, colors.surface, px(7));
    let width = bar[2] - bar[0];
    if dialog.running && !dialog.cancelling && dialog.phase == 1 {
        let fraction = dialog.progress.map_or(0.0, |(done, total)| {
            if total > 0 {
                f64::from(done) / f64::from(total)
            } else {
                0.0
            }
        });
        if fraction > 0.0 {
            let right = bar[0] + (f64::from(width) * fraction.clamp(0.05, 1.0)).round() as i32;
            chrome::rounded(dc, [bar[0], bar[1], right, bar[3]], colors.selection, px(7));
        }
    } else if dialog.running {
        let right =
            bar[0] + (f64::from(width) * if dialog.phase == 2 { 0.8 } else { 0.95 }).round() as i32;
        chrome::rounded(dc, [bar[0], bar[1], right, bar[3]], colors.selection, px(7));
    } else if dialog.result_ready || dialog.layer_ready {
        chrome::rounded(dc, bar, colors.selection, px(7));
    }
    if let Some((done, total)) = dialog.progress {
        let progress = if dialog.english {
            format!("Page processed: {done} of {total}")
        } else {
            format!("Página procesada: {done} de {total}")
        };
        chrome::label(
            dc,
            [px(36), px(402), px(304), px(424)],
            &progress,
            muted,
            0x24,
        );
    } else if !dialog.result_ready && !dialog.layer_ready && !dialog.running {
        let hint = if dialog.english {
            format!(
                "{} pages in this document. Local Windows OCR only.",
                dialog.total
            )
        } else {
            format!(
                "{} páginas en este documento. Solo Windows OCR local.",
                dialog.total
            )
        };
        chrome::label(dc, [px(36), px(402), px(304), px(424)], &hint, muted, 0x24);
    }
    let note = label(
        dialog.english,
        "El texto reconocido se conserva en Unicode. La capa invisible busca y selecciona; no cambia el aspecto de la página. Conserva el original.",
        "Recognized text is kept in Unicode. The invisible layer searches and selects; it does not change the page appearance. Keep the original.",
    );
    chrome::label(dc, [px(20), px(492), px(324), px(548)], note, muted, 0x10);
    // Results panel heading and bottom hint.
    chrome::label(
        dc,
        [px(350), px(18), px(800), px(38)],
        label(dialog.english, "Resultados por página", "Results by page"),
        colors.text,
        0x24,
    );
    let bottom = label(
        dialog.english,
        "Copia o exporta el texto reconocido. Guarda el PDF buscable como copia separada.",
        "Copy or export the recognized text. Save the searchable PDF as a separate copy.",
    );
    chrome::label(dc, [px(20), px(560), px(320), px(584)], bottom, muted, 0x10);
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetWindow(window: H, command: u32) -> H;
    fn SetTimer(window: H, id: usize, milliseconds: u32, callback: H) -> usize;
    fn KillTimer(window: H, id: usize) -> i32;
}

fn copy_text(owner: H) {
    let text = field(owner, RESULTS);
    let result = crate::set_clipboard(owner, &text);
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            dialog.status = if result.is_ok() {
                label(
                    dialog.english,
                    "Texto OCR copiado al portapapeles.",
                    "OCR text copied to the clipboard.",
                )
                .into()
            } else {
                label(
                    dialog.english,
                    "No se pudo copiar el texto.",
                    "Could not copy the text.",
                )
                .into()
            };
        }
    });
    unsafe {
        InvalidateRect(owner, null(), 0);
    }
}

fn export_text(owner: H) {
    let info = DIALOG.with_borrow(|state| {
        let dialog = state.as_ref()?;
        let stem = dialog
            .source
            .file_stem()
            .map_or_else(|| "documento".into(), |s| s.to_string_lossy().into_owned());
        Some((dialog.english, format!("{stem}-ocr.txt")))
    });
    let Some((english, name)) = info else {
        return;
    };
    let Some(destination) = crate::choose_export_path(owner, english, &name) else {
        return;
    };
    let pages = OCR_PAGES.with(|slot| slot.borrow().clone());
    let text = crate::ocr_full_text(&pages);
    let result = fs::write(&destination, text.as_bytes());
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            dialog.status = match result {
                Ok(()) => label(
                    dialog.english,
                    "Texto OCR exportado a TXT.",
                    "OCR text exported to TXT.",
                )
                .into(),
                Err(error) => format!(
                    "{}: {error}",
                    label(
                        dialog.english,
                        "No se pudo exportar el texto",
                        "Could not export the text"
                    )
                ),
            };
        }
    });
    unsafe {
        InvalidateRect(owner, null(), 0);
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
                (PRIMARY, 0) => {
                    let (running, result_ready, layer_ready) = DIALOG.with_borrow(|state| {
                        state.as_ref().map_or((false, false, false), |dialog| {
                            (dialog.running, dialog.result_ready, dialog.layer_ready)
                        })
                    });
                    if running {
                        return 0;
                    }
                    if layer_ready {
                        save_pdf_copy(window);
                    } else if result_ready {
                        start_layer(window);
                    } else {
                        start_ocr(window);
                    }
                }
                (SECONDARY, 0) => {
                    let (running, phase, cancelling) = DIALOG.with_borrow(|state| {
                        state.as_ref().map_or((false, 0, false), |dialog| {
                            (dialog.running, dialog.phase, dialog.cancelling)
                        })
                    });
                    if running && matches!(phase, 1 | 2) && !cancelling {
                        cancel_work(window);
                    } else if !running {
                        close_request(window);
                    }
                }
                (COPY, 0) => copy_text(window),
                (EXPORT, 0) => export_text(window),
                (LANG_ES | LANG_EN, 0) => choose_language(window, id - LANG_ES),
                (PAGE_MODE, 0) => {
                    let en = DIALOG
                        .with_borrow(|state| state.as_ref().is_some_and(|dialog| dialog.english));
                    show_menu(window, PAGE_MODE, &page_options(en));
                }
                (PAGE_OPTION..=124, 0) => {
                    let index = id - PAGE_OPTION;
                    let en = DIALOG
                        .with_borrow(|state| state.as_ref().is_some_and(|dialog| dialog.english));
                    set_choice(window, PAGE_MODE, index);
                    set_text(window, PAGE_MODE, page_options(en)[index]);
                    sync_page_visibility(window);
                    unsafe {
                        InvalidateRect(window, null(), 0);
                    }
                }
                (PAGE_FIRST | PAGE_LAST | PAGE_LIST, 0x300) => unsafe {
                    InvalidateRect(window, null(), 0);
                },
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
            close_request(window);
            0
        }
        0x0010 => {
            // SAFETY: timer and modal state belong to this dialog.
            unsafe {
                KillTimer(window, 1);
                DIALOG.with_borrow_mut(|state| {
                    *state = None;
                });
            }
            0
        }
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}

pub fn open(owner: H, source: PathBuf, total: u32, current: u32, english: bool) -> bool {
    let (effective, colors) = APP.with_borrow(|app| (app.effective, app.colors));
    let installed = detect_languages();
    let style = 0x82C80000;
    let bounds = fit_window(owner, style, 0, WIDTH, HEIGHT, None);
    let title = label(english, "OCR local", "Local OCR");
    // SAFETY: class registered at startup; modal loop owns focus.
    unsafe {
        let hwnd = app_popup(owner, "RSPDFOcr", title, style, bounds, null_mut());
        if hwnd == 0 {
            return false;
        }
        let language = if installed[0] || !installed[1] { 0 } else { 1 };
        let existing = OCR_PAGES.with(|slot| slot.borrow().clone());
        let initial_text = results_text(&existing, english);
        let has_result = !existing.is_empty();
        DIALOG.with_borrow_mut(|state| {
            *state = Some(Dialog {
                english,
                dpi: dpi_of(hwnd),
                source,
                total,
                current,
                installed,
                language,
                running: false,
                cancelling: false,
                phase: 0,
                progress: None,
                result_ready: has_result,
                layer_ready: false,
                saving: None,
                status: if installed[0] || installed[1] {
                    label(
                        english,
                        "Elige páginas y pulsa Reconocer texto.",
                        "Choose pages and press Recognize text.",
                    )
                    .into()
                } else {
                    label(
                        english,
                        "No hay ningún idioma OCR instalado en Windows.",
                        "No OCR language is installed in Windows.",
                    )
                    .into()
                },
                outcome_ok: false,
                paint_buffer: None,
            });
        });
        for index in 0..2 {
            let text = language_name(english, index);
            button(
                hwnd,
                text,
                [20 + index as i32 * 158, 42, 150, 32],
                LANG_ES + index,
            );
        }
        button(
            hwnd,
            page_options(english)[0],
            [20, 148, 300, 30],
            PAGE_MODE,
        );
        let _ = edit(hwnd, "", [27, 202, 140, 22], PAGE_FIRST);
        let _ = edit(hwnd, "", [177, 202, 140, 22], PAGE_LAST);
        let _ = edit(hwnd, "", [27, 202, 286, 22], PAGE_LIST);
        let multi = EDIT | 0x0004 | 0x0800 | 0x200000 | 0x0040;
        let _ = control(hwnd, "EDIT", "", multi, [350, 46, 450, 484], RESULTS);
        set_text(hwnd, RESULTS, &initial_text);
        set_text(
            hwnd,
            LANG_ES,
            &if installed[0] {
                language_name(english, 0).to_owned()
            } else if english {
                format!("{} (not installed)", language_name(english, 0))
            } else {
                format!("{} (no instalado)", language_name(english, 0))
            },
        );
        set_text(
            hwnd,
            LANG_EN,
            &if installed[1] {
                language_name(english, 1).to_owned()
            } else if english {
                format!("{} (not installed)", language_name(english, 1))
            } else {
                format!("{} (no instalado)", language_name(english, 1))
            },
        );
        for index in 0..2 {
            set_choice(hwnd, LANG_ES + index, index);
        }
        // Selected language stored in GWLP_USERDATA of PAGE_MODE? Languages use choice() only for index lookup; dialog state holds language.
        button(
            hwnd,
            label(english, "Copiar", "Copy"),
            [350, 540, 100, 36],
            COPY,
        );
        button(
            hwnd,
            label(english, "Exportar TXT", "Export TXT"),
            [458, 540, 112, 36],
            EXPORT,
        );
        button(
            hwnd,
            label(english, "Reconocer texto", "Recognize text"),
            [578, 540, 160, 36],
            PRIMARY,
        );
        button(
            hwnd,
            label(english, "Cerrar", "Close"),
            [746, 540, 82, 36],
            SECONDARY,
        );
        set_choice(hwnd, PAGE_MODE, 0);
        sync_page_visibility(hwnd);
        refresh_controls(hwnd);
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
                close_request(hwnd);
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
