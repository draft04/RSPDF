use crate::{APP, PALETTE, chrome, design::metrics::pixels, tools, wide, win::*};
use crate::{GetDlgItem, GetWindowTextLengthW, IsWindow};
use rspdf::engine::{AnnotationColor, TextFont};
use std::{
    cell::RefCell,
    ptr::{null, null_mut},
};
#[link(name = "user32")]
unsafe extern "system" {
    fn GetWindow(window: H, command: u32) -> H;
}

const TAB: u32 = 0x10000;
const EDIT: u32 = TAB | 0x80;
const ENTRY: usize = 10;
const FONT: usize = 20;
const SIZE: usize = 21;
const MARGIN: usize = 22;
const START: usize = 23;
const ABSOLUTE: usize = 24;
const RELATIVE: usize = 25;
const COLOR: usize = 30;
const PAGE_MODE: usize = 60;
const PAGE_FIRST: usize = 61;
const PAGE_LAST: usize = 62;
const PAGE_LABEL: usize = 63;
const PAGE_LAST_LABEL: usize = 64;
const PAGE_LIST: usize = 65;
const PAGE_HINT: usize = 66;
const STATUS: usize = 90;
const FONT_OPTION: usize = 100;
const PAGE_OPTION: usize = 120;
const WIDTH: i32 = 900;
const HEIGHT: i32 = 620;

const COLORS: [AnnotationColor; 5] = [
    AnnotationColor {
        red: 70,
        green: 100,
        blue: 150,
        alpha: 255,
    },
    AnnotationColor {
        red: 24,
        green: 24,
        blue: 24,
        alpha: 255,
    },
    AnnotationColor {
        red: 24,
        green: 82,
        blue: 166,
        alpha: 255,
    },
    AnnotationColor {
        red: 178,
        green: 38,
        blue: 48,
        alpha: 255,
    },
    AnnotationColor {
        red: 28,
        green: 122,
        blue: 74,
        alpha: 255,
    },
];

fn label(en: bool, es: &'static str, english: &'static str) -> &'static str {
    if en { english } else { es }
}

fn font_options() -> [&'static str; 9] {
    TextFont::ALL.map(|font| font.name().to_str().unwrap_or_default())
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

struct PagePicker {
    total: u32,
    current: u32,
}

impl PagePicker {
    fn visibility(window: H, en: bool) {
        let mode = choice(window, PAGE_MODE);
        let caption = if mode == 2 {
            label(en, "Página", "Page")
        } else {
            label(en, "Desde", "From")
        };
        // SAFETY: static label does not retain the string.
        unsafe {
            SetWindowTextW(
                GetDlgItem(window, PAGE_LABEL as i32),
                wide(caption).as_ptr(),
            );
        }
        for (id, show) in [
            (PAGE_FIRST, matches!(mode, 2 | 3)),
            (PAGE_LABEL, matches!(mode, 2 | 3)),
            (PAGE_LAST, mode == 3),
            (PAGE_LAST_LABEL, mode == 3),
            (PAGE_LIST, mode == 4),
            (PAGE_HINT, mode == 4),
        ] {
            // SAFETY: control belongs to this dialog.
            unsafe {
                ShowWindow(GetDlgItem(window, id as i32), if show { 5 } else { 0 });
            }
        }
    }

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
            4 => field(window, PAGE_LIST)
                .split(',')
                .map(page)
                .collect::<Option<Vec<_>>>()?,
            _ => return None,
        };
        pages.sort_unstable();
        pages.dedup();
        (!pages.is_empty()).then_some(pages)
    }
}

struct Dialog {
    english: bool,
    dpi: i32,
    picker: PagePicker,
    page: [f64; 2],
    page_thumbnail: Option<chrome::PreviewBitmap>,
    paint_buffer: Option<PaintBuffer>,
    relative: bool,
    result: Option<Settings>,
}

pub struct Settings {
    pub pages: Vec<u32>,
    pub entries: Vec<(u8, String)>,
    pub font: TextFont,
    pub size: f32,
    pub color: AnnotationColor,
    pub margin: f64,
    pub start: u32,
    pub relative: bool,
}

thread_local! { static DIALOG: RefCell<Option<Dialog>> = const { RefCell::new(None) }; }

fn dpi_of(window: H) -> i32 {
    // SAFETY: live window handle.
    unsafe { GetDpiForWindow(window).max(96) as i32 }
}

