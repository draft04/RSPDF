use crate::{
    APP, PALETTE, chrome,
    design::metrics::pixels,
    reader_worker::{MarkPosition, WatermarkContent, watermark_text_overlay},
    tools, wide,
    win::*,
};
use crate::{GetDlgItem, GetWindowTextLengthW, IsWindow};
use rspdf::engine::{
    AnnotationColor, TextFont, WatermarkEffect, WatermarkImage, WatermarkPlacement,
};
#[link(name = "user32")]
unsafe extern "system" {
    fn GetWindow(window: H, command: u32) -> H;
}

use std::{
    cell::RefCell,
    ptr::{null, null_mut},
    sync::mpsc,
};

const READY: u32 = 0x8402;
const TAB: u32 = 0x10000;
const EDIT: u32 = TAB | 0x80;
const TYPES: usize = 10;
const TEXT: usize = 11;
const FONT: usize = 12;
const SIZE: usize = 13;
const COLOR: usize = 70;
const MODE_IMAGE: usize = 22;
const FONT_LABEL: usize = 23;
const COLOR_LABEL: usize = 24;
const FONT_OPTION: usize = 100;
const PAGE_OPTION: usize = 120;
const WIDTH: i32 = 790;
const HEIGHT: i32 = 466;
const CHOOSE: usize = 15;
const SCALE: usize = 16;
const ROTATION: usize = 17;
const MARGIN: usize = 18;
const STATUS: usize = 19;
const TEXT_LABEL: usize = 20;
const IMAGE_LABEL: usize = 21;
const POS: usize = 40;
const EFFECT: usize = 50;
const PAGE_MODE: usize = 60;
const PAGE_FIRST: usize = 61;
const PAGE_LAST: usize = 62;
const PAGE_LABEL: usize = 63;
const PAGE_LAST_LABEL: usize = 64;
const PAGE_LIST: usize = 65;
const SIZE_LABEL: usize = 66;
const PAGE_HINT: usize = 67;

const POSITIONS: [MarkPosition; 9] = [
    MarkPosition::TopLeft,
    MarkPosition::TopCenter,
    MarkPosition::TopRight,
    MarkPosition::MiddleLeft,
    MarkPosition::Center,
    MarkPosition::MiddleRight,
    MarkPosition::BottomLeft,
    MarkPosition::BottomCenter,
    MarkPosition::BottomRight,
];
const COLORS: [AnnotationColor; 5] = [
    AnnotationColor {
        red: 70,
        green: 100,
        blue: 150,
        alpha: 255,
    },
    crate::editbar::TEXT_BLACK,
    crate::editbar::TEXT_BLUE,
    crate::editbar::TEXT_RED,
    crate::editbar::TEXT_GREEN,
];

fn label(en: bool, es: &'static str, english: &'static str) -> &'static str {
    if en { english } else { es }
}

struct PagePicker {
    batch: bool,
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
        // SAFETY: the static label does not retain the string.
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
            // SAFETY: IDs refer to controls owned by this dialog.
            unsafe {
                ShowWindow(GetDlgItem(window, id as i32), if show { 5 } else { 0 });
            }
        }
    }

    fn pages(&self, window: H) -> Option<Vec<u32>> {
        if self.batch && choice(window, PAGE_MODE) == 0 {
            return Some(Vec::new());
        }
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

struct LoadedImage {
    source: WatermarkImage,
    thumbs: Vec<WatermarkImage>,
    samples: Vec<Option<chrome::PreviewBitmap>>,
}

struct Dialog {
    english: bool,
    dpi: i32,
    picker: PagePicker,
    page: [f64; 2],
    page_thumbnail: Option<chrome::PreviewBitmap>,
    paint_buffer: Option<PaintBuffer>,
    position: u8,
    effect: usize,
    image: Option<LoadedImage>,
    pending: Option<mpsc::Receiver<Result<WatermarkImage, String>>>,
    result: Option<Settings>,
    preview: Option<(usize, i32, chrome::PreviewBitmap)>,
}

pub struct Settings {
    pub pages: Vec<u32>,
    pub placement: WatermarkPlacement,
    pub content: WatermarkContent,
}

thread_local! { static DIALOG: RefCell<Option<Dialog>> = const { RefCell::new(None) }; }

fn field(window: H, id: usize) -> String {
    // SAFETY: the local buffer is sized to the live control's bounded text.
    unsafe {
        let edit = GetDlgItem(window, id as i32);
        let length = GetWindowTextLengthW(edit).clamp(0, 65_536) as usize;
        let mut buf = vec![0u16; length + 1];
        let count = GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..count.max(0) as usize])
    }
}

