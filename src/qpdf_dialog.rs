use crate::{APP, PALETTE, choose_pdf_save_path, chrome, compress_dialog, tools, wide, win::*};
use crate::{GetDlgItem, IsWindow};
use rspdf::{
    engine::{Cancellation, Password, PdfError, clear_secret},
    experimental_qpdf::{Prepared, Protection, prepare},
};
use std::{
    cell::RefCell,
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    thread,
};

pub const OPTIMIZE: usize = 752;
pub const PROTECT: usize = 753;

enum Event {
    Progress(u8),
    Ready(Result<Prepared, PdfError>),
    Saved(Prepared, Result<(), PdfError>),
}

struct Dialog {
    source: PathBuf,
    encryption: bool,
    english: bool,
    pending: Option<Receiver<Event>>,
    cancel: Cancellation,
    result: Option<Prepared>,
}

thread_local! { static CURRENT: RefCell<Option<Dialog>> = const { RefCell::new(None) }; }

fn label(english: bool, es: &str, en: &str) -> String {
    if english { en } else { es }.into()
}

fn set(window: H, id: i32, text: &str) {
    // SAFETY: child ID belongs to this live dialog, and the buffer is terminated.
    unsafe { SetWindowTextW(GetDlgItem(window, id), wide(text).as_ptr()) };
}

fn enable(window: H, id: i32, on: bool) {
    // SAFETY: live dialog and child ID.
    unsafe { EnableWindow(GetDlgItem(window, id), i32::from(on)) };
}

fn take_password(window: H, id: i32) -> Option<Password> {
    let mut units = [0u16; 128];
    // SAFETY: a masked edit is read into a writable bounded buffer.
    let length = unsafe {
        GetWindowTextW(
            GetDlgItem(window, id),
            units.as_mut_ptr(),
            units.len() as i32,
        )
    };
    set(window, id, "");
    let secret = String::from_utf16(&units[..length.max(0) as usize]);
    clear_secret(&mut units);
    secret.ok().and_then(Password::from_text)
}

fn checked(window: H, id: i32) -> bool {
    // SAFETY: child is a live checkbox.
    unsafe { SendMessageW(GetDlgItem(window, id), 0xF0, 0, 0) == 1 }
}

fn sync(window: H, dialog: &Dialog) {
    let idle = dialog.pending.is_none();
    enable(window, 1, idle);
    for id in 20..=25 {
        enable(window, id, idle && dialog.result.is_none());
    }
    let primary = if dialog.result.is_some() {
        label(dialog.english, "Guardar copia", "Save copy")
    } else if dialog.encryption {
        label(dialog.english, "Proteger", "Protect")
    } else {
        label(dialog.english, "Optimizar", "Optimize")
    };
    set(window, 1, &primary);
    set(
        window,
        2,
        &if !idle {
            label(dialog.english, "Cancelar", "Cancel")
        } else if dialog.result.is_some() {
            label(dialog.english, "Descartar", "Discard")
        } else {
            label(dialog.english, "Cerrar", "Close")
        },
    );
}

fn start(window: H) {
    let save = CURRENT.with_borrow(|slot| {
        slot.as_ref().and_then(|d| {
            (d.result.is_some() && d.pending.is_none()).then(|| (d.english, d.source.clone()))
        })
    });
    let destination = if let Some((english, path)) = save {
        let Some(path) = choose_pdf_save_path(window, english, "RSPDF-copia.pdf", path.parent())
        else {
            return;
        };
        Some(path)
    } else {
        None
    };

    CURRENT.with_borrow_mut(|slot| {
        let Some(d) = slot.as_mut().filter(|d| d.pending.is_none()) else {
            return;
        };
        let (send, receive) = mpsc::channel();
        let cancel = Cancellation::default();
        d.cancel = cancel.clone();
        if let Some(destination) = destination {
            let Some(mut prepared) = d.result.take() else {
                return;
            };
            thread::spawn(move || {
                let result = prepared.save(&destination, &cancel);
                let _ = send.send(Event::Saved(prepared, result));
            });
            set(
                window,
                30,
                &label(
                    d.english,
                    "Validando y guardando copia…",
                    "Validating and saving copy…",
                ),
            );
        } else {
            let protection = if d.encryption {
                let user = take_password(window, 20);
                let repeat = take_password(window, 21);
                let owner = take_password(window, 22);
                match (user, repeat, owner) {
                    (Some(user), Some(repeat), Some(owner))
                        if user.as_c_str() == repeat.as_c_str() =>
                    {
                        match Protection::new(
                            user,
                            owner,
                            checked(window, 23),
                            checked(window, 24),
                            checked(window, 25),
                        ) {
                            Ok(protection) => Some(protection),
                            Err(error) => {
                                set(window, 30, &crate::visible_error(error, d.english));
                                return;
                            }
                        }
                    }
                    _ => {
                        set(
                            window,
                            30,
                            &label(
                                d.english,
                                "Revisa la confirmación y la contraseña de propietario.",
                                "Check the confirmation and owner password.",
                            ),
                        );
                        return;
                    }
                }
            } else {
                None
            };
            let source = d.source.clone();
            thread::spawn(move || {
                let result = std::env::current_exe()
                    .map_err(|error| PdfError::Access(error.to_string()))
                    .and_then(|exe| {
                        prepare(
                            &source,
                            &exe.with_file_name("pdfium.dll"),
                            protection,
                            &cancel,
                            |phase| {
                                let _ = send.send(Event::Progress(phase));
                            },
                        )
                    });
                let _ = send.send(Event::Ready(result));
            });
            set(
                window,
                30,
                &label(
                    d.english,
                    "Importando una copia privada…",
                    "Importing a private copy…",
                ),
            );
        }
        d.pending = Some(receive);
        sync(window, d);
    });
}