fn field(window: H, id: usize) -> String {
    // SAFETY: bounded local buffer for a live child control.
    unsafe {
        let edit = GetDlgItem(window, id as i32);
        let length = GetWindowTextLengthW(edit).clamp(0, 65_536) as usize;
        let mut buf = vec![0u16; length + 1];
        let count = GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..count.max(0) as usize])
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

fn number(window: H, id: usize, range: std::ops::RangeInclusive<f64>) -> Option<f64> {
    let value = field(window, id)
        .trim()
        .replace(',', ".")
        .parse::<f64>()
        .ok()?;
    range.contains(&value).then_some(value)
}

fn status(window: H, message: &str) {
    // SAFETY: static child receives a synchronous terminated string.
    unsafe {
        SetWindowTextW(GetDlgItem(window, STATUS as i32), wide(message).as_ptr());
    }
}

fn control(window: H, class: &str, text: &str, style: u32, rect: [i32; 4], id: usize) -> H {
    let [x, y, w, h] = rect;
    // SAFETY: dialog owns its child controls.
    unsafe { tools::control(window, class, text, style, x, y, w, h, id) }
}

fn menu(window: H, id: usize, base: usize, names: &[&'static str]) {
    let current = choice(window, id);
    let entries: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(index, &name)| (base + index, name, true, current == index))
        .collect();
    // SAFETY: live child button of this dialog.
    let button = unsafe { GetDlgItem(window, id as i32) };
    crate::overflow::show(window, button, &entries);
}

fn controls(window: H, en: bool) {
    let tr = |es, english| label(en, es, english);
    let caption = |text, rect, id| control(window, "STATIC", text, 0, rect, id);
    let edit = |text, rect, id| control(window, "EDIT", text, EDIT, rect, id);
    let button = |text, rect, id| control(window, "BUTTON", text, TAB, rect, id);
    let columns = if en {
        ["Header left", "Header center", "Header right"]
    } else {
        ["Encabezado izq.", "Encabezado centro", "Encabezado der."]
    };
    for (index, text) in columns.into_iter().enumerate() {
        let x = 20 + index as i32 * 142;
        caption(text, [x, 16, 136, 18], 0);
        edit("", [x, 36, 132, 26], ENTRY + index);
    }
    let columns = if en {
        ["Footer left", "Footer center", "Footer right"]
    } else {
        ["Pie izquierdo", "Pie centro", "Pie derecho"]
    };
    for (index, text) in columns.into_iter().enumerate() {
        let x = 20 + index as i32 * 142;
        caption(text, [x, 72, 136, 18], 0);
        edit("", [x + 7, 100, 118, 21], ENTRY + 3 + index);
    }
    caption(tr("Fuente", "Font"), [20, 148, 140, 18], 0);
    let default_font = TextFont::ALL
        .iter()
        .position(|font| *font == TextFont::Helvetica)
        .unwrap_or(0);
    button(font_options()[default_font], [20, 168, 140, 31], FONT);
    caption(tr("Tamaño (pt)", "Size (pt)"), [172, 148, 70, 18], 0);
    edit("10", [179, 174, 55, 21], SIZE);
    caption(tr("Color", "Color"), [250, 148, 110, 18], 0);
    let names = if en {
        ["Slate", "Black", "Blue", "Red", "Green"]
    } else {
        ["Pizarra", "Negro", "Azul", "Rojo", "Verde"]
    };
    for (index, name) in names.into_iter().enumerate() {
        button(name, [250 + index as i32 * 24, 168, 24, 28], COLOR + index);
    }
    caption(tr("Margen (pt)", "Margin (pt)"), [370, 148, 72, 18], 0);
    edit("36", [377, 174, 55, 21], MARGIN);
    caption(tr("Numeración", "Numbering"), [20, 218, 130, 18], 0);
    button(tr("Absoluta", "Absolute"), [20, 238, 140, 30], ABSOLUTE);
    button(
        tr("Relativa al rango", "Relative to range"),
        [164, 238, 140, 30],
        RELATIVE,
    );
    caption(tr("Número inicial", "Start number"), [318, 218, 112, 18], 0);
    edit("1", [325, 244, 55, 21], START);
    caption(
        tr(
            "Absoluta: 5–10 de 20. Relativa: 1–6 de 6 en las páginas elegidas.",
            "Absolute: 5–10 of 20. Relative: 1–6 of 6 within selected pages.",
        ),
        [20, 278, 420, 32],
        0,
    );
    caption(tr("Páginas", "Pages"), [20, 322, 410, 19], 0);
    button(page_options(en)[0], [20, 342, 410, 30], PAGE_MODE);
    caption(tr("Desde", "From"), [20, 382, 190, 18], PAGE_LABEL);
    caption(tr("Hasta", "To"), [230, 382, 190, 18], PAGE_LAST_LABEL);
    let _ = control(window, "EDIT", "", EDIT, [27, 404, 190, 21], PAGE_FIRST);
    let _ = control(window, "EDIT", "", EDIT, [237, 404, 190, 21], PAGE_LAST);
    let _ = edit("", [27, 404, 396, 21], PAGE_LIST);
    caption(
        tr(
            "Ejemplo: 1,3,8-10 (hasta 10 000 páginas)",
            "Example: 1,3,8-10 (up to 10,000 pages)",
        ),
        [20, 434, 410, 20],
        PAGE_HINT,
    );
    caption(
        tr(
            "Vista previa con la página en caché. No cambia el PDF hasta Aplicar.",
            "Preview uses the cached page. The PDF changes only on Apply.",
        ),
        [20, 500, 430, 34],
        0,
    );
    caption("", [20, 560, 660, 24], STATUS);
    button(tr("Aplicar", "Apply"), [706, 556, 80, 34], 1);
    button(tr("Cancelar", "Cancel"), [796, 556, 84, 34], 2);
    // SAFETY: initialize page picker option and choices for live children.
    unsafe {
        SetWindowTextW(
            GetDlgItem(window, FONT as i32),
            wide(font_options()[default_font]).as_ptr(),
        );
        SetWindowLongPtrW(GetDlgItem(window, FONT as i32), -21, default_font as H);
        SetWindowLongPtrW(GetDlgItem(window, COLOR as i32), -21, 1);
        SetWindowLongPtrW(GetDlgItem(window, PAGE_MODE as i32), -21, 0);
    }
    PagePicker::visibility(window, en);
}

