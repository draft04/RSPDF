//! Help menu dialogs: About, updates status, licenses, source and issues.
//!
//! Unconfigured public destinations report their status without network
//! requests. Public URLs live in `crate::public_urls`.

use crate::win::*;
use crate::{
    APP, PALETTE, chrome, design::TextRole, design::metrics::pixels, public_urls, tools, wide,
};

#[link(name = "user32")]
unsafe extern "system" {
    fn IsWindow(window: H) -> i32;
}
use std::cell::RefCell;
use std::ptr::null_mut;

const TAB: u32 = 0x10000;
const MULTILINE: u32 = TAB | 0x0004 | 0x0800 | 0x0020_0000 | 0x0000_0040;

const CLOSE: usize = 2;
const SUPPORT: usize = 4;
const LICENSES: usize = 5;
const SOURCE: usize = 6;
const ISSUE: usize = 7;
const LEGAL_TEXT: usize = 8;

// Main-window menu commands, separate from its Home and search controls.
const UPDATE_ACTION: usize = 11;
const UPDATE_AUTO: usize = 12;
const UPDATE_STATUS: usize = 13;
pub const CMD_CHECK_UPDATES: usize = 430;
pub const CMD_ABOUT: usize = 431;
pub const CMD_SOURCE: usize = 432;
pub const CMD_REPORT_ISSUE: usize = 433;
pub const CMD_SUPPORT: usize = 434;
pub const CMD_LICENSES: usize = 435;

pub const SUPPORT_URL: &str = public_urls::SUPPORT;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        owner: H,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show: i32,
    ) -> H;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    About,
    Updates,
    Licenses,
    LegalText,
    Source,
    Issue,
}

struct Dialog {
    window: H,
    mode: Mode,
    english: bool,
    dpi: i32,
    notice: String,
    logo: Option<chrome::PreviewBitmap>,
    paint_buffer: Option<PaintBuffer>,
}

thread_local! { static DIALOG: RefCell<Option<Dialog>> = const { RefCell::new(None) }; }

fn label(en: bool, es: &'static str, english: &'static str) -> &'static str {
    if en { english } else { es }
}

fn architecture() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "ARM64",
        "x86" => "x86",
        other => other,
    }
}

