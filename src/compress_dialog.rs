use crate::reader_worker::CompressionResult;
use crate::{APP, PALETTE, chrome, design::metrics::pixels, tools, wide, win::*};
use crate::{GetDlgItem, GetWindowTextLengthW, IsWindow};
use rspdf::engine::PdfError;
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    time::{SystemTime, UNIX_EPOCH},
};

const TAB: u32 = 0x10000;
const EDIT: u32 = TAB | 0x80;
const PRIMARY: usize = 1;
const SECONDARY: usize = 2;
const PROFILE: usize = 40;
const DPI: usize = 50;
const QUALITY: usize = 51;
const WIDTH: i32 = 760;
const HEIGHT: i32 = 560;

pub(crate) const PRESETS: [(u32, u8); 3] = [(150, 80), (220, 90), (96, 65)];

fn label(en: bool, es: &'static str, english: &'static str) -> &'static str {
    if en { english } else { es }
}

pub(crate) fn profile_name(en: bool, index: usize) -> &'static str {
    match (en, index) {
        (false, 0) => "Equilibrado",
        (false, 1) => "Alta calidad",
        (false, 2) => "Máxima compresión",
        (false, 3) => "Personalizado",
        (true, 0) => "Balanced",
        (true, 1) => "High quality",
        (true, 2) => "Maximum compression",
        _ => "Custom",
    }
}

fn profile_detail(en: bool, index: usize) -> &'static str {
    match (en, index) {
        (false, 0) => "150 DPI · JPEG 80. Buen equilibrio entre legibilidad y tamaño.",
        (false, 1) => "220 DPI · JPEG 90. Conserva más detalle en documentos impresos.",
        (false, 2) => "96 DPI · JPEG 65. Reduce más el tamaño; puede perder detalle fino.",
        (false, 3) => "Define el DPI objetivo y la calidad JPEG dentro de los límites.",
        (true, 0) => "150 DPI · JPEG 80. Good balance between legibility and size.",
        (true, 1) => "220 DPI · JPEG 90. Keeps more detail in printed documents.",
        (true, 2) => "96 DPI · JPEG 65. Smaller output; fine detail may be lost.",
        _ => "Set target DPI and JPEG quality within the allowed limits.",
    }
}

pub(crate) fn human_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

struct Dialog {
    english: bool,
    dpi: i32,
    source: PathBuf,
    destination: PathBuf,
    temp: PathBuf,
    original_bytes: u64,
    page_count: u32,
    profile: usize,
    running: bool,
    cancelling: bool,
    outcome: Option<Outcome>,
    paint_buffer: Option<PaintBuffer>,
    anim: u32,
    phase: u8,
    done: u32,
    total: u32,
}

enum Outcome {
    Ok(CompressionResult),
    Cancelled,
    Failed(String),
}

thread_local! { static DIALOG: RefCell<Option<Dialog>> = const { RefCell::new(None) }; }

fn dpi_of(window: H) -> i32 {
    // SAFETY: live window handle.
    unsafe { GetDpiForWindow(window).max(96) as i32 }
}