fn set_choice_text(window: H, id: usize, text: &str) {
    // SAFETY: live child receives terminated label.
    unsafe {
        SetWindowTextW(GetDlgItem(window, id as i32), wide(text).as_ptr());
    }
}

fn preview(window: H, dc: H, dialog: &Dialog) {
    let dpi = dpi_of(window);
    let px = |v| pixels(v, dpi);
    let colors = PALETTE.get();
    let card = [px(470), px(16), px(880), px(588)];
    chrome::rounded(dc, card, colors.panel, px(18));
    chrome::label(
        dc,
        [
            card[0] + px(12),
            card[1],
            card[2] - px(12),
            card[1] + px(31),
        ],
        label(dialog.english, "Vista previa", "Preview"),
        colors.text,
        0x24,
    );
    let [pw, ph] = dialog.page;
    let factor = (f64::from(px(372)) / pw).min(f64::from(px(492)) / ph);
    let width = (pw * factor).round() as i32;
    let height = (ph * factor).round() as i32;
    let x = (card[0] + card[2] - width) / 2;
    let y = card[1] + px(42) + (px(506) - height) / 2;
    let sheet = [x, y, x + width, y + height];
    chrome::fill(
        dc,
        [x - 1, y - 1, x + width + 1, y + height + 1],
        colors.border,
    );
    chrome::fill(dc, sheet, 0x00FF_FFFF);
    if let Some(thumbnail) = &dialog.page_thumbnail {
        thumbnail.paint(dc, sheet, 255, false);
    }
    let Some(size) = number(window, SIZE, 4.0..=144.0) else {
        return;
    };
    let Some(margin) = number(window, MARGIN, 0.0..=150.0) else {
        return;
    };
    let font = TextFont::ALL[choice(window, FONT).min(TextFont::ALL.len() - 1)];
    let color = COLORS[choice(window, COLOR).min(COLORS.len() - 1)];
    let start = number(window, START, 1.0..=1_000_000.0).map_or(1, |v| v as u64);
    let pages = dialog
        .picker
        .pages(window)
        .unwrap_or_else(|| vec![dialog.picker.current]);
    let preview_page = if pages.contains(&dialog.picker.current) {
        dialog.picker.current
    } else {
        pages[0]
    };
    let rank = pages
        .iter()
        .position(|page| *page == preview_page)
        .unwrap_or(0) as u64;
    let displayed = if dialog.relative {
        rank + start
    } else {
        u64::from(preview_page) + start
    };
    let total = if dialog.relative {
        pages.len() as u64 + start - 1
    } else {
        u64::from(dialog.picker.total) + start - 1
    };
    let margin_x = (margin / pw * f64::from(width)).round() as i32;
    let margin_y = (margin / ph * f64::from(height)).round() as i32;
    let font_px = (size / ph * f64::from(height)).round().clamp(7.0, 96.0) as i32;
    let colorref =
        u32::from(color.green) << 8 | u32::from(color.red) | (u32::from(color.blue) << 16);
    // SAFETY: clip overlays to the simulated sheet and restore the DC.
    unsafe {
        let saved = SaveDC(dc);
        if saved != 0 {
            IntersectClipRect(dc, x, y, x + width, y + height);
            for slot in 0usize..6 {
                let template = field(window, ENTRY + slot);
                let template = template.trim();
                if template.is_empty() {
                    continue;
                }
                if template
                    .chars()
                    .any(|ch| ch == '\0' || ch == '\r' || ch == '\n')
                {
                    continue;
                }
                let text = template
                    .replace("{page}", &displayed.to_string())
                    .replace("{total}", &total.to_string());
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                let text_w = (text.chars().count() as f64 * size * 0.52 / pw * f64::from(width))
                    .round() as i32;
                let (left, top) = match (slot % 3, slot < 3) {
                    (0, true) => (x + margin_x, y + margin_y),
                    (1, true) => (x + (width - text_w) / 2, y + margin_y),
                    (2, true) => (x + width - margin_x - text_w, y + margin_y),
                    (0, false) => (x + margin_x, y + height - margin_y - font_px),
                    (1, false) => (x + (width - text_w) / 2, y + height - margin_y - font_px),
                    _ => (
                        x + width - margin_x - text_w,
                        y + height - margin_y - font_px,
                    ),
                };
                let rect = [left, top, left + text_w.max(font_px), top + font_px];
                chrome::preview_text(dc, rect, text, colorref, (font, font_px));
            }
            RestoreDC(dc, saved);
        }
    }
}