fn choice(window: H, id: usize) -> usize {
    // SAFETY: GWLP_USERDATA contains the logical index for these selector buttons.
    unsafe { GetWindowLongPtrW(GetDlgItem(window, id as i32), -21).max(0) as usize }
}

fn set_choice(window: H, id: usize, value: usize) {
    // SAFETY: the live child owns this scalar setting.
    unsafe {
        SetWindowLongPtrW(GetDlgItem(window, id as i32), -21, value as H);
    }
}

fn page_options(en: bool, batch: bool) -> [&'static str; 5] {
    if en {
        [
            "All pages",
            if batch { "First page" } else { "Current page" },
            "One specific page",
            "From / To",
            "Specific pages",
        ]
    } else {
        [
            "Todas las páginas",
            if batch {
                "Primera página"
            } else {
                "Página actual"
            },
            "Una página específica",
            "Desde / Hasta",
            "Páginas específicas",
        ]
    }
}

fn font_options() -> [&'static str; 9] {
    TextFont::ALL.map(|font| font.name().to_str().unwrap_or_default())
}

fn menu(window: H, id: usize, base: usize, names: &[&'static str]) {
    let current = choice(window, id);
    let entries: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(index, &name)| (base + index, name, true, current == index))
        .collect();
    // SAFETY: the button is a live child of the dialog.
    let button = unsafe { GetDlgItem(window, id as i32) };
    crate::overflow::show(window, button, &entries);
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
    // SAFETY: the status child receives a terminated string synchronously.
    unsafe {
        SetWindowTextW(GetDlgItem(window, STATUS as i32), wide(message).as_ptr());
    }
}

fn control(window: H, class: &str, text: &str, style: u32, rect: [i32; 4], id: usize) -> H {
    let [x, y, w, h] = rect;
    // SAFETY: the dialog owns all its child controls.
    unsafe { tools::control(window, class, text, style, x, y, w, h, id) }
}

fn controls(window: H, en: bool, current: u32) {
    let tr = |es, english| label(en, es, english);
    let caption = |text, rect, id| control(window, "STATIC", text, 0, rect, id);
    let edit = |text, rect, id| control(window, "EDIT", text, EDIT, rect, id);
    let button = |text, rect, id| control(window, "BUTTON", text, TAB, rect, id);
    button(tr("Texto", "Text"), [20, 16, 174, 30], TYPES);
    button(tr("Imagen", "Image"), [196, 16, 174, 30], MODE_IMAGE);

    caption(
        tr("Texto de la marca", "Watermark text"),
        [20, 57, 272, 18],
        TEXT_LABEL,
    );
    edit("", [27, 83, 334, 21], TEXT);
    caption(
        tr("Imagen de la marca", "Watermark image"),
        [20, 57, 272, 18],
        IMAGE_LABEL,
    );
    button(
        tr("Elegir PNG o JPEG…", "Choose PNG or JPEG…"),
        [20, 77, 350, 31],
        CHOOSE,
    );

    caption(tr("Fuente", "Font"), [20, 120, 145, 18], FONT_LABEL);
    button(font_options()[0], [20, 139, 141, 31], FONT);
    caption(
        tr("Tamaño (pt)", "Size (pt)"),
        [173, 120, 78, 18],
        SIZE_LABEL,
    );
    edit("48", [180, 145, 55, 21], SIZE);
    caption(tr("Color", "Color"), [253, 120, 110, 18], COLOR_LABEL);
    let color_names = if en {
        ["Slate", "Black", "Blue", "Red", "Green"]
    } else {
        ["Pizarra", "Negro", "Azul", "Rojo", "Verde"]
    };
    for (index, name) in color_names.into_iter().enumerate() {
        button(name, [250 + index as i32 * 24, 141, 24, 28], COLOR + index);
    }
    let effects = if en {
        ["Original", "White", "Gray", "Red", "Blue"]
    } else {
        ["Original", "Blanco", "Grises", "Rojo", "Azul"]
    };
    for (index, name) in effects.into_iter().enumerate() {
        button(name, [20 + index as i32 * 71, 119, 66, 58], EFFECT + index);
    }
    for (i, (text, value, id)) in [
        (tr("Escala (%)", "Scale (%)"), "100", SCALE),
        (tr("Rotación (°)", "Rotation (°)"), "0", ROTATION),
        (tr("Margen (%)", "Margin (%)"), "5", MARGIN),
    ]
    .into_iter()
    .enumerate()
    {
        let x = 20 + i as i32 * 120;
        caption(text, [x, 192, 114, 19], 0);
        edit(value, [x + 7, 218, 95, 21], id);
    }

    caption(tr("Posición", "Position"), [20, 262, 110, 19], 0);
    let names = if en {
        [
            "Top left",
            "Top center",
            "Top right",
            "Left",
            "Center",
            "Right",
            "Bottom left",
            "Bottom center",
            "Bottom right",
        ]
    } else {
        [
            "Arriba izquierda",
            "Arriba centro",
            "Arriba derecha",
            "Izquierda",
            "Centro",
            "Derecha",
            "Abajo izquierda",
            "Abajo centro",
            "Abajo derecha",
        ]
    };
    for (i, text) in names.into_iter().enumerate() {
        button(
            text,
            [20 + (i % 3) as i32 * 32, 283 + (i / 3) as i32 * 30, 28, 27],
            POS + i,
        );
    }
    caption(tr("Páginas", "Pages"), [136, 262, 234, 19], 0);
    button(page_options(en, false)[0], [136, 283, 234, 30], PAGE_MODE);
    caption(tr("Desde", "From"), [136, 322, 105, 18], PAGE_LABEL);
    caption(tr("Hasta", "To"), [251, 322, 105, 18], PAGE_LAST_LABEL);
    control(
        window,
        "EDIT",
        &(current + 1).to_string(),
        EDIT | 0x2000,
        [143, 346, 95, 21],
        PAGE_FIRST,
    );
    control(
        window,
        "EDIT",
        &(current + 1).to_string(),
        EDIT | 0x2000,
        [258, 346, 103, 21],
        PAGE_LAST,
    );
    caption(
        tr("Ej. 1,3,5,8", "E.g. 1,3,5,8"),
        [136, 322, 234, 18],
        PAGE_HINT,
    );
    let list = edit(&(current + 1).to_string(), [143, 346, 218, 21], PAGE_LIST);
    // SAFETY: EM_SETLIMITTEXT bounds the contents of the single-line control.
    unsafe {
        SendMessageW(list, 0xC5, 65_536, 0);
    }
    caption("", [20, 398, 540, 22], STATUS);
    button(tr("Cancelar", "Cancel"), [543, 423, 101, 31], 2);
    button(tr("Aplicar", "Apply"), [651, 423, 119, 31], 1);
}