fn poll(window: H) {
    CURRENT.with_borrow_mut(|slot| {
        let Some(d) = slot else {
            return;
        };
        while let Some(receiver) = &d.pending {
            let event = match receiver.try_recv() {
                Ok(event) => event,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Event::Ready(Err(PdfError::Backend("Worker stopped".into())))
                }
            };
            match event {
                Event::Progress(phase) => {
                    let text = match phase {
                        1 => label(
                            d.english,
                            "1/4 · Inspección aislada",
                            "1/4 · Isolated inspection",
                        ),
                        2 => label(d.english, "2/4 · Procesando el PDF", "2/4 · Processing PDF"),
                        3 => label(
                            d.english,
                            "3/4 · Validando el resultado",
                            "3/4 · Validating result",
                        ),
                        _ => label(
                            d.english,
                            "4/4 · Resultado validado",
                            "4/4 · Result validated",
                        ),
                    };
                    set(window, 30, &text);
                }
                Event::Ready(result) => {
                    d.pending = None;
                    match result {
                        Ok(prepared) => {
                            let size = prepared.bytes() as u64;
                            let original = prepared.original_bytes;
                            let delta = (size as f64 / original as f64 - 1.0) * 100.0;
                            let trend = if delta > 0.0 {
                                label(d.english, "aumento", "increase")
                            } else {
                                label(d.english, "reducción", "reduction")
                            };
                            set(
                                window,
                                30,
                                &format!(
                                    "{} → {} · {:.1}% {trend}",
                                    compress_dialog::human_bytes(original),
                                    compress_dialog::human_bytes(size),
                                    delta.abs()
                                ),
                            );
                            d.result = Some(prepared);
                        }
                        Err(error) => set(window, 30, &crate::visible_error(error, d.english)),
                    }
                    sync(window, d);
                }
                Event::Saved(prepared, result) => {
                    d.pending = None;
                    match result {
                        Ok(()) => set(
                            window,
                            30,
                            &label(d.english, "Copia guardada.", "Copy saved."),
                        ),
                        Err(error) => {
                            d.result = Some(prepared);
                            set(window, 30, &crate::visible_error(error, d.english));
                        }
                    }
                    sync(window, d);
                }
            }
        }
    });
}

fn close(window: H) {
    let running = CURRENT.with_borrow(|slot| {
        slot.as_ref().is_some_and(|d| {
            if d.pending.is_some() {
                d.cancel.cancel();
                set(window, 30, &label(d.english, "Cancelando…", "Cancelling…"));
                true
            } else {
                false
            }
        })
    });
    if !running {
        // SAFETY: the window belongs to this modal loop.
        unsafe { DestroyWindow(window) };
    }
}

pub unsafe extern "system" fn handle(window: H, msg: u32, w: usize, l: H) -> H {
    match msg {
        0x14 => 1,
        0x0f => {
            // SAFETY: DC and rect belong to this paint session.
            unsafe {
                let mut ps = [0; 9];
                let mut rect = [0; 4];
                let dc = BeginPaint(window, &mut ps);
                GetClientRect(window, &mut rect);
                chrome::fill(dc, rect, PALETTE.get().surface);
                EndPaint(window, &ps);
            }
            0
        }
        0x0132..=0x0138 => {
            let palette = PALETTE.get();
            // SAFETY: w is the control color DC.
            unsafe {
                let background = if msg == 0x0133 {
                    palette.panel
                } else {
                    palette.surface
                };
                SetTextColor(w as H, palette.text);
                SetBkColor(w as H, background);
                SetDCBrushColor(w as H, background);
                GetStockObject(18)
            }
        }
        0x2b if l != 0 => {
            // SAFETY: WM_DRAWITEM supplies a live DRAWITEMSTRUCT.
            let item = unsafe { &*(l as *const DrawItem) };
            let mut text = [0u16; 96];
            let len = unsafe { GetWindowTextW(item.window, text.as_mut_ptr(), text.len() as i32) };
            crate::draw_dialog_button(
                item,
                &String::from_utf16_lossy(&text[..len.max(0) as usize]),
                item.control == 1,
                PALETTE.get(),
            );
            1
        }
        0x111 if w & 0xffff == 1 => {
            start(window);
            0
        }
        0x111 if w & 0xffff == 2 => {
            close(window);
            0
        }
        0x10 => {
            close(window);
            0
        }
        _ => unsafe { DefWindowProcW(window, msg, w, l) },
    }
}