fn warning(window: H) -> Option<&'static str> {
    let en = DIALOG.with_borrow(|state| state.as_ref().is_some_and(|d| d.english));
    let pw = DIALOG.with_borrow(|state| state.as_ref().map(|d| d.page[0]))?;
    let size = number(window, SIZE, 4.0..=144.0)?;
    let margin = number(window, MARGIN, 0.0..=150.0)?;
    let available = (pw - 2.0 * margin).max(1.0);
    let mut total = 0.0;
    for slot in 0usize..6 {
        let text = field(window, ENTRY + slot)
            .trim()
            .replace("{page}", "10")
            .replace("{total}", "10");
        let width = text.chars().count() as f64 * size * 0.52;
        if slot < 3
            && width > available * 0.5
            && (slot == 1 || field(window, ENTRY + 1).trim().is_empty())
        {
            return Some(label(
                en,
                "Aviso: el texto puede solaparse o no caber.",
                "Warning: text may overlap or not fit.",
            ));
        }
        total += width;
    }
    if total > available * 3.0 {
        return Some(label(
            en,
            "Aviso: el texto puede solaparse o no caber.",
            "Warning: text may overlap or not fit.",
        ));
    }
    None
}

fn paint_button(item: &DrawItem, dialog: &Dialog) {
    let colors = PALETTE.get();
    let dpi = dpi_of(item.window);
    let px = |v| pixels(v, dpi);
    let id = item.control as usize;
    let [l, t, r, b] = item.rect;
    let text = {
        let mut buf = [0u16; 160];
        // SAFETY: bounded buffer for the live button label.
        let len = unsafe { GetWindowTextW(item.window, buf.as_mut_ptr(), buf.len() as i32) };
        String::from_utf16_lossy(&buf[..len.max(0) as usize])
    };
    if (COLOR..COLOR + 5).contains(&id) {
        let selected = choice(parent_of(item.window), COLOR) == id - COLOR;
        let hot = item.state & 1 != 0;
        let bg = if selected || hot {
            colors.selection
        } else {
            colors.panel
        };
        let color = COLORS[id - COLOR];
        let swatch =
            u32::from(color.red) | (u32::from(color.green) << 8) | (u32::from(color.blue) << 16);
        chrome::fill(item.dc, item.rect, colors.surface);
        chrome::rounded(item.dc, item.rect, bg, px(8));
        chrome::discs(
            item.dc,
            [(l + r) / 2, (t + b) / 2, px(9)],
            bg,
            [(100, swatch), (0, swatch), (0, swatch)],
        );
    } else if id == ABSOLUTE || id == RELATIVE {
        let selected = (id == ABSOLUTE && !dialog.relative) || (id == RELATIVE && dialog.relative);
        crate::draw_dialog_button(item, &text, selected, colors);
    } else if matches!(id, FONT | PAGE_MODE) {
        crate::draw_dialog_button(item, "", false, colors);
        chrome::label(
            item.dc,
            [l + px(9), t, r - px(18), b],
            &text,
            colors.text,
            0x8024,
        );
        chrome::label(
            item.dc,
            [r - px(21), t, r, b],
            "⌄",
            colors.secondary_text,
            0x25,
        );
    } else {
        crate::draw_dialog_button(item, &text, id == 1, colors);
    }
    if item.state & 0x10 != 0 {
        // SAFETY: draws focus within the owner-draw rectangle.
        unsafe {
            DrawFocusRect(item.dc, &[l + 2, t + 2, r - 2, b - 2]);
        }
    }
}