fn field_text(window: H, id: usize) -> String {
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

fn sync_controls(window: H) {
    DIALOG.with_borrow(|state| {
        let Some(dialog) = state else {
            return;
        };
        let editable = !dialog.running && !matches!(dialog.outcome, Some(Outcome::Ok(_)));
        for index in 0..4 {
            enable(window, PROFILE + index, editable);
        }
        let custom = editable && dialog.profile == 3;
        enable(window, DPI, custom);
        enable(window, QUALITY, custom);
        let (primary, secondary) = match (&dialog.outcome, dialog.running, dialog.cancelling) {
            (Some(Outcome::Ok(_)), _, _) => (
                label(dialog.english, "Guardar copia", "Save copy"),
                label(dialog.english, "Descartar", "Discard"),
            ),
            (_, true, true) => (
                label(dialog.english, "Cancelando…", "Cancelling…"),
                label(dialog.english, "Cancelando…", "Cancelling…"),
            ),
            (_, true, false) => (
                label(dialog.english, "Comprimiendo…", "Compressing…"),
                label(dialog.english, "Cancelar", "Cancel"),
            ),
            _ => (
                label(dialog.english, "Comprimir", "Compress"),
                label(dialog.english, "Cerrar", "Close"),
            ),
        };
        set_text(window, PRIMARY, primary);
        set_text(window, SECONDARY, secondary);
        enable(window, PRIMARY, !dialog.running && !dialog.cancelling);
        enable(window, SECONDARY, !dialog.cancelling);
    });
}

fn choose_profile(window: H, index: usize) {
    DIALOG.with_borrow_mut(|state| {
        let Some(dialog) = state else {
            return;
        };
        if dialog.running || matches!(dialog.outcome, Some(Outcome::Ok(_))) {
            return;
        }
        dialog.profile = index.min(3);
        dialog.outcome = None;
        if let Some((dpi, quality)) = PRESETS.get(dialog.profile) {
            set_text(window, DPI, &dpi.to_string());
            set_text(window, QUALITY, &quality.to_string());
        }
    });
    sync_controls(window);
    // SAFETY: repaint profile highlight.
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn poll(window: H) {
    let (phase, done, total, result) = APP.with_borrow_mut(|app| {
        app.receive();
        let Some(job) = app.compress.as_ref() else {
            return (0, 0, 0, None);
        };
        let result = job.result.as_ref().map(|result| match result {
            Ok(stats) => Ok(*stats),
            Err(PdfError::Cancelled) => Err(None),
            Err(error) => Err(Some(app.describe_text_error(error))),
        });
        (job.phase, job.done, job.total, result)
    });
    let Some(result) = result else {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut()
                && dialog.running
            {
                dialog.phase = phase;
                dialog.done = done;
                dialog.total = total;
                dialog.anim = dialog.anim.wrapping_add(1);
            }
        });
        // SAFETY: progress animation repaint.
        unsafe {
            InvalidateRect(window, null(), 0);
        }
        return;
    };
    DIALOG.with_borrow_mut(|state| {
        let Some(dialog) = state.as_mut() else {
            return;
        };
        dialog.running = false;
        dialog.cancelling = false;
        dialog.phase = 2;
        dialog.outcome = Some(match result {
            Ok(stats) => {
                if dialog.temp.exists() {
                    Outcome::Ok(stats)
                } else {
                    Outcome::Failed(
                        label(
                            dialog.english,
                            "No se encontró el archivo temporal.",
                            "The temporary file was not found.",
                        )
                        .into(),
                    )
                }
            }
            Err(None) => {
                let _ = fs::remove_file(&dialog.temp);
                Outcome::Cancelled
            }
            Err(Some(message)) => {
                let _ = fs::remove_file(&dialog.temp);
                Outcome::Failed(message)
            }
        });
    });
    // SAFETY: one-shot timer no longer needed after a result.
    unsafe {
        KillTimer(window, 1);
    }
    sync_controls(window);
    unsafe {
        InvalidateRect(window, null(), 0);
    }
}