fn open_url(owner: H, address: &str, english: bool) -> bool {
    let operation = wide("open");
    let url = wide(address);
    // SAFETY: documented ShellExecuteW call with fixed HTTPS URL and
    // terminated strings. No shell concatenation or script execution.
    let result = unsafe {
        ShellExecuteW(
            owner,
            operation.as_ptr(),
            url.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    if result <= 32 {
        let message = if english {
            "Could not open the browser for the requested page."
        } else {
            "No se pudo abrir el navegador para la página solicitada."
        };
        crate::win::app_error(message);
        false
    } else {
        true
    }
}

fn logo_bitmap() -> Option<chrome::PreviewBitmap> {
    const PNG: &[u8] = include_bytes!("../assets/branding/icon.png");
    let (width, height) = rspdf::engine::png_dimensions(PNG)?;
    chrome::PreviewBitmap::from_image(PNG, width, height)
}

fn title(mode: Mode, english: bool) -> &'static str {
    match (mode, english) {
        (Mode::About, false) => "Acerca de RSPDF",
        (Mode::About, true) => "About RSPDF",
        (Mode::Updates, false) => "Actualizaciones",
        (Mode::Updates, true) => "Updates",
        (Mode::Licenses, false) => "Licencias",
        (Mode::Licenses, true) => "Licenses",
        (Mode::LegalText, _) => "GPL v3",
        (Mode::Source, false) => "Código fuente",
        (Mode::Source, true) => "Source code",
        (Mode::Issue, false) => "Informar de un problema",
        (Mode::Issue, true) => "Report an issue",
    }
}

fn size(mode: Mode) -> (i32, i32) {
    match mode {
        Mode::About => (520, 420),
        Mode::Updates => (570, 390),
        Mode::Source | Mode::Issue => (500, 260),
        Mode::Licenses => (500, 290),
        Mode::LegalText => (700, 560),
    }
}

fn button(window: H, text: &str, rect: [i32; 4], id: usize) {
    let [x, y, w, h] = rect;
    // SAFETY: dialog owns its child controls.
    unsafe {
        tools::control(window, "BUTTON", text, TAB, x, y, w, h, id);
    }
}

fn paint_button(item: &DrawItem) {
    let colors = PALETTE.get();
    let mut buffer = [0u16; 128];
    // SAFETY: bounded buffer for the live button label.
    let len = unsafe { GetWindowTextW(item.window, buffer.as_mut_ptr(), buffer.len() as i32) };
    let text = String::from_utf16_lossy(&buffer[..len.max(0) as usize]);
    crate::draw_dialog_button(item, &text, item.control as usize == SUPPORT, colors);
}

fn paint_dialog(dc: H, dialog: &Dialog) {
    let dpi = dialog.dpi;
    let px = |value: i32| pixels(value, dpi);
    let colors = PALETTE.get();
    let (width, height) = size(dialog.mode);
    chrome::fill(dc, [0, 0, px(width), px(height)], colors.surface);
    match dialog.mode {
        Mode::About => {
            if let Some(logo) = dialog.logo.as_ref() {
                let box_side = px(84);
                let (w, h) = logo.fit(box_side, box_side);
                logo.paint(
                    dc,
                    [
                        px(width) / 2 - w / 2,
                        px(24),
                        px(width) / 2 + w / 2,
                        px(24) + h,
                    ],
                    255,
                    true,
                );
            }
            chrome::label_role(
                dc,
                [px(24), px(122), px(width - 24), px(158)],
                "RSPDF",
                colors.text,
                0x25,
                TextRole::Brand,
                dpi,
            );
            let version = format!(
                "{} {}",
                label(dialog.english, "Versión", "Version"),
                VERSION
            );
            chrome::label(
                dc,
                [px(24), px(164), px(width - 24), px(186)],
                &version,
                colors.text,
                0x24,
            );
            let platform = format!("Windows {}", architecture());
            chrome::label(
                dc,
                [px(24), px(188), px(width - 24), px(210)],
                &platform,
                colors.secondary_text,
                0x24,
            );
            chrome::label(
                dc,
                [px(24), px(224), px(width - 24), px(248)],
                label(
                    dialog.english,
                    "Lector y editor PDF gratuito, rápido y privado.",
                    "Free, fast and private PDF reader and editor.",
                ),
                colors.text,
                0x24,
            );
            chrome::label(
                dc,
                [px(24), px(252), px(width - 24), px(276)],
                label(
                    dialog.english,
                    "Código propio bajo GPL v3 con permiso de enlace §7.",
                    "Own code under GPL v3 with a Section 7 linking permission.",
                ),
                colors.secondary_text,
                0x24,
            );
        }
        Mode::Updates => {
            let version = format!(
                "{} {}",
                label(dialog.english, "Versión actual:", "Current version:"),
                VERSION
            );
            chrome::label(
                dc,
                [px(24), px(26), px(476), px(50)],
                &version,
                colors.text,
                0x24,
            );
        }

        Mode::Source => {
            chrome::label(
                dc,
                [px(24), px(28), px(476), px(126)],
                label(
                    dialog.english,
                    "El código fuente público aún no está disponible. La dirección se configurará cuando exista un canal público autorizado.",
                    "Public source code is not available yet. The address will be configured once an authorized public channel exists.",
                ),
                colors.secondary_text,
                0x10,
            );
        }
        Mode::Issue => {
            chrome::label(
                dc,
                [px(24), px(28), px(476), px(126)],
                label(
                    dialog.english,
                    "El canal público de incidencias aún no está configurado. RSPDF no envía documentos, rutas, historial ni datos del dispositivo.",
                    "The public issue channel is not configured yet. RSPDF sends no documents, paths, history or device data.",
                ),
                colors.secondary_text,
                0x10,
            );
        }
        Mode::Licenses => {
            chrome::label_role(
                dc,
                [px(24), px(18), px(476), px(54)],
                "RSPDF",
                colors.text,
                0x24,
                TextRole::Brand,
                dpi,
            );
            chrome::label(
                dc,
                [px(24), px(62), px(476), px(86)],
                COPYRIGHT,
                colors.secondary_text,
                0x24,
            );
            chrome::label(
                dc,
                [px(24), px(101), px(476), px(126)],
                label(
                    dialog.english,
                    "GPL v3 + permiso de enlace §7 · Sin garantía",
                    "GPL v3 + Section 7 linking permission · No warranty",
                ),
                colors.text,
                0x24,
            );
            chrome::label(
                dc,
                [px(24), px(143), px(476), px(168)],
                label(
                    dialog.english,
                    "Componentes de terceros",
                    "Third-party components",
                ),
                colors.text,
                0x24,
            );
            chrome::label(
                dc,
                [px(24), px(173), px(476), px(213)],
                label(
                    dialog.english,
                    "PDFium, bibliotecas de Rust y sus avisos.",
                    "PDFium, Rust libraries and their notices.",
                ),
                colors.secondary_text,
                0x10,
            );
        }
        Mode::LegalText => {
            chrome::label(
                dc,
                [px(24), px(14), px(676), px(38)],
                label(
                    dialog.english,
                    "Los avisos completos de PDFium se entregan con el instalador.",
                    "Complete PDFium notices are supplied with the installer.",
                ),
                colors.secondary_text,
                0x24,
            );
        }
    }
    if !dialog.notice.is_empty() {
        chrome::label(
            dc,
            [px(24), px(height - 76), px(width - 24), px(height - 52)],
            &dialog.notice,
            colors.secondary_text,
            0x24,
        );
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
                DIALOG.with_borrow_mut(|state| {
                    if let Some(dialog) = state {
                        let mut buffer = dialog.paint_buffer.take();
                        PaintBuffer::resize(&mut buffer, dc, rect[2], rect[3]);
                        let paint = |dc| {
                            paint_dialog(dc, dialog);
                            true
                        };
                        if buffer
                            .as_ref()
                            .and_then(|buffer| buffer.present(dc, dirty, paint))
                            .is_none()
                        {
                            paint(dc);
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
                SetBkColor(w as H, colors.surface);
                SetDCBrushColor(w as H, colors.surface);
                SetTextColor(w as H, colors.text);
                GetStockObject(18)
            }
        }
        0x2B if l != 0 => {
            // SAFETY: owner-draw message owns DRAWITEMSTRUCT.
            let item = unsafe { &*(l as *const DrawItem) };
            DIALOG.with_borrow(|state| {
                if state.is_some() {
                    paint_button(item);
                }
            });
            1
        }
        0x111 => {
            let id = w & 0xffff;
            let notification = w >> 16;
            if notification != 0 {
                return 0;
            }
            let (mode, english) = DIALOG.with_borrow(|state| {
                state
                    .as_ref()
                    .map_or((Mode::About, false), |dialog| (dialog.mode, dialog.english))
            });
            match id {
                UPDATE_ACTION if mode == Mode::Updates => {
                    let owner = APP.with_borrow(|app| app.window);
                    if crate::updater_ui::action(owner) {
                        // SAFETY: the dialog owns this HWND.
                        unsafe {
                            DestroyWindow(window);
                        }
                    } else {
                        refresh_updates();
                    }
                }
                UPDATE_AUTO if mode == Mode::Updates => crate::updater_ui::toggle_automatic(),
                CLOSE => {
                    // SAFETY: dialog owns this window.
                    unsafe {
                        DestroyWindow(window);
                    }
                }
                SUPPORT => {
                    let _ = open_url(window, SUPPORT_URL, english);
                }
                SOURCE => {
                    if let Some(url) = public_urls::SOURCE {
                        let _ = open_url(window, url, english);
                    }
                }
                ISSUE => {
                    if let Some(url) = public_urls::ISSUES {
                        let _ = open_url(window, url, english);
                    }
                }
                LEGAL_TEXT if mode == Mode::Licenses => {
                    if !open_installed_notices(window) {
                        DIALOG.with_borrow_mut(|state| {
                            if let Some(dialog) = state.as_mut() {
                                dialog.notice = "__legal_text__".into();
                            }
                        });
                        // SAFETY: the modal loop opens the local GPL text after closing.
                        unsafe {
                            DestroyWindow(window);
                        }
                    }
                }
                LICENSES if mode == Mode::About => {
                    DIALOG.with_borrow_mut(|state| {
                        if let Some(dialog) = state.as_mut() {
                            dialog.notice = "__licenses__".into();
                        }
                    });
                    // SAFETY: the open loop reopens the licenses dialog after return.
                    unsafe {
                        DestroyWindow(window);
                    }
                }
                _ => {}
            }
            0
        }
        0x100 if w == 27 => {
            // SAFETY: dialog owns this window.
            unsafe {
                DestroyWindow(window);
            }
            0
        }
        0x10 => {
            // SAFETY: release owned resources on close.
            unsafe {
                DIALOG.with_borrow_mut(|state| {
                    state.take();
                });
                DestroyWindow(window);
            }
            0
        }
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}

fn show(owner: H, mode: Mode, english: bool) -> bool {
    let style = 0x82C8_0000;
    let (width, height) = size(mode);
    let bounds = fit_window(owner, style, 0, width, height, None);
    // SAFETY: the class is registered at startup and the title is copied.
    unsafe {
        let window = app_popup(
            owner,
            "RSPDFHelp",
            title(mode, english),
            style,
            bounds,
            null_mut(),
        );
        if window == 0 {
            return false;
        }
        let (effective, colors) = APP.with_borrow(|app| (app.effective, app.colors));
        DIALOG.with_borrow_mut(|state| {
            *state = Some(Dialog {
                window,
                mode,
                english,
                dpi: dpi_of(window),
                notice: String::new(),
                logo: (mode == Mode::About).then(logo_bitmap).flatten(),
                paint_buffer: None,
            });
        });
        crate::theme::caption(window, effective, colors);
        match mode {
            Mode::About => {
                button(
                    window,
                    label(english, "Código fuente", "Source code"),
                    [24, 316, 160, 34],
                    SOURCE,
                );
                button(
                    window,
                    label(english, "Informar de un problema", "Report an issue"),
                    [194, 316, 190, 34],
                    ISSUE,
                );
                button(
                    window,
                    label(english, "Apoyar el proyecto", "Support the project"),
                    [24, 360, 190, 34],
                    SUPPORT,
                );
                button(
                    window,
                    label(english, "Licencias y avisos", "Licenses and notices"),
                    [226, 360, 160, 34],
                    LICENSES,
                );
                button(
                    window,
                    label(english, "Cerrar", "Close"),
                    [398, 360, 98, 34],
                    CLOSE,
                );
            }
            Mode::Licenses => {
                button(
                    window,
                    label(english, "Textos legales completos", "Complete legal texts"),
                    [24, height - 58, 210, 34],
                    LEGAL_TEXT,
                );
                button(
                    window,
                    label(english, "Cerrar", "Close"),
                    [width - 122, height - 58, 98, 34],
                    CLOSE,
                );
            }
            Mode::LegalText => {
                // SAFETY: dialog owns the read-only multiline edit.
                tools::control(
                    window,
                    "EDIT",
                    &GPL_LICENSE.replace("\r\n", "\n").replace('\n', "\r\n"),
                    MULTILINE,
                    24,
                    48,
                    width - 48,
                    height - 136,
                    10,
                );
                button(
                    window,
                    label(english, "Cerrar", "Close"),
                    [width - 122, height - 58, 98, 34],
                    CLOSE,
                );
            }
            Mode::Updates => {
                tools::control(
                    window,
                    "EDIT",
                    "",
                    MULTILINE,
                    24,
                    64,
                    width - 48,
                    232,
                    UPDATE_STATUS,
                );
                if rspdf::update::enabled() {
                    button(window, "", [24, height - 58, 128, 34], UPDATE_AUTO);
                    button(window, "", [165, height - 58, 150, 34], UPDATE_ACTION);
                }
                button(window, "", [width - 155, height - 58, 130, 34], CLOSE);
                refresh_updates();
            }
            Mode::Source | Mode::Issue => {
                button(
                    window,
                    label(english, "Cerrar", "Close"),
                    [width - 122, height - 58, 98, 34],
                    CLOSE,
                );
            }
        }
        EnableWindow(owner, 0);
        ShowWindow(window, 5);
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
                DestroyWindow(window);
            } else if IsDialogMessageW(window, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if mode == Mode::Updates {
            crate::updater_ui::cancel();
        }
        let reopen = DIALOG.with_borrow_mut(|state| {
            match (
                mode,
                state.take().as_ref().map(|dialog| dialog.notice.as_str()),
            ) {
                (Mode::About, Some("__licenses__")) => Some(Mode::Licenses),
                (Mode::Licenses, Some("__legal_text__")) => Some(Mode::LegalText),
                _ => None,
            }
        });
        if let Some(next) = reopen {
            EnableWindow(owner, 1);
            return show(owner, next, english);
        }
        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
        true
    }
}

pub fn refresh_updates() {
    let Some((window, english)) = DIALOG.with_borrow(|state| {
        state
            .as_ref()
            .filter(|d| d.mode == Mode::Updates)
            .map(|d| (d.window, d.english))
    }) else {
        return;
    };
    let (mut status, action, available, auto, busy) = crate::updater_ui::display(english);
    if let Some(url) = public_urls::DOWNLOADS
        && rspdf::update::channel() == rspdf::update::Channel::Standalone
        && !rspdf::update::enabled()
    {
        status.push_str(if english {
            "\n\nDownloads: "
        } else {
            "\n\nDescargas: "
        });
        status.push_str(url);
    }
    let close = if busy {
        label(english, "Cancelar", "Cancel")
    } else {
        label(english, "Más tarde", "Later")
    };
    // SAFETY: this dialog owns the child controls and Windows copies their text.
    unsafe {
        for (id, text) in [
            (UPDATE_STATUS, status.as_str()),
            (UPDATE_ACTION, action),
            (UPDATE_AUTO, auto),
            (CLOSE, close),
        ] {
            let child = crate::GetDlgItem(window, id as i32);
            if child != 0 {
                SetWindowTextW(child, wide(&text.replace('\n', "\r\n")).as_ptr());
            }
        }
        let control = crate::GetDlgItem(window, UPDATE_ACTION as i32);
        if control != 0 {
            EnableWindow(control, i32::from(available));
        }
    }
}

const GPL_LICENSE: &str = include_str!("../LICENSE-RSPDF");
const COPYRIGHT: &str = "Copyright (c) 2026 RSPDF contributors";

fn open_installed_notices(owner: H) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(root) = exe.parent() else {
        return false;
    };
    let directory = root.join("licenses");
    if !directory.join("LICENSE").is_file()
        || !directory.join("pdfium-notices").join("LICENSE").is_file()
    {
        return false;
    }
    let path: Vec<u16> = directory.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the local directory path is terminated and no parameters are passed.
    unsafe {
        ShellExecuteW(
            owner,
            wide("open").as_ptr(),
            path.as_ptr(),
            null_mut(),
            null_mut(),
            1,
        ) > 32
    }
}

pub fn open_command(owner: H, command: usize) {
    let english = APP.with_borrow(|app| app.english);
    match command {
        CMD_CHECK_UPDATES => {
            crate::updater_ui::check();
            show(owner, Mode::Updates, english);
        }
        CMD_ABOUT => {
            show(owner, Mode::About, english);
        }
        CMD_SOURCE => match public_urls::SOURCE {
            Some(url) => {
                let _ = open_url(owner, url, english);
            }
            None => {
                show(owner, Mode::Source, english);
            }
        },
        CMD_REPORT_ISSUE => match public_urls::ISSUES {
            Some(url) => {
                let _ = open_url(owner, url, english);
            }
            None => {
                show(owner, Mode::Issue, english);
            }
        },
        CMD_SUPPORT => {
            let _ = open_url(owner, SUPPORT_URL, english);
        }
        CMD_LICENSES => {
            show(owner, Mode::Licenses, english);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn support_link_and_licenses_follow_the_project_contract() {
        assert_eq!(SUPPORT_URL, "https://github.com/sponsors/zerfert");
        assert_eq!(VERSION, env!("CARGO_PKG_VERSION"));
        assert_eq!(
            public_urls::SOURCE,
            Some("https://github.com/zerfert/RSPDF")
        );
        assert_eq!(
            public_urls::ISSUES,
            Some("https://github.com/zerfert/RSPDF/issues")
        );
        assert!(GPL_LICENSE.contains("GNU GENERAL PUBLIC LICENSE"));
        assert!(GPL_LICENSE.contains("END OF TERMS AND CONDITIONS"));
        assert!(GPL_LICENSE.ends_with(include_str!("../LICENSE-EXCEPTION")));
    }
}