fn parent_of(window: H) -> H {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetParent(window: H) -> H;
    }
    // SAFETY: retrieves parent of a live child window.
    unsafe { GetParent(window) }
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
                        let paint = |dc| {
                            let colors = PALETTE.get();
                            chrome::fill(dc, rect, colors.surface);
                            preview(window, dc, dialog);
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
            let en = DIALOG.with_borrow(|state| state.as_ref().is_some_and(|d| d.english));
            match (id, notification) {
                (2, 0) => {
                    unsafe {
                        DestroyWindow(window);
                    }
                    return 0;
                }
                (1, 0) => {
                    let close = DIALOG.with_borrow_mut(|state| {
                        let Some(dialog) = state else {
                            return false;
                        };
                        let Some(pages) = dialog.picker.pages(window) else {
                            status(
                                window,
                                label(
                                    dialog.english,
                                    "Selecciona páginas existentes (1–10 000 por operación).",
                                    "Choose valid pages (up to 10,000 per operation).",
                                ),
                            );
                            return false;
                        };
                        let mut entries = Vec::new();
                        for slot in 0usize..6 {
                            let text = field(window, ENTRY + slot).trim().to_owned();
                            if !text.is_empty() {
                                if text.chars().count() > 256
                                    || text
                                        .chars()
                                        .any(|ch| ch == '\0' || ch == '\r' || ch == '\n')
                                {
                                    status(
                                        window,
                                        label(
                                            dialog.english,
                                            "Cada texto admite hasta 256 caracteres en una línea.",
                                            "Each text allows up to 256 single-line characters.",
                                        ),
                                    );
                                    return false;
                                }
                                entries.push((slot as u8, text));
                            }
                        }
                        if entries.is_empty() {
                            status(
                                window,
                                label(
                                    dialog.english,
                                    "Escribe al menos un encabezado, pie o número.",
                                    "Enter at least one header, footer, or number.",
                                ),
                            );
                            return false;
                        }
                        let Some(size) = number(window, SIZE, 4.0..=144.0) else {
                            status(
                                window,
                                label(dialog.english, "Tamaño: 4 a 144 pt.", "Size: 4 to 144 pt."),
                            );
                            return false;
                        };
                        let Some(margin) = number(window, MARGIN, 0.0..=150.0) else {
                            status(
                                window,
                                label(
                                    dialog.english,
                                    "Margen: 0 a 150 pt.",
                                    "Margin: 0 to 150 pt.",
                                ),
                            );
                            return false;
                        };
                        let Some(start) = number(window, START, 1.0..=1_000_000.0) else {
                            status(
                                window,
                                label(
                                    dialog.english,
                                    "Número inicial: 1 a 1 000 000.",
                                    "Start number: 1 to 1,000,000.",
                                ),
                            );
                            return false;
                        };
                        dialog.result = Some(Settings {
                            pages,
                            entries,
                            font: TextFont::ALL[choice(window, FONT).min(TextFont::ALL.len() - 1)],
                            size: size as f32,
                            color: COLORS[choice(window, COLOR).min(COLORS.len() - 1)],
                            margin,
                            start: start as u32,
                            relative: dialog.relative,
                        });
                        true
                    });
                    if close {
                        unsafe {
                            DestroyWindow(window);
                        }
                    }
                    return 0;
                }
                (ABSOLUTE | RELATIVE, 0) => {
                    let relative = id == RELATIVE;
                    DIALOG.with_borrow_mut(|state| {
                        if let Some(dialog) = state {
                            dialog.relative = relative;
                        }
                    });
                    // SAFETY: repaint selector buttons and preview.
                    unsafe {
                        for id in [ABSOLUTE, RELATIVE] {
                            InvalidateRect(GetDlgItem(window, id as i32), null(), 0);
                        }
                        InvalidateRect(window, null(), 0);
                    }
                }
                (FONT | PAGE_MODE, 0) => {
                    if id == FONT {
                        menu(window, FONT, FONT_OPTION, &font_options());
                    } else {
                        menu(window, PAGE_MODE, PAGE_OPTION, &page_options(en));
                    }
                }
                (FONT_OPTION..=108 | PAGE_OPTION..=124, 0) => {
                    let (control, index, text) = if id < PAGE_OPTION {
                        (FONT, id - FONT_OPTION, font_options()[id - FONT_OPTION])
                    } else {
                        (
                            PAGE_MODE,
                            id - PAGE_OPTION,
                            page_options(en)[id - PAGE_OPTION],
                        )
                    };
                    set_choice(window, control, index);
                    set_choice_text(window, control, text);
                    PagePicker::visibility(window, en);
                    if control == PAGE_MODE {
                        PagePicker::visibility(window, en);
                    }
                    unsafe {
                        InvalidateRect(window, null(), 0);
                    }
                }
                (COLOR..=34, 0) => {
                    set_choice(window, COLOR, id - COLOR);
                    unsafe {
                        for index in 0..5 {
                            InvalidateRect(GetDlgItem(window, (COLOR + index) as i32), null(), 0);
                        }
                        InvalidateRect(window, null(), 0);
                    }
                }
                _ => {}
            }
            // SAFETY: refresh warnings and preview after edits/selectors.
            unsafe {
                if let Some(message) = warning(window) {
                    status(window, message);
                } else if matches!(id, ABSOLUTE | RELATIVE | PAGE_MODE) {
                    status(window, "");
                }
                InvalidateRect(window, null(), 0);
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
            unsafe {
                SendMessageW(window, 0x111, 2, 0);
            }
            0
        }
        0x0010 => {
            unsafe {
                DestroyWindow(window);
            }
            0
        }
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}