fn visibility(window: H) {
    let image = choice(window, TYPES) == 1;
    let text_ids = [
        TEXT,
        TEXT_LABEL,
        FONT,
        FONT_LABEL,
        SIZE,
        SIZE_LABEL,
        COLOR_LABEL,
    ]
    .into_iter()
    .chain(COLOR..COLOR + 5);
    let image_ids = [IMAGE_LABEL, CHOOSE].into_iter().chain(EFFECT..EFFECT + 5);
    // SAFETY: each listed ID belongs to a child of the dialog.
    unsafe {
        for id in text_ids {
            ShowWindow(GetDlgItem(window, id as i32), if image { 0 } else { 5 });
        }
        for id in image_ids {
            ShowWindow(GetDlgItem(window, id as i32), if image { 5 } else { 0 });
        }
    }
    let en = DIALOG.with_borrow(|state| state.as_ref().is_some_and(|d| d.english));
    PagePicker::visibility(window, en);
}

fn paint_fields(window: H, dc: H, dpi: i32, colors: crate::design::Palette) {
    let px = |n| pixels(n, dpi);
    for id in [
        TEXT, SIZE, SCALE, ROTATION, MARGIN, PAGE_FIRST, PAGE_LAST, PAGE_LIST,
    ] {
        // SAFETY: the child and output rectangles are live. The control is inset within the frame.
        unsafe {
            let child = GetDlgItem(window, id as i32);
            if crate::IsWindowVisible(child) == 0 {
                continue;
            }
            let mut rect = [0; 4];
            GetWindowRect(child, &mut rect);
            let mut origin = [rect[0], rect[1]];
            ScreenToClient(window, &mut origin);
            let [x, y] = origin;
            let right = x + rect[2] - rect[0] + px(7);
            let bottom = y + rect[3] - rect[1] + px(5);
            let edge = if GetFocus() == child {
                colors.selection_marker
            } else {
                colors.border
            };
            chrome::rounded(dc, [x - px(7), y - px(5), right, bottom], edge, px(12));
            chrome::rounded(
                dc,
                [x - px(7) + 1, y - px(5) + 1, right - 1, bottom - 1],
                colors.panel,
                px(11),
            );
        }
    }
}