fn start_compress(window: H) {
    let mut message = None;
    let started = DIALOG.with_borrow_mut(|state| {
        let Some(dialog) = state.as_mut() else {
            return false;
        };
        if dialog.running || matches!(dialog.outcome, Some(Outcome::Ok(_))) {
            return false;
        }
        if dialog.profile == 3 {
            let Ok(dpi) = field_text(window, DPI).trim().parse::<u32>() else {
                message = Some(label(
                    dialog.english,
                    "DPI objetivo: 72 a 600.",
                    "Target DPI: 72 to 600.",
                ));
                return false;
            };
            let Ok(quality) = field_text(window, QUALITY).trim().parse::<u8>() else {
                message = Some(label(
                    dialog.english,
                    "Calidad JPEG: 40 a 95.",
                    "JPEG quality: 40 to 95.",
                ));
                return false;
            };
            if !(72..=600).contains(&dpi) {
                message = Some(label(
                    dialog.english,
                    "DPI objetivo: 72 a 600.",
                    "Target DPI: 72 to 600.",
                ));
                return false;
            }
            if !(40..=95).contains(&quality) {
                message = Some(label(
                    dialog.english,
                    "Calidad JPEG: 40 a 95.",
                    "JPEG quality: 40 to 95.",
                ));
                return false;
            }
        }
        let _ = fs::remove_file(&dialog.temp);
        dialog.outcome = None;
        dialog.running = true;
        dialog.cancelling = false;
        dialog.phase = 0;
        dialog.done = 0;
        dialog.total = dialog.page_count;
        dialog.anim = 0;
        true
    });
    if message.is_some() {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.outcome = Some(Outcome::Failed(message.unwrap_or_default().into()));
            }
        });
        sync_controls(window);
        unsafe {
            InvalidateRect(window, null(), 0);
        }
        return;
    }
    if !started {
        return;
    }
    let (temp, dpi, quality) = DIALOG
        .with_borrow(|state| {
            let dialog = state.as_ref()?;
            let (dpi, quality) = if dialog.profile == 3 {
                (
                    field_text(window, DPI).trim().parse().unwrap_or(150),
                    field_text(window, QUALITY).trim().parse().unwrap_or(80),
                )
            } else {
                PRESETS[dialog.profile]
            };
            Some((dialog.temp.clone(), dpi, quality))
        })
        .unwrap_or_default();
    APP.with_borrow_mut(|app| app.start_compress(temp, dpi, quality));
    let running = APP.with_borrow(|app| {
        app.compress
            .as_ref()
            .is_some_and(|job| job.result.is_none())
    });
    if !running {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.running = false;
                dialog.outcome = Some(Outcome::Failed(
                    label(
                        dialog.english,
                        "La compresión no está disponible.",
                        "Compression is unavailable.",
                    )
                    .into(),
                ));
            }
        });
    }
    sync_controls(window);
    unsafe {
        InvalidateRect(window, null(), 0);
        SetTimer(window, 1, 80, 0);
    }
}

fn cancel_job() {
    APP.with_borrow_mut(|app| {
        if let Some(job) = app.compress.as_mut() {
            job.cancel.cancel();
        }
    });
}

fn cleanup_temp() {
    DIALOG.with_borrow(|state| {
        if let Some(dialog) = state.as_ref() {
            let _ = fs::remove_file(&dialog.temp);
        }
    });
}

fn protected_destination(destination: &Path) -> bool {
    let target = destination
        .canonicalize()
        .unwrap_or_else(|_| destination.to_path_buf());
    APP.with_borrow(|app| {
        app.tabs.items.iter().any(|tab| {
            let path = tab.path.canonicalize().unwrap_or_else(|_| tab.path.clone());
            path == target
        })
    })
}