pub fn open(owner: H) -> Option<Settings> {
    let (english, effective, colors, page, page_thumbnail, current, total) =
        APP.with_borrow(|a| {
            let frame = a.frame.as_ref()?;
            let (w, h) = a.document_size(frame);
            Some((
                a.english,
                a.effective,
                a.colors,
                [w, h],
                chrome::PreviewBitmap::page_thumbnail(frame),
                a.view.page,
                frame.count,
            ))
        })?;
    let style = 0x82C80000;
    let bounds = fit_window(owner, style, 0, WIDTH, HEIGHT, None);
    // SAFETY: class registered at startup; modal loop owns focus.
    unsafe {
        let hwnd = app_popup(
            owner,
            "RSPDFHeaderFooter",
            label(
                english,
                "Encabezados, pies y numeración",
                "Headers, footers and numbering",
            ),
            style,
            bounds,
            null_mut(),
        );
        if hwnd == 0 {
            return None;
        }
        DIALOG.with_borrow_mut(|state| {
            *state = Some(Dialog {
                english,
                dpi: dpi_of(hwnd),
                picker: PagePicker { total, current },
                page,
                page_thumbnail,
                paint_buffer: None,
                relative: false,
                result: None,
            });
        });
        controls(hwnd, english);
        crate::theme::caption(hwnd, effective, colors);
        EnableWindow(owner, 0);
        ShowWindow(hwnd, 5);
        SetFocus(GetDlgItem(hwnd, ENTRY as i32));
        let mut msg = Msg::default();
        while IsWindow(hwnd) != 0 {
            let result = GetMessageW(&mut msg, 0, 0, 0);
            if result <= 0 {
                if result == 0 {
                    PostQuitMessage(msg.w as i32);
                }
                DestroyWindow(hwnd);
                break;
            }
            if msg.id == 0x100
                && msg.w == 27
                && (msg.window == hwnd || IsChild(hwnd, msg.window) != 0)
            {
                SendMessageW(hwnd, 0x111, 2, 0);
            } else if IsDialogMessageW(hwnd, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        EnableWindow(owner, 1);
        SetForegroundWindow(owner);
        DIALOG.with_borrow_mut(|state| state.take()?.result)
    }
}