pub fn open(owner: H, encryption: bool) {
    if !rspdf::experimental_qpdf::enabled() || CURRENT.with_borrow(Option::is_some) {
        return;
    }
    let english = APP.with_borrow(|app| app.english);
    let selected = tools::pick_pdfs(owner);
    let [source] = selected.as_slice() else {
        return;
    };
    let title = if encryption {
        label(
            english,
            "Protección AES-256 (experimental)",
            "AES-256 protection (experimental)",
        )
    } else {
        label(
            english,
            "Optimización estructural (experimental)",
            "Structural optimization (experimental)",
        )
    };
    let height = if encryption { 440 } else { 250 };
    let window = tools::open_dialog_window("RSPDFExperimentalQpdf", &title, owner, 610, height);
    if window == 0 {
        return;
    }
    CURRENT.with_borrow_mut(|slot| {
        *slot = Some(Dialog {
            source: source.clone(),
            encryption,
            english,
            pending: None,
            cancel: Cancellation::default(),
            result: None,
        })
    });
    // SAFETY: this modal loop owns the window, its controls and focus.
    unsafe {
        tools::control(window, "STATIC", &title, 0, 24, 22, 555, 32, 10);
        tools::control(
            window,
            "STATIC",
            &source.file_name().unwrap_or_default().to_string_lossy(),
            0x4000,
            24,
            65,
            555,
            28,
            11,
        );
        if encryption {
            for (index, (es, en)) in [
                ("Contraseña de apertura", "Open password"),
                ("Confirmación", "Confirm password"),
                ("Contraseña de propietario", "Owner password"),
            ]
            .into_iter()
            .enumerate()
            {
                let y = 105 + index as i32 * 40;
                tools::control(
                    window,
                    "STATIC",
                    &label(english, es, en),
                    0,
                    24,
                    y + 4,
                    260,
                    24,
                    40 + index,
                );
                let field = tools::control(
                    window,
                    "EDIT",
                    "",
                    0x10000 | 0x20 | 0x80,
                    290,
                    y,
                    285,
                    28,
                    20 + index,
                );
                SendMessageW(field, 0xc5, 127, 0);
            }
            for (index, (es, en)) in [
                ("Copiar", "Copy"),
                ("Imprimir", "Print"),
                ("Modificar", "Modify"),
            ]
            .into_iter()
            .enumerate()
            {
                tools::control(
                    window,
                    "BUTTON",
                    &label(english, es, en),
                    0x10000 | 3,
                    24 + index as i32 * 170,
                    237,
                    160,
                    26,
                    23 + index,
                );
            }
            tools::control(
                window,
                "STATIC",
                &label(
                    english,
                    "Las restricciones de permisos dependen del lector PDF.",
                    "Permission restrictions depend on the PDF reader.",
                ),
                0,
                24,
                282,
                550,
                30,
                15,
            );
        } else {
            tools::control(
                window,
                "STATIC",
                &label(
                    english,
                    "Reescribe la estructura PDF sin recomprimir imágenes.",
                    "Rewrites PDF structure without recompressing images.",
                ),
                0,
                24,
                108,
                550,
                32,
                15,
            );
        }
        let bottom = if encryption { 354 } else { 164 };
        tools::control(window, "STATIC", "", 0, 24, bottom - 34, 550, 34, 30);
        tools::control(window, "BUTTON", "", 0x10000, 315, bottom, 132, 36, 1);
        tools::control(window, "BUTTON", "", 0x10000, 455, bottom, 120, 36, 2);
        CURRENT.with_borrow(|slot| sync(window, slot.as_ref().expect("dialog state")));
        EnableWindow(owner, 0);
        SetFocus(GetDlgItem(window, if encryption { 20 } else { 1 }));
        #[link(name = "user32")]
        unsafe extern "system" {
            fn SetTimer(window: H, id: usize, interval: u32, callback: H) -> usize;
        }
        SetTimer(window, 1, 45, 0);
        let mut msg = Msg::default();
        while IsWindow(window) != 0 {
            let result = GetMessageW(&mut msg, 0, 0, 0);
            if result <= 0 {
                CURRENT.with_borrow(|slot| {
                    if let Some(d) = slot {
                        d.cancel.cancel();
                    }
                });
                DestroyWindow(window);
                if result == 0 {
                    PostQuitMessage(msg.w as i32);
                }
                break;
            }
            if msg.window == window && msg.id == 0x113 {
                poll(window);
            } else if (msg.window == window || IsChild(window, msg.window) != 0)
                && msg.id == 0x100
                && msg.w == 27
            {
                close(window);
            } else if IsDialogMessageW(window, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        CURRENT.with_borrow_mut(|slot| *slot = None);
        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
    }
}