fn paint_button(item: &DrawItem, dialog: &Dialog) {
    let id = item.control as usize;
    let colors = PALETTE.get();
    let dpi = dpi_of(item.window);
    let [l, t, r, b] = item.rect;
    let px = |n| pixels(n, dpi);
    let text = field(parent_of(item.window), id);
    if (COLOR..COLOR + 5).contains(&id) {
        let index = id - COLOR;
        let color = COLORS[index];
        let active = choice(parent_of(item.window), COLOR) == index;
        let rgb = u32::from(color.red) | u32::from(color.green) << 8 | u32::from(color.blue) << 16;
        let size = px(20);
        let background = colors.surface;
        chrome::fill(item.dc, item.rect, background);
        let layers = if active {
            [(100, colors.selection_marker), (80, background), (61, rgb)]
        } else {
            [(89, colors.border), (80, rgb), (0, rgb)]
        };
        chrome::discs(
            item.dc,
            [(l + r - size) / 2, (t + b - size) / 2, size],
            background,
            layers,
        );
    } else if id == 1 {
        chrome::fill(item.dc, item.rect, colors.surface);
        let accent = if item.state & 1 != 0 || crate::toolbar::is_hot(item.window) {
            colors.selection_marker
        } else {
            colors.accent
        };
        chrome::rounded(item.dc, item.rect, accent, px(12));
        let red = accent & 255;
        let green = (accent >> 8) & 255;
        let blue = (accent >> 16) & 255;
        let ink = if red * 3 + green * 6 + blue > 1450 {
            0x00141414
        } else {
            0x00ffffff
        };
        chrome::label(item.dc, item.rect, &text, ink, 0x25);
    } else if (POS..POS + 9).contains(&id) {
        let active = id - POS == dialog.position as usize;
        crate::draw_dialog_button(item, "", active, colors);
        let center = [(l + r) / 2, (t + b) / 2];
        let radius = px(7);
        chrome::rounded(
            item.dc,
            [
                center[0] - radius,
                center[1] - radius,
                center[0] + radius,
                center[1] + radius,
            ],
            colors.secondary_text,
            px(4),
        );
        let background = if active || crate::toolbar::is_hot(item.window) {
            colors.selection
        } else {
            colors.panel
        };
        chrome::rounded(
            item.dc,
            [
                center[0] - radius + 1,
                center[1] - radius + 1,
                center[0] + radius - 1,
                center[1] + radius - 1,
            ],
            background,
            px(3),
        );
        let index = id - POS;
        let size = px(4).max(2);
        let x = center[0] + ((index % 3) as i32 - 1) * px(4) - size / 2;
        let y = center[1] + ((index / 3) as i32 - 1) * px(4) - size / 2;
        chrome::discs(
            item.dc,
            [x, y, size],
            background,
            [
                (100, colors.selection_marker),
                (0, background),
                (0, background),
            ],
        );
    } else if (EFFECT..EFFECT + 5).contains(&id) {
        let effect = id - EFFECT;
        crate::draw_dialog_button(item, "", effect == dialog.effect, colors);
        if let Some(bitmap) = dialog
            .image
            .as_ref()
            .and_then(|image| image.samples.get(effect))
            .and_then(Option::as_ref)
        {
            let (w, h) = bitmap.fit(r - l - px(9), px(33));
            let x = (l + r - w) / 2;
            let y = t + px(4);
            let tile = px(5).max(2);
            let backing = [l + px(8), t + px(4), r - px(8), t + px(35)];
            for (row, top) in (backing[1]..backing[3]).step_by(tile as usize).enumerate() {
                for (col, left) in (backing[0]..backing[2]).step_by(tile as usize).enumerate() {
                    let color = if (row + col) % 2 == 0 {
                        colors.canvas
                    } else {
                        colors.border
                    };
                    chrome::fill(
                        item.dc,
                        [
                            left,
                            top,
                            (left + tile).min(backing[2]),
                            (top + tile).min(backing[3]),
                        ],
                        color,
                    );
                }
            }
            bitmap.paint(item.dc, [x, y, x + w, y + h], 255, true);
        }
        chrome::label(item.dc, [l, t + px(35), r, b], &text, colors.text, 0x8025);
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
        let image = choice(parent_of(item.window), TYPES) == 1;
        let selected = (id == TYPES && !image) || (id == MODE_IMAGE && image);
        crate::draw_dialog_button(item, &text, selected, colors);
    }
    if item.state & 0x10 != 0 && (id == 1 || (COLOR..COLOR + 5).contains(&id)) {
        // SAFETY: these custom paths did not draw focus via the shared button.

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
    // SAFETY: retrieves the parent of a live dialog child.
    unsafe { GetParent(window) }
}

fn placement(window: H, position: u8) -> Option<WatermarkPlacement> {
    Some(WatermarkPlacement {
        position,
        rotation: number(window, ROTATION, -180.0..=180.0)?,
        margin: number(window, MARGIN, 0.0..=35.0)?,
    })
}

fn scaled_text(window: H) -> Option<(String, TextFont, f32, AnnotationColor)> {
    let text = field(window, TEXT).trim().to_owned();
    if text.is_empty() || text.chars().count() > 512 {
        return None;
    }
    let size = number(window, SIZE, 4.0..=144.0)? * number(window, SCALE, 5.0..=200.0)? / 100.0;
    (4.0..=144.0).contains(&size).then(|| {
        (
            text,
            TextFont::ALL[choice(window, FONT)],
            size as f32,
            COLORS[choice(window, COLOR)],
        )
    })
}

fn read_image(path: &std::path::Path) -> Result<WatermarkImage, String> {
    let (data, width, height) = crate::load_image_file(path)?;
    let factor = (WatermarkImage::MAX_PIXELS as f64 / (f64::from(width) * f64::from(height)))
        .sqrt()
        .min(1.0);
    let width = (f64::from(width) * factor).floor().max(1.0) as u32;
    let height = (f64::from(height) * factor).floor().max(1.0) as u32;
    let mut pixels = vec![0; WatermarkImage::byte_len(width, height).ok_or("Invalid image size")?];
    chrome::PreviewBitmap::decode_image(&data, width as i32, height as i32, &mut pixels, false)
        .ok_or("PNG/JPEG decode failed")?;
    Ok(WatermarkImage {
        width,
        height,
        pixels,
    })
}

fn sample(source: &WatermarkImage, cap: u32, angle: f64) -> WatermarkImage {
    let (sin, cos) = angle.to_radians().sin_cos();
    let factor = (f64::from(cap) / f64::from(source.width.max(source.height))).min(1.0);
    let w = f64::from(source.width) * factor;
    let h = f64::from(source.height) * factor;
    let width = (w * cos.abs() + h * sin.abs()).ceil().max(1.0) as u32;
    let height = (w * sin.abs() + h * cos.abs()).ceil().max(1.0) as u32;
    let mut pixels = vec![0; width as usize * height as usize * 4];
    for y in 0..height {
        for x in 0..width {
            let x0 = f64::from(x) + 0.5 - f64::from(width) / 2.0;
            let y0 = f64::from(y) + 0.5 - f64::from(height) / 2.0;
            let u = (x0 * cos + y0 * sin) / w + 0.5;
            let v = (-x0 * sin + y0 * cos) / h + 0.5;
            if (0.0..1.0).contains(&u) && (0.0..1.0).contains(&v) {
                let index = ((v * f64::from(source.height)) as usize * source.width as usize
                    + (u * f64::from(source.width)) as usize)
                    * 4;
                let dest = (y as usize * width as usize + x as usize) * 4;
                pixels[dest..dest + 4].copy_from_slice(&source.pixels[index..index + 4]);
            }
        }
    }
    WatermarkImage {
        width,
        height,
        pixels,
    }
}

fn bitmap(image: &WatermarkImage) -> Option<chrome::PreviewBitmap> {
    chrome::PreviewBitmap::from_bgra(image.width as i32, image.height as i32, &image.pixels, true)
}

fn preview(window: H, dc: H, dialog: &mut Dialog) {
    let dpi = dpi_of(window);
    let px = |v| pixels(v, dpi);
    let colors = PALETTE.get();
    let card = [px(394), px(16), px(770), px(382)];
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
    let factor = (f64::from(px(344)) / pw).min(f64::from(px(305)) / ph);
    let width = (pw * factor).round() as i32;
    let height = (ph * factor).round() as i32;
    let x = (card[0] + card[2] - width) / 2;
    let y = card[1] + px(34) + (px(324) - height) / 2;
    let sheet = [x, y, x + width, y + height];
    chrome::fill(
        dc,
        [x - 1, y - 1, x + width + 1, y + height + 1],
        colors.border,
    );
    chrome::fill(dc, sheet, 0x00ffffff);
    if let Some(thumbnail) = &dialog.page_thumbnail {
        thumbnail.paint(dc, sheet, 255, false);
    }
    let Some(placement) = placement(window, dialog.position) else {
        return;
    };
    // SAFETY: restrict the preview to the simulated page and restore the live DC.
    unsafe {
        let saved = SaveDC(dc);
        if saved == 0 {
            return;
        }
        IntersectClipRect(dc, x, y, x + width, y + height);
        if choice(window, TYPES) == 1 {
            if let (Some(image), Some(scale)) = (&dialog.image, number(window, SCALE, 5.0..=100.0))
            {
                let width = pw.min(ph) * scale / 100.0;
                let height = width * f64::from(image.source.height) / f64::from(image.source.width);
                let ([cx, cy], fit) = placement.layout(dialog.page, [width, height]);
                let angle = (placement.rotation * 10.0).round() as i32;
                if !dialog
                    .preview
                    .as_ref()
                    .is_some_and(|(effect, previous, _)| {
                        *effect == dialog.effect && *previous == angle
                    })
                {
                    let rotated =
                        sample(&image.thumbs[dialog.effect], 160, f64::from(angle) / 10.0);
                    dialog.preview = bitmap(&rotated).map(|bitmap| (dialog.effect, angle, bitmap));
                }
                if let Some((_, _, bitmap)) = &dialog.preview {
                    let (sin, cos) = placement.rotation.to_radians().sin_cos();
                    let w =
                        ((width * cos.abs() + height * sin.abs()) * fit * factor).round() as i32;
                    let h =
                        ((width * sin.abs() + height * cos.abs()) * fit * factor).round() as i32;
                    let x = x + (cx * factor).round() as i32 - w / 2;
                    let y = y + (cy * factor).round() as i32 - h / 2;
                    bitmap.paint(dc, [x, y, x + w, y + h], 255, true);
                }
            }
        } else if let Some((text, font, size, color)) = scaled_text(window) {
            let overlay = watermark_text_overlay(&text, font, size, color, placement, dialog.page);
            let pt = [
                x + (overlay.x * f64::from(width)).round() as i32,
                y + (overlay.y * f64::from(height)).round() as i32,
            ];
            let color = u32::from(color.red)
                | (u32::from(color.green) << 8)
                | (u32::from(color.blue) << 16);
            chrome::watermark_preview_text(
                dc,
                pt,
                &text,
                color,
                font,
                (f64::from(overlay.size) * factor).round().max(1.0) as i32,
                overlay.rotation,
            );
        }
        RestoreDC(dc, saved);
    }
}

fn pick_image(window: H) {
    let en = DIALOG.with_borrow(|dialog| dialog.as_ref().is_some_and(|dialog| dialog.english));
    let Some(path) = crate::choose_image_path(window, en) else {
        return;
    };
    let (sender, receiver) = mpsc::channel();
    DIALOG.with_borrow_mut(|state| {
        if let Some(dialog) = state {
            dialog.pending = Some(receiver);
            dialog.image = None;
            dialog.preview = None;
        }
    });
    status(
        window,
        label(en, "Decodificando imagen…", "Decoding image…"),
    );
    // SAFETY: the button belongs to this dialog.
    unsafe {
        EnableWindow(GetDlgItem(window, CHOOSE as i32), 0);
    }
    std::thread::spawn(move || {
        if sender.send(read_image(&path)).is_ok() {
            // SAFETY: only a value message is posted. A closed dialog drops the receiver.
            unsafe {
                PostMessageW(window, READY, 0, 0);
            }
        }
    });
}

pub unsafe extern "system" fn handle(window: H, message: u32, w: usize, l: H) -> H {
    match message {
        0x14 => 1,
        0x0F => {
            // SAFETY: the DC and clip are live for this paint session.
            unsafe {
                let mut ps = [0; 9];
                let mut rect = [0; 4];
                let dc = BeginPaint(window, &mut ps);
                GetClientRect(window, &mut rect);
                let mut dirty = rect;
                GetClipBox(dc, &mut dirty);
                let dpi = dpi_of(window);
                DIALOG.with_borrow_mut(|state| {
                    if let Some(dialog) = state {
                        let mut buffer = dialog.paint_buffer.take();
                        PaintBuffer::resize(&mut buffer, dc, rect[2], rect[3]);
                        let mut paint = |dc| {
                            let colors = PALETTE.get();
                            chrome::fill(dc, rect, colors.surface);
                            paint_fields(window, dc, dpi, colors);
                            preview(window, dc, dialog);
                            true
                        };
                        if buffer
                            .as_ref()
                            .and_then(|buffer| buffer.present(dc, dirty, &mut paint))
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
        0x2B if l != 0 => {
            // SAFETY: the owner-draw message owns this DRAWITEMSTRUCT.
            let item = unsafe { &*(l as *const DrawItem) };
            DIALOG.with_borrow(|state| {
                if let Some(dialog) = state {
                    paint_button(item, dialog);
                }
            });
            1
        }
        READY => {
            let result =
                DIALOG.with_borrow_mut(|state| state.as_mut()?.pending.take()?.try_recv().ok());
            if let Some(result) = result {
                let en = DIALOG.with_borrow(|state| state.as_ref().is_some_and(|d| d.english));
                match result {
                    Ok(source) => {
                        let thumb = sample(&source, 160, 0.0);
                        let thumbs: Vec<_> = WatermarkEffect::ALL
                            .iter()
                            .map(|effect| {
                                let mut pixels = thumb.pixels.clone();
                                effect.apply(&mut pixels);
                                WatermarkImage {
                                    width: thumb.width,
                                    height: thumb.height,
                                    pixels,
                                }
                            })
                            .collect();
                        let samples = thumbs.iter().map(bitmap).collect();
                        DIALOG.with_borrow_mut(|state| {
                            if let Some(dialog) = state {
                                dialog.image = Some(LoadedImage {
                                    source,
                                    thumbs,
                                    samples,
                                });
                                dialog.preview = None;
                            }
                        });
                        status(window, label(en, "Imagen preparada", "Image ready"));
                    }
                    Err(_) => status(
                        window,
                        label(
                            en,
                            "No se pudo abrir la imagen PNG/JPEG",
                            "Could not open the PNG/JPEG image",
                        ),
                    ),
                }
                // SAFETY: the dialog and listed child controls are live.
                unsafe {
                    EnableWindow(GetDlgItem(window, CHOOSE as i32), 1);
                    for id in EFFECT..EFFECT + 5 {
                        InvalidateRect(GetDlgItem(window, id as i32), null(), 0);
                    }
                    InvalidateRect(window, null(), 0);
                }
            }
            0
        }
        0x111 => {
            let id = w & 0xffff;
            let notification = w >> 16;
            match (id, notification) {
                (2, 0) => {
                    unsafe {
                        DestroyWindow(window);
                    }
                    return 0;
                }
                (CHOOSE, 0) => pick_image(window),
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
                        let Some(placement) = placement(window, dialog.position) else {
                            status(
                                window,
                                label(
                                    dialog.english,
                                    "Rotación: −180 a 180°. Margen: 0 a 35 %.",
                                    "Rotation: −180 to 180°. Margin: 0 to 35%.",
                                ),
                            );
                            return false;
                        };
                        let content = if choice(window, TYPES) == 1 {
                            let (Some(scale), true) =
                                (number(window, SCALE, 5.0..=100.0), dialog.pending.is_none())
                            else {
                                status(
                                    window,
                                    label(
                                        dialog.english,
                                        "Espera la imagen e indica una escala entre 5 y 100 %.",
                                        "Wait for the image and enter a scale from 5 to 100%.",
                                    ),
                                );
                                return false;
                            };
                            let Some(image) = dialog.image.take() else {
                                status(
                                    window,
                                    label(
                                        dialog.english,
                                        "Selecciona una imagen PNG/JPEG.",
                                        "Choose a PNG/JPEG image.",
                                    ),
                                );
                                return false;
                            };
                            WatermarkContent::Image {
                                image: image.source,
                                effect: WatermarkEffect::ALL[dialog.effect],
                                scale,
                            }
                        } else {
                            let Some((text, font, size, color)) = scaled_text(window) else {
                                status(
                                    window,
                                    label(
                                        dialog.english,
                                        "Introduce texto y un tamaño y escala válidos.",
                                        "Enter text and a valid size and scale.",
                                    ),
                                );
                                return false;
                            };
                            WatermarkContent::Text {
                                text,
                                font,
                                size,
                                color,
                            }
                        };
                        dialog.result = Some(Settings {
                            pages,
                            placement,
                            content,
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
                (TYPES | MODE_IMAGE, 0) => {
                    let image = id == MODE_IMAGE;
                    if choice(window, TYPES) != usize::from(image) {
                        set_choice(window, TYPES, usize::from(image));
                        unsafe {
                            SetWindowTextW(
                                GetDlgItem(window, SCALE as i32),
                                wide(if image { "50" } else { "100" }).as_ptr(),
                            );
                            for id in [TYPES, MODE_IMAGE] {
                                InvalidateRect(GetDlgItem(window, id as i32), null(), 0);
                            }
                        }
                        visibility(window);
                    }
                }
                (FONT | PAGE_MODE, 0) => {
                    let (en, batch) = DIALOG.with_borrow(|state| {
                        state
                            .as_ref()
                            .map_or((false, false), |d| (d.english, d.picker.batch))
                    });
                    if id == FONT {
                        menu(window, FONT, FONT_OPTION, &font_options());
                    } else {
                        menu(window, PAGE_MODE, PAGE_OPTION, &page_options(en, batch));
                    }
                }
                (FONT_OPTION..=108 | PAGE_OPTION..=124, 0) => {
                    let (en, batch) = DIALOG.with_borrow(|state| {
                        state
                            .as_ref()
                            .map_or((false, false), |d| (d.english, d.picker.batch))
                    });
                    let (control, index, text) = if id < PAGE_OPTION {
                        (FONT, id - FONT_OPTION, font_options()[id - FONT_OPTION])
                    } else {
                        (
                            PAGE_MODE,
                            id - PAGE_OPTION,
                            page_options(en, batch)[id - PAGE_OPTION],
                        )
                    };
                    set_choice(window, control, index);
                    unsafe {
                        SetWindowTextW(GetDlgItem(window, control as i32), wide(text).as_ptr());
                    }
                    visibility(window);
                }
                (COLOR..=74, 0) => {
                    let previous = choice(window, COLOR);
                    set_choice(window, COLOR, id - COLOR);
                    unsafe {
                        for id in [COLOR + previous, id] {
                            InvalidateRect(GetDlgItem(window, id as i32), null(), 0);
                        }
                    }
                }
                (POS..=48 | EFFECT..=54, 0) => {
                    let previous = DIALOG.with_borrow_mut(|state| {
                        let dialog = state.as_mut()?;
                        if id >= EFFECT {
                            let old = dialog.effect;
                            dialog.effect = id - EFFECT;
                            Some(EFFECT + old)
                        } else {
                            let old = dialog.position;
                            dialog.position = POSITIONS[id - POS] as u8;
                            Some(POS + old as usize)
                        }
                    });
                    if let Some(previous) = previous {
                        unsafe {
                            InvalidateRect(GetDlgItem(window, previous as i32), null(), 0);
                            InvalidateRect(GetDlgItem(window, id as i32), null(), 0);
                        }
                    }
                }
                _ => {}
            }
            // SAFETY: invalidate the dialog layout only when changing visible controls.
            unsafe {
                if matches!(id, TYPES | MODE_IMAGE | PAGE_OPTION..=124)
                    || matches!(notification, 0x100 | 0x200)
                {
                    InvalidateRect(window, null(), 0);
                } else {
                    let dpi = dpi_of(window);
                    let preview = [
                        pixels(394, dpi),
                        pixels(16, dpi),
                        pixels(770, dpi),
                        pixels(382, dpi),
                    ];
                    InvalidateRect(window, &preview, 0);
                }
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
            // SAFETY: Windows supplies the suggested bounds, and the children belong to this dialog.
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
                    let height = scale(rect[3] - rect[1]);
                    SetWindowPos(
                        child,
                        0,
                        scale(point[0]),
                        scale(point[1]),
                        scale(rect[2] - rect[0]),
                        height,
                        0x14,
                    );
                    child = GetWindow(child, 2);
                }
                InvalidateRect(window, null(), 0);
            }
            0
        }
        0x10 => {
            unsafe {
                DestroyWindow(window);
            }
            0
        }
        0x0133 => {
            let colors = PALETTE.get();
            // SAFETY: WM_CTLCOLOREDIT provides the child paint DC.
            unsafe {
                SetBkColor(w as H, colors.panel);
                SetDCBrushColor(w as H, colors.panel);
                SetTextColor(w as H, colors.text);
                GetStockObject(18)
            }
        }
        0x0132..=0x0138 => crate::paint_dialog_control(window, message, w, l).unwrap_or(0),
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}

pub fn open(owner: H, image: bool, batch: bool) -> Option<Settings> {
    let (english, effective, colors, page, page_thumbnail, current, total) =
        APP.with_borrow(|a| {
            if batch {
                return Some((
                    a.english,
                    a.effective,
                    a.colors,
                    [612.0, 792.0],
                    None,
                    0,
                    10_000,
                ));
            }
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
    // SAFETY: the class is registered at application startup. The modal loop owns focus.
    unsafe {
        let hwnd = app_popup(
            owner,
            "RSPDFWatermark",
            label(english, "Marca de agua", "Watermark"),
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
                picker: PagePicker {
                    current,
                    total,
                    batch,
                },
                page,
                page_thumbnail,
                paint_buffer: None,
                position: 4,
                effect: 0,
                image: None,
                pending: None,
                result: None,
                preview: None,
            })
        });
        controls(hwnd, english, current);
        set_choice(hwnd, TYPES, usize::from(image));
        if image {
            SetWindowTextW(GetDlgItem(hwnd, SCALE as i32), wide("50").as_ptr());
        }
        visibility(hwnd);
        crate::theme::caption(hwnd, effective, colors);
        EnableWindow(owner, 0);
        ShowWindow(hwnd, 5);
        SetFocus(GetDlgItem(hwnd, TYPES as i32));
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