fn save_copy(window: H) {
    let copy = DIALOG.with_borrow(|state| {
        let dialog = state.as_ref()?;
        let Some(Outcome::Ok(_)) = dialog.outcome else {
            return None;
        };
        Some((
            dialog.temp.clone(),
            dialog.destination.clone(),
            dialog.english,
            dialog.source.clone(),
        ))
    });
    let Some((temp, destination, english, source)) = copy else {
        return;
    };
    let failure = if destination == source || protected_destination(&destination) {
        Some(
            label(
                english,
                "Elige un destino distinto de los PDF abiertos.",
                "Choose a destination other than open PDFs.",
            )
            .to_owned(),
        )
    } else if !temp.exists() {
        Some(
            label(
                english,
                "El archivo temporal ya no existe.",
                "The temporary file no longer exists.",
            )
            .to_owned(),
        )
    } else {
        match fs::copy(&temp, &destination) {
            Ok(_) => None,
            Err(error) => Some(format!(
                "{}: {error}",
                label(
                    english,
                    "No se pudo guardar la copia",
                    "Could not save the copy"
                )
            )),
        }
    };
    if let Some(message) = failure {
        DIALOG.with_borrow_mut(|state| {
            if let Some(dialog) = state.as_mut() {
                dialog.outcome = Some(Outcome::Failed(message));
            }
        });
        sync_controls(window);
        unsafe {
            InvalidateRect(window, null(), 0);
        }
        return;
    }
    let name = destination
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    APP.with_borrow_mut(|app| {
        app.home_notice = Some(if english {
            format!("Compressed copy saved: {name}")
        } else {
            format!("Copia comprimida guardada: {name}")
        });
    });
    let _ = fs::remove_file(&temp);
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state.as_mut() {
            dialog.outcome = None;
        }
    });
    unsafe {
        DestroyWindow(window);
    }
}

fn request_close(window: H) {
    let (running, done) = DIALOG.with_borrow(|state| {
        state.as_ref().map_or((false, false), |dialog| {
            (
                dialog.running,
                matches!(dialog.outcome, Some(Outcome::Ok(_))),
            )
        })
    });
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
        return;
    }
    if done {
        cleanup_temp();
    }
    unsafe {
        DestroyWindow(window);
    }
}

fn paint_profile_button(item: &DrawItem, dialog: &Dialog) {
    let colors = PALETTE.get();
    let px = |v| pixels(v, dpi_of(item.window));
    let id = item.control as usize;
    let selected = dialog.profile == id - PROFILE;
    let hot = item.state & 1 != 0;
    let active = !dialog.running && !matches!(dialog.outcome, Some(Outcome::Ok(_)));
    let bg = if selected || (active && hot) {
        colors.selection
    } else {
        colors.panel
    };
    chrome::fill(item.dc, item.rect, colors.surface);
    chrome::rounded(item.dc, item.rect, bg, px(10));
    let text = profile_name(dialog.english, id - PROFILE);
    let ink = if selected {
        colors.selection_text
    } else if !active {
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
        text,
        ink,
        0x25,
    );
}

fn paint_button(item: &DrawItem, dialog: &Dialog) {
    let colors = PALETTE.get();
    let id = item.control as usize;
    if (PROFILE..PROFILE + 4).contains(&id) {
        paint_profile_button(item, dialog);
        return;
    }
    let text = {
        let mut buf = [0u16; 160];
        // SAFETY: bounded buffer for the live button label.
        let len = unsafe { GetWindowTextW(item.window, buf.as_mut_ptr(), buf.len() as i32) };
        String::from_utf16_lossy(&buf[..len.max(0) as usize])
    };
    let confirm = id == PRIMARY && matches!(dialog.outcome, Some(Outcome::Ok(_)));
    let idle = id == PRIMARY && !confirm && !dialog.running;
    crate::draw_dialog_button(item, &text, confirm || idle, colors);
}

fn paint(window: H, dc: H, dialog: &Dialog) {
    let dpi = dpi_of(window);
    let px = |v| pixels(v, dpi);
    let colors = PALETTE.get();
    let text_color = colors.text;
    let muted = colors.secondary_text;
    chrome::fill(dc, [0, 0, px(WIDTH), px(HEIGHT)], colors.surface);
    // Source summary card.
    let source_card = [px(20), px(18), px(740), px(104)];
    chrome::rounded(dc, source_card, colors.panel, px(14));
    chrome::label(
        dc,
        [px(36), px(28), px(724), px(48)],
        label(dialog.english, "Documento", "Document"),
        muted,
        0x24,
    );
    let source_name = dialog
        .source
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    chrome::label(
        dc,
        [px(36), px(50), px(724), px(76)],
        &source_name,
        text_color,
        0x24,
    );
    let pages = if dialog.english {
        format!(
            "{} pages · original size: {}",
            dialog.page_count,
            human_bytes(dialog.original_bytes)
        )
    } else {
        format!(
            "{} páginas · tamaño original: {}",
            dialog.page_count,
            human_bytes(dialog.original_bytes)
        )
    };
    chrome::label(dc, [px(36), px(78), px(724), px(98)], &pages, muted, 0x24);
    // Profile description.
    chrome::label(
        dc,
        [px(20), px(124), px(400), px(146)],
        label(
            dialog.english,
            "Perfil de compresión",
            "Compression profile",
        ),
        text_color,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(182), px(732), px(204)],
        profile_detail(dialog.english, dialog.profile),
        muted,
        0x24,
    );
    chrome::label(
        dc,
        [px(20), px(226), px(160), px(246)],
        label(
            dialog.english,
            "DPI objetivo (72–600)",
            "Target DPI (72–600)",
        ),
        muted,
        0x24,
    );
    chrome::label(
        dc,
        [px(200), px(226), px(360), px(246)],
        label(
            dialog.english,
            "Calidad JPEG (40–95)",
            "JPEG quality (40–95)",
        ),
        muted,
        0x24,
    );
    // Destination and warnings.
    let destination_name = dialog
        .destination
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    chrome::label(
        dc,
        [px(20), px(278), px(150), px(298)],
        label(dialog.english, "Destino", "Destination"),
        text_color,
        0x24,
    );
    chrome::label(
        dc,
        [px(110), px(278), px(732), px(298)],
        &destination_name,
        muted,
        0x8024,
    );
    let warning = label(
        dialog.english,
        "La compresión JPEG reduce calidad de forma irreversible. Valida imágenes con texto pequeño. Las firmas digitales pueden quedar invalidadas.",
        "JPEG compression irreversibly reduces quality. Check pages with small text. Digital signatures may become invalid.",
    );
    chrome::label(
        dc,
        [px(20), px(306), px(732), px(346)],
        warning,
        muted,
        0x10,
    );
    // Progress card.
    let card = [px(20), px(356), px(740), px(486)];
    chrome::rounded(dc, card, colors.panel, px(14));
    let (status, fraction, show_percent) = match (
        &dialog.outcome,
        dialog.running,
        dialog.cancelling,
    ) {
        (Some(Outcome::Ok(stats)), _, _) => {
            let saved = stats.original_bytes.saturating_sub(stats.output_bytes);
            let percent = if stats.original_bytes > 0 {
                (saved as f64 * 100.0 / stats.original_bytes as f64).round() as i64
            } else {
                0
            };
            let text = if stats.output_bytes > stats.original_bytes {
                if dialog.english {
                    format!(
                        "The result is larger: {} → {} ({} images). Discarding is recommended.",
                        human_bytes(stats.original_bytes),
                        human_bytes(stats.output_bytes),
                        stats.images
                    )
                } else {
                    format!(
                        "El resultado pesa más: {} → {} ({} imágenes). Se recomienda descartar.",
                        human_bytes(stats.original_bytes),
                        human_bytes(stats.output_bytes),
                        stats.images
                    )
                }
            } else if dialog.english {
                format!(
                    "Done: {} → {} ({}% smaller, {} images).",
                    human_bytes(stats.original_bytes),
                    human_bytes(stats.output_bytes),
                    percent,
                    stats.images
                )
            } else {
                format!(
                    "Listo: {} → {} ({}% menos, {} imágenes).",
                    human_bytes(stats.original_bytes),
                    human_bytes(stats.output_bytes),
                    percent,
                    stats.images
                )
            };
            (text, 1.0_f64, true)
        }
        (Some(Outcome::Cancelled), _, _) => (
            label(
                dialog.english,
                "Compression cancelled. No copy was saved.",
                "Compresión cancelada. No se guardó ninguna copia.",
            )
            .to_owned(),
            0.0,
            false,
        ),
        (Some(Outcome::Failed(message)), _, _) => (
            format!(
                "{}: {message}",
                label(dialog.english, "No se pudo comprimir", "Could not compress")
            ),
            0.0,
            false,
        ),
        (_, true, true) => (
            label(
                dialog.english,
                "Cancelando: se espera a que termine el paso actual…",
                "Cancelling — waiting for the current step to finish…",
            )
            .to_owned(),
            0.15,
            false,
        ),
        (_, true, false) => match dialog.phase {
            0 => {
                let total = dialog.total;
                let done = dialog.done.min(total);
                let base = label(
                    dialog.english,
                    "Comprimiendo imágenes en JPEG…",
                    "Compressing images as JPEG…",
                );
                let text = if total > 0 {
                    format!("{base} ({done}/{total})")
                } else {
                    base.to_owned()
                };
                let fraction = if total > 0 {
                    f64::from(done) / f64::from(total)
                } else {
                    0.0
                };
                (text, fraction, total > 0)
            }
            1 => (
                label(
                    dialog.english,
                    "Validando el PDF resultante…",
                    "Validating the resulting PDF…",
                )
                .to_owned(),
                0.78,
                false,
            ),
            _ => (
                label(
                    dialog.english,
                    "Guardando la copia validada en almacenamiento temporal…",
                    "Saving the validated copy to temporary storage…",
                )
                .to_owned(),
                0.92,
                false,
            ),
        },
        _ => (
            label(
                dialog.english,
                "Elige un perfil y pulsa Comprimir. El archivo original nunca se modifica.",
                "Choose a profile and press Compress. The original file is never modified.",
            )
            .to_owned(),
            0.0,
            false,
        ),
    };
    chrome::label(
        dc,
        [px(36), px(370), px(724), px(414)],
        &status,
        text_color,
        0x10,
    );
    let bar = [px(36), px(424), px(700), px(438)];
    chrome::rounded(dc, bar, colors.surface, px(7));
    let width = bar[2] - bar[0];
    if dialog.running && !dialog.cancelling && dialog.phase == 0 && dialog.total == 0 {
        // Indeterminate phase: a short moving segment; no fake percentage.
        let segment = width / 5;
        let offset = ((dialog.anim as i64 * 18) % i64::from(width + segment)) as i32 - segment;
        let left = (bar[0] + offset).max(bar[0]);
        let right = (bar[0] + offset + segment).min(bar[2]);
        if right > left {
            chrome::rounded(dc, [left, bar[1], right, bar[3]], colors.selection, px(7));
        }
    } else if fraction > 0.0 {
        let right = bar[0] + (f64::from(width) * fraction).round() as i32;
        chrome::rounded(
            dc,
            [bar[0], bar[1], right.max(bar[0] + px(14)), bar[3]],
            colors.selection,
            px(7),
        );
    }
    if show_percent {
        let percent_text =
            if dialog.running && !dialog.cancelling && dialog.phase == 0 && dialog.total > 0 {
                format!(
                    "{}%",
                    u64::from(dialog.done.min(dialog.total)) * 100 / u64::from(dialog.total)
                )
            } else {
                "100%".to_owned()
            };
        chrome::label(
            dc,
            [px(688), px(418), px(732), px(444)],
            &percent_text,
            muted,
            0x26,
        );
    }
    if let Some(Outcome::Ok(stats)) = dialog.outcome.as_ref() {
        let sizes = format!(
            "{} → {}",
            human_bytes(stats.original_bytes),
            human_bytes(stats.output_bytes)
        );
        chrome::label(dc, [px(36), px(450), px(724), px(474)], &sizes, muted, 0x24);
    }
    chrome::label(
        dc,
        [px(20), px(512), px(430), px(536)],
        label(
            dialog.english,
            "La copia validada se guarda solo al pulsar Guardar copia.",
            "The validated copy is saved only when you press Save copy.",
        ),
        muted,
        0x24,
    );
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
                    let (running, done) = DIALOG.with_borrow(|state| {
                        state.as_ref().map_or((false, false), |dialog| {
                            (
                                dialog.running,
                                matches!(dialog.outcome, Some(Outcome::Ok(_))),
                            )
                        })
                    });
                    if running || done {
                        if done {
                            save_copy(window);
                        }
                    } else {
                        start_compress(window);
                    }
                }
                (SECONDARY, 0) => {
                    let (running, done) = DIALOG.with_borrow(|state| {
                        state.as_ref().map_or((false, false), |dialog| {
                            (
                                dialog.running,
                                matches!(dialog.outcome, Some(Outcome::Ok(_))),
                            )
                        })
                    });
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
                    } else if done {
                        cleanup_temp();
                        unsafe {
                            DestroyWindow(window);
                        }
                    } else {
                        unsafe {
                            DestroyWindow(window);
                        }
                    }
                }
                (PROFILE..=43, 0) => choose_profile(window, id - PROFILE),
                (DPI | QUALITY, 0x300) => {
                    // SAFETY: edits during custom mode invalidate outcome; repaint only.
                    unsafe {
                        InvalidateRect(window, null(), 0);
                    }
                }
                _ => {}
            }
            if matches!(id, DPI | QUALITY) && notification != 0x300 {
                unsafe {
                    InvalidateRect(window, null(), 0);
                }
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
            // SAFETY: timer and temporary output belong to this dialog.
            unsafe {
                KillTimer(window, 1);
                DIALOG.with_borrow_mut(|state| {
                    if let Some(dialog) = state.take() {
                        let _ = fs::remove_file(dialog.temp);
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

pub fn open(
    owner: H,
    source: PathBuf,
    destination: PathBuf,
    page_count: u32,
    initial_profile: usize,
    english: bool,
) -> bool {
    let (effective, colors) = APP.with_borrow(|app| (app.effective, app.colors));
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp =
        std::env::temp_dir().join(format!("rspdf-compress-{}-{stamp}.pdf", std::process::id()));
    let original_bytes = fs::metadata(&source).map_or(0, |meta| meta.len());
    let style = 0x82C80000;
    let bounds = fit_window(owner, style, 0, WIDTH, HEIGHT, None);
    let title = label(english, "Comprimir PDF", "Compress PDF");
    // SAFETY: class registered at startup; modal loop owns focus.
    unsafe {
        let hwnd = app_popup(owner, "RSPDFCompress", title, style, bounds, null_mut());
        if hwnd == 0 {
            return false;
        }
        let initial_profile = initial_profile.min(3);
        let (initial_dpi, initial_quality) =
            PRESETS.get(initial_profile).copied().unwrap_or(PRESETS[0]);
        DIALOG.with_borrow_mut(|state| {
            *state = Some(Dialog {
                english,
                dpi: dpi_of(hwnd),
                source,
                destination,
                temp,
                original_bytes,
                page_count,
                profile: initial_profile,
                running: false,
                cancelling: false,
                outcome: None,
                paint_buffer: None,
                anim: 0,
                phase: 0,
                done: 0,
                total: page_count,
            });
        });
        for index in 0..4 {
            button(
                hwnd,
                profile_name(english, index),
                [20 + index as i32 * 180, 150, 170, 30],
                PROFILE + index,
            );
        }
        edit(hwnd, &initial_dpi.to_string(), [27, 252, 100, 22], DPI);
        edit(
            hwnd,
            &initial_quality.to_string(),
            [207, 252, 100, 22],
            QUALITY,
        );
        button(
            hwnd,
            label(english, "Comprimir", "Compress"),
            [536, 502, 96, 34],
            PRIMARY,
        );
        button(
            hwnd,
            label(english, "Cerrar", "Close"),
            [642, 502, 96, 34],
            SECONDARY,
        );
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
