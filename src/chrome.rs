#![allow(clippy::items_after_test_module)]
use crate::{
    design::{NATIVE_UI_FONT, Palette, TextRole, metrics},
    help_dialog::{
        CMD_ABOUT, CMD_CHECK_UPDATES, CMD_LICENSES, CMD_REPORT_ISSUE, CMD_SOURCE, CMD_SUPPORT,
    },
    wide,
    win::*,
};
use rspdf::engine::Frame;
use std::cell::RefCell;
use std::ffi::c_void;

pub struct Layout {
    pub canvas: [i32; 4],
    dpi: i32,
}

impl Layout {
    pub fn new(r: [i32; 4], dpi: i32, rail: bool) -> Self {
        Self::with_bar(r, dpi, if rail { metrics::PANEL_WIDTH } else { 0 }, false)
    }
    pub fn with_bar(r: [i32; 4], dpi: i32, rail_width: i32, bar: bool) -> Self {
        let mut layout = Self {
            canvas: [0, 0, r[2], r[3]],
            dpi,
        };
        let top = layout
            .dip(metrics::TOOLBAR_HEIGHT + metrics::TAB_HEIGHT)
            .min(r[3]);
        let bottom = (Self::context_top(r[3], dpi, bar)).max(top);
        let left = if rail_width > 0 && r[2] >= layout.dip(metrics::PANEL_MIN_WINDOW) {
            layout.dip(rail_width).min(r[2] / 3)
        } else {
            0
        };
        layout.canvas = [left, top, r[2], bottom];
        layout
    }
    pub fn context_top(height: i32, dpi: i32, visible: bool) -> i32 {
        let inset = metrics::STATUS_HEIGHT
            + if visible {
                crate::annotationbar::HEIGHT_DIP
            } else {
                0
            };
        (height - metrics::pixels(inset, dpi)).max(0)
    }

    pub fn dip(&self, value: i32) -> i32 {
        metrics::pixels(value, self.dpi)
    }
    pub fn shows_thumbnails(&self) -> bool {
        self.canvas[0] > 0 && self.thumbnail(0)[3] <= self.canvas[3]
    }
    pub fn thumbnail(&self, index: usize) -> [i32; 4] {
        let top = self.canvas[1]
            + self.dip(
                metrics::PANEL_HEADING
                    + index as i32 * (metrics::THUMB_HEIGHT + metrics::THUMB_GAP),
            );
        [
            self.dip(metrics::THUMB_SIDE),
            top,
            self.canvas[0] - self.dip(metrics::THUMB_SIDE),
            top + self.dip(metrics::THUMB_HEIGHT),
        ]
    }
}

pub fn fill(dc: H, rect: [i32; 4], color: u32) {
    // SAFETY: use a borrowed DC_BRUSH and restore the DC color after filling.
    unsafe {
        let old = SetDCBrushColor(dc, color);
        FillRect(dc, &rect, GetStockObject(18));
        if old != u32::MAX {
            SetDCBrushColor(dc, old);
        }
    }
}

pub fn rounded(dc: H, [left, top, right, bottom]: [i32; 4], color: u32, diameter: i32) {
    // SAFETY: both selected objects are stock GDI resources and are restored.
    unsafe {
        let brush = SelectObject(dc, GetStockObject(18));
        let pen = SelectObject(dc, GetStockObject(8));
        let previous = SetDCBrushColor(dc, color);
        RoundRect(dc, left, top, right, bottom, diameter, diameter);
        if previous != u32::MAX {
            SetDCBrushColor(dc, previous);
        }
        if pen > 0 {
            SelectObject(dc, pen);
        }
        if brush > 0 {
            SelectObject(dc, brush);
        }
    }
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateDIBPatternBrushPt(dib: *const c_void, usage: u32) -> H;
}

struct CanvasBrush {
    key: (u32, u32, usize),
    brush: H,
}

impl Drop for CanvasBrush {
    fn drop(&mut self) {
        // SAFETY: FillRect borrows the brush without selecting it into the paint DC.
        unsafe {
            DeleteObject(self.brush);
        }
    }
}

thread_local! {
    static CANVAS_BRUSH: RefCell<Option<CanvasBrush>> = const { RefCell::new(None) };
}

pub fn dotted_canvas(dc: H, rect: [i32; 4], colors: Palette, dpi: i32) {
    let side = metrics::pixels(12, dpi).clamp(12, 48) as usize;
    let key = (colors.canvas, colors.border, side);
    CANVAS_BRUSH.with_borrow_mut(|cache| {
        if !cache.as_ref().is_some_and(|entry| entry.key == key) {
            let pixel = |color: u32| color.swap_bytes() >> 8;
            let background = pixel(colors.canvas);
            let mut dib = vec![background; 10 + side * side];
            dib[..10].copy_from_slice(&[
                40,
                side as u32,
                side as u32,
                (32 << 16) | 1,
                0,
                0,
                0,
                0,
                0,
                0,
            ]);
            let mut dot = 0;
            for shift in [0, 8, 16] {
                let base = (background >> shift) & 0xff;
                let edge = (pixel(colors.border) >> shift) & 0xff;
                dot |= ((base * 2 + edge) / 3) << shift;
            }
            dib[10 + side / 2 * side + side / 2] = dot;
            // SAFETY: the packed 32-bit DIB is valid for the call, which copies the tile.
            let brush = unsafe { CreateDIBPatternBrushPt(dib.as_ptr().cast(), 0) };
            *cache = (brush != 0).then_some(CanvasBrush { key, brush });
        }
        if let Some(entry) = cache {
            // SAFETY: live DC and retained pattern brush.
            unsafe {
                FillRect(dc, &rect, entry.brush);
            }
        } else {
            fill(dc, rect, colors.canvas);
        }
    });
}

pub fn outline_icon(
    dc: H,
    [x, y, size]: [i32; 3],
    id: usize,
    [foreground, background]: [u32; 2],
    strokes: &[&[[i32; 2]]],
) {
    type IconKey = (usize, i32, u32, u32);
    thread_local! {
        static RASTERS: RefCell<std::collections::HashMap<IconKey, Vec<u32>>> =
            RefCell::new(std::collections::HashMap::new());
    }
    let key = (id, size, foreground, background);
    let size = size.clamp(1, 64);
    RASTERS.with_borrow_mut(|rasters| {
        if rasters.len() >= 128 && !rasters.contains_key(&key) {
            rasters.clear();
        }
        let pixels = rasters.entry(key).or_insert_with(|| {
            let segments: Vec<_> = strokes
                .iter()
                .flat_map(|stroke| stroke.windows(2))
                .map(|pair| {
                    let [x, y] = pair[0].map(|n| n as f32 + 0.5);
                    let dx = pair[1][0] as f32 + 0.5 - x;
                    let dy = pair[1][1] as f32 + 0.5 - y;
                    (x, y, dx, dy, (dx * dx + dy * dy).max(0.001).recip())
                })
                .collect();
            let factor = 18.0 / size as f32;
            let mut pixels = Vec::with_capacity((size * size) as usize);
            for row in 0..size {
                for column in 0..size {
                    let mut coverage = 0;
                    for oy in [0.25, 0.75] {
                        for ox in [0.25, 0.75] {
                            let sx = (column as f32 + ox) * factor;
                            let sy = (row as f32 + oy) * factor;
                            coverage +=
                                u32::from(segments.iter().any(|&(x, y, dx, dy, inverse)| {
                                    let px = sx - x;
                                    let py = sy - y;
                                    let along = ((px * dx + py * dy) * inverse).clamp(0.0, 1.0);
                                    let ex = px - along * dx;
                                    let ey = py - along * dy;
                                    ex * ex + ey * ey <= 0.5625
                                }));
                        }
                    }
                    let mut pixel: u32 = 0;
                    for shift in [0, 8, 16] {
                        let old = (background >> shift) & 0xff;
                        let new = (foreground >> shift) & 0xff;
                        pixel |= ((new * coverage + old * (4 - coverage) + 2) / 4) << shift;
                    }
                    pixels.push(pixel.swap_bytes() >> 8);
                }
            }
            pixels
        });
        let info = [40, size, -size, 32 << 16 | 1, 0, 0, 0, 0, 0, 0];
        // SAFETY: the top-down 32-bit DIB and the live paint DC remain valid for the call.
        unsafe {
            SetDIBitsToDevice(
                dc,
                x,
                y,
                size as u32,
                size as u32,
                0,
                0,
                0,
                size as u32,
                pixels.as_ptr().cast(),
                info.as_ptr(),
                0,
            );
        }
    });
}
/// Paints concentric, area-sampled discs onto a solid background.
pub fn discs(dc: H, [x, y, size]: [i32; 3], background: u32, layers: [(u8, u32); 3]) {
    type Key = (i32, u32, [(u8, u32); 3]);
    thread_local! {
        static DISCS: RefCell<std::collections::HashMap<Key, Vec<u32>>> =
            RefCell::new(std::collections::HashMap::new());
    }
    if size <= 0 {
        return;
    }
    let key = (size, background, layers);
    DISCS.with_borrow_mut(|cache| {
        if cache.len() >= 64 && !cache.contains_key(&key) {
            cache.clear();
        }
        let pixels = cache.entry(key).or_insert_with(|| {
            let scale = 2.0 / size as f32;
            let radii = layers.map(|(radius, _)| (f32::from(radius) / 100.0).powi(2));
            let mut pixels = Vec::with_capacity(size as usize * size as usize);
            for row in 0..size {
                for column in 0..size {
                    let mut counts = [0u32; 4];
                    for sy in 0..8 {
                        for sx in 0..8 {
                            let dx = (column as f32 + (sx as f32 + 0.5) / 8.0) * scale - 1.0;
                            let dy = (row as f32 + (sy as f32 + 0.5) / 8.0) * scale - 1.0;
                            let distance = dx * dx + dy * dy;
                            let layer = radii.iter().rposition(|&radius| distance < radius);
                            counts[layer.map_or(0, |index| index + 1)] += 1;
                        }
                    }
                    let colors = [background, layers[0].1, layers[1].1, layers[2].1];
                    let mut pixel = 0u32;
                    for shift in [0, 8, 16] {
                        let sum: u32 = colors
                            .iter()
                            .zip(counts)
                            .map(|(color, count)| ((color >> shift) & 255) * count)
                            .sum();
                        pixel |= ((sum + 32) / 64) << shift;
                    }
                    pixels.push(pixel.swap_bytes() >> 8);
                }
            }
            pixels
        });
        let info = [40, size, -size, 32 << 16 | 1, 0, 0, 0, 0, 0, 0];
        // SAFETY: the live DC and complete top-down 32-bit DIB are valid through the copy.
        unsafe {
            SetDIBitsToDevice(
                dc,
                x,
                y,
                size as u32,
                size as u32,
                0,
                0,
                0,
                size as u32,
                pixels.as_ptr().cast(),
                info.as_ptr(),
                0,
            );
        }
    });
}

/// Blends a translucent solid overlay onto a live DC without touching the PDF bitmap.
pub fn alpha_fill(dc: H, rect: [i32; 4], color: u32, alpha: u8) {
    if rect[2] <= rect[0] || rect[3] <= rect[1] || alpha == 0 {
        return;
    }
    struct Overlay {
        dc: H,
        bitmap: H,
        bits: *mut u32,
    }
    impl Drop for Overlay {
        fn drop(&mut self) {
            // SAFETY: both handles belong to this cache and were created successfully.
            unsafe {
                DeleteObject(self.bitmap);
                DeleteDC(self.dc);
            }
        }
    }
    thread_local! {
        static OVERLAY: RefCell<Option<Overlay>> = const { RefCell::new(None) };
    }
    OVERLAY.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.is_none() {
            // SAFETY: creates one detached memory DC and a 1x1 top-down DIB owned by the cache.
            unsafe {
                let memory = CreateCompatibleDC(0);
                if memory == 0 {
                    return;
                }
                let info = BitmapInfo {
                    header: BitmapInfoHeader {
                        size: size_of::<BitmapInfoHeader>() as u32,
                        width: 1,
                        height: -1,
                        planes: 1,
                        bit_count: 32,
                        compression: 0,
                        size_image: 4,
                        x_pels: 0,
                        y_pels: 0,
                        clr_used: 0,
                        clr_important: 0,
                    },
                    colors: [0; 3],
                };
                let mut bits: *mut c_void = std::ptr::null_mut();
                let bitmap = CreateDIBSection(memory, &info, 0, &mut bits, 0, 0);
                if bitmap == 0 || bits.is_null() {
                    if bitmap != 0 {
                        DeleteObject(bitmap);
                    }
                    DeleteDC(memory);
                    return;
                }
                SelectObject(memory, bitmap);
                *cache = Some(Overlay {
                    dc: memory,
                    bitmap,
                    bits: bits.cast::<u32>(),
                });
            }
        }
        let Some(overlay) = cache.as_ref() else {
            return;
        };
        let blue = (color >> 16) & 0xFF;
        let green = (color >> 8) & 0xFF;
        let red = color & 0xFF;
        let a = u32::from(alpha);
        let pixel =
            ((red * a / 255) << 16) | ((green * a / 255) << 8) | (blue * a / 255) | (a << 24);
        // SAFETY: the cached DIB has one writable 32-bit pixel and stays selected.
        unsafe {
            *overlay.bits = pixel;
            // BLENDFUNCTION is passed by value: AC_SRC_OVER=0, flags=0, alpha=255, AC_SRC_ALPHA=1.
            let blend = 0x01FF_0000_u32;
            AlphaBlend(
                dc,
                rect[0],
                rect[1],
                rect[2] - rect[0],
                rect[3] - rect[1],
                overlay.dc,
                0,
                0,
                1,
                1,
                blend,
            );
        }
    });
}

pub fn label(dc: H, rect: [i32; 4], text: &str, color: u32, flags: u32) {
    // SAFETY: NATIVE_UI_FONT 0 selects the borrowed DEFAULT_GUI_FONT stock object.
    draw_label(dc, rect, text, color, flags | 0x800, 0);
}

struct PreviewFont {
    spec: (rspdf::engine::TextFont, i32),
    handle: H,
}

impl Drop for PreviewFont {
    fn drop(&mut self) {
        // SAFETY: draw_label restores the previous font before we release this one.
        unsafe {
            DeleteObject(self.handle);
        }
    }
}

fn preview_face(font: rspdf::engine::TextFont) -> (&'static str, bool, bool) {
    use rspdf::engine::TextFont::*;
    match font {
        Helvetica => ("Arial", false, false),
        HelveticaBold => ("Arial", true, false),
        HelveticaOblique => ("Arial", false, true),
        Times => ("Times New Roman", false, false),
        TimesBold => ("Times New Roman", true, false),
        TimesItalic => ("Times New Roman", false, true),
        Courier => ("Courier New", false, false),
        CourierBold => ("Courier New", true, false),
        CourierOblique => ("Courier New", false, true),
    }
}

pub fn preview_text(
    dc: H,
    rect: [i32; 4],
    text: &str,
    color: u32,
    spec: (rspdf::engine::TextFont, i32),
) {
    with_preview_font(spec, |font| draw_label(dc, rect, text, color, 0x828, font));
}

fn with_preview_font<T>(spec: (rspdf::engine::TextFont, i32), draw: impl FnOnce(H) -> T) -> T {
    thread_local! {
        static PREVIEW_FONT: RefCell<Option<PreviewFont>> = const { RefCell::new(None) };
    }
    PREVIEW_FONT.with_borrow_mut(|cache| {
        if !cache.as_ref().is_some_and(|font| font.spec == spec) {
            let (face, bold, italic) = preview_face(spec.0);
            let mut font = LogFont {
                height: -spec.1,
                width: 0,
                escapement: 0,
                orientation: 0,
                weight: if bold { 700 } else { 400 },
                italic: u8::from(italic),
                underline: 0,
                strike_out: 0,
                char_set: 1,
                out_precision: 0,
                clip_precision: 0,
                quality: 4,
                pitch_and_family: 0,
                face_name: [0; 32],
            };
            for (dest, unit) in font.face_name.iter_mut().zip(face.encode_utf16()) {
                *dest = unit;
            }
            // SAFETY: the font descriptor and terminated face name live through this call.
            let handle = unsafe { CreateFontIndirectW(&font) };
            *cache = (handle != 0).then(|| PreviewFont { spec, handle });
        }
        draw(cache.as_ref().map_or(0, |font| font.handle))
    })
}

fn signature_text_extent(dc: H, text: &[u16], font: H) -> Option<[i32; 2]> {
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn GetTextExtentPoint32W(dc: H, text: *const u16, length: i32, size: *mut [i32; 2]) -> i32;
    }
    if font == 0 {
        return None;
    }
    let mut size = [0; 2];
    // SAFETY: the DC and cached font are live, and the slice supplies the measured units.
    let ok = unsafe {
        let old = SelectObject(dc, font);
        let ok = GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32, &mut size);
        SelectObject(dc, old);
        ok
    };
    (ok != 0).then_some(size)
}

pub(crate) fn signature_text_preview(
    dc: H,
    rect: [i32; 4],
    text: &str,
    color: u32,
    (font, size): (rspdf::engine::TextFont, i32),
) {
    let available = [rect[2] - rect[0], rect[3] - rect[1]];
    let units: Vec<_> = text.encode_utf16().collect();
    let (mut low, mut high, mut fitted) = (1, size, 0);
    while low <= high {
        let trial = (low + high) / 2;
        let fits = with_preview_font((font, trial), |handle| {
            signature_text_extent(dc, &units, handle)
                .is_some_and(|[w, h]| w + 2 <= available[0] && h + 2 <= available[1])
        });
        if fits {
            fitted = trial;
            low = trial + 1;
        } else {
            high = trial - 1;
        }
    }
    if fitted != 0 {
        with_preview_font((font, fitted), |handle| {
            draw_label(dc, rect, text, color, 0x825, handle)
        });
    }
}

/// Raster fallback for characters outside the editable PDF font, or pages
/// too small for its minimum point size.
pub(crate) fn signature_text_pixels(
    text: &str,
    color: u32,
    font: rspdf::engine::TextFont,
    size: i32,
) -> Option<(Vec<u8>, i32, i32)> {
    let units: Vec<_> = text.encode_utf16().collect();
    let point_pixels = (size * 3).clamp(24, 288);
    // SAFETY: the memory DC is independent and deleted after measurement.
    let dc = unsafe { CreateCompatibleDC(0) };
    if dc == 0 {
        return None;
    }
    let measured = with_preview_font((font, point_pixels), |handle| {
        signature_text_extent(dc, &units, handle)
    });
    unsafe { DeleteDC(dc) };
    let [w, h] = measured?;
    let pad = (point_pixels / 12).max(4);
    let (w, h) = (w + pad * 2, h + pad * 2);
    let (w, h) = if w > 4096 {
        let ratio = 4096.0 / f64::from(w);
        (4096, (f64::from(h) * ratio).ceil() as i32)
    } else {
        (w, h)
    };
    let (bitmap, bits) = PreviewBitmap::new(w, h)?;
    fill(bitmap.dc, [0, 0, w, h], 0x00ff_ffff);
    signature_text_preview(
        bitmap.dc,
        [2, 2, w - 2, h - 2],
        text,
        0,
        (font, point_pixels),
    );
    // SAFETY: flush pending GDI writes before reading the owned top-down DIB.
    let source = unsafe {
        #[link(name = "gdi32")]
        unsafe extern "system" {
            fn GdiFlush() -> i32;
        }
        GdiFlush();
        std::slice::from_raw_parts(bits, (w * h * 4) as usize)
    };
    let mut pixels = Vec::with_capacity(source.len());
    for row in source.chunks_exact(w as usize * 4).rev() {
        for pixel in row.as_chunks::<4>().0 {
            pixels.extend_from_slice(&[
                (color >> 16) as u8,
                (color >> 8) as u8,
                color as u8,
                255 - pixel[0],
            ]);
        }
    }
    Some((pixels, w, h))
}

pub fn watermark_preview_text(
    dc: H,
    [x, y]: [i32; 2],
    text: &str,
    color: u32,
    font: rspdf::engine::TextFont,
    size: i32,
    rotation: f32,
) {
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn SetTextAlign(dc: H, flags: u32) -> u32;
        fn TextOutW(dc: H, x: i32, y: i32, text: *const u16, length: i32) -> i32;
    }
    let (face, bold, italic) = preview_face(font);
    let mut log = LogFont {
        height: -size,
        width: 0,
        escapement: (-rotation * 10.0).round() as i32,
        orientation: (-rotation * 10.0).round() as i32,
        weight: if bold { 700 } else { 400 },
        italic: u8::from(italic),
        underline: 0,
        strike_out: 0,
        char_set: 1,
        out_precision: 0,
        clip_precision: 0,
        quality: 4,
        pitch_and_family: 0,
        face_name: [0; 32],
    };
    for (unit, value) in log.face_name.iter_mut().zip(face.encode_utf16()) {
        *unit = value;
    }
    let text = wide(text);
    // SAFETY: the descriptor and string are live, and the font is deselected before deletion.
    unsafe {
        let handle = CreateFontIndirectW(&log);
        if handle == 0 {
            return;
        }
        let saved = SaveDC(dc);
        if saved != 0 {
            SelectObject(dc, handle);
            SetTextAlign(dc, 0x1e); // TA_CENTER | TA_BASELINE
            SetTextColor(dc, color);
            SetBkMode(dc, 1);
            TextOutW(dc, x, y, text.as_ptr(), text.len().saturating_sub(1) as i32);
            RestoreDC(dc, saved);
        }
        DeleteObject(handle);
    }
}

/// Draws text with a role font derived from the system UI font at `dpi`.
/// Falls back to the stock UI font if the system does not supply one.
pub fn label_role(
    dc: H,
    rect: [i32; 4],
    text: &str,
    color: u32,
    flags: u32,
    role: TextRole,
    dpi: i32,
) {
    let font = role_font(role, dpi);
    draw_label(dc, rect, text, color, flags | 0x800, font);
}

fn draw_label(dc: H, mut rect: [i32; 4], text: &str, color: u32, flags: u32, font: H) {
    let text = wide(text);
    // SAFETY: dc originates from BeginPaint or WM_DRAWITEM. `font` is either a
    // cached role HFONT owned by ROLE_FONTS or 0 for the borrowed stock object.
    unsafe {
        let object = if font != 0 {
            font
        } else {
            GetStockObject(NATIVE_UI_FONT)
        };
        let old = SelectObject(dc, object);
        let old_mode = SetBkMode(dc, 1);
        let old_color = SetTextColor(dc, color);
        DrawTextW(dc, text.as_ptr(), (text.len() - 1) as i32, &mut rect, flags);
        if old_color != u32::MAX {
            SetTextColor(dc, old_color);
        }
        if old_mode != 0 {
            SetBkMode(dc, old_mode);
        }
        if old != 0 {
            SelectObject(dc, old);
        }
    }
}

/// One HFONT per role for a single DPI, released on Drop or release_fonts().
struct RoleFonts {
    dpi: i32,
    brand: H,
    heading: H,
    emphasis: H,
    body: H,
    caption: H,
}

impl RoleFonts {
    fn create(dpi: i32) -> Option<Self> {
        let mut template: LogFont = unsafe { std::mem::zeroed() };
        // SAFETY: GetObjectW fills a LOGFONTW from the borrowed DEFAULT_GUI_FONT
        // stock object and returns its byte count, or zero on failure.
        let ok = unsafe {
            GetObjectW(
                GetStockObject(NATIVE_UI_FONT),
                size_of::<LogFont>() as i32,
                (&mut template as *mut LogFont).cast(),
            ) != 0
        };
        if !ok || template.face_name[0] == 0 {
            return None;
        }
        let make = |role: TextRole| {
            let mut log = template;
            log.height = -metrics::pixels(role.height(), dpi).max(1);
            log.weight = role.weight();
            log.italic = 0;
            log.underline = 0;
            log.strike_out = 0;
            // SAFETY: `log` is a fully initialized LOGFONTW with a face name
            // copied from the system message font; Windows copies it.
            unsafe { CreateFontIndirectW(&log) }
        };
        let fonts = Self {
            dpi,
            brand: make(TextRole::Brand),
            heading: make(TextRole::Heading),
            emphasis: make(TextRole::Emphasis),
            body: make(TextRole::Body),
            caption: make(TextRole::Caption),
        };
        let complete = [
            fonts.brand,
            fonts.heading,
            fonts.emphasis,
            fonts.body,
            fonts.caption,
        ]
        .iter()
        .all(|handle| *handle != 0);
        if complete { Some(fonts) } else { None }
    }

    fn handle(&self, role: TextRole) -> H {
        match role {
            TextRole::Brand => self.brand,
            TextRole::Heading => self.heading,
            TextRole::Emphasis => self.emphasis,
            TextRole::Body => self.body,
            TextRole::Caption => self.caption,
        }
    }
}

impl Drop for RoleFonts {
    fn drop(&mut self) {
        // SAFETY: each nonzero handle was returned by CreateFontIndirectW for
        // this cache and is not selected into any DC outside draw_label.
        unsafe {
            for handle in [
                self.brand,
                self.heading,
                self.emphasis,
                self.body,
                self.caption,
            ] {
                if handle != 0 {
                    DeleteObject(handle);
                }
            }
        }
    }
}

thread_local! {
    static ROLE_FONTS: RefCell<Option<RoleFonts>> = const { RefCell::new(None) };
}

fn role_font(role: TextRole, dpi: i32) -> H {
    ROLE_FONTS.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.as_ref().is_some_and(|fonts| fonts.dpi != dpi) {
            *cache = None;
        }
        if cache.is_none() {
            *cache = RoleFonts::create(dpi);
        }
        cache.as_ref().map_or(0, |fonts| fonts.handle(role))
    })
}

/// Frees cached role fonts. Call from the UI thread during shutdown.
pub fn release_fonts() {
    let _ = ROLE_FONTS.try_with(|cell| {
        cell.borrow_mut().take();
    });
}

pub fn bitmap_rows(dc: H, frame: &Frame, [x, y, width, height]: [i32; 4], dirty: [i32; 4]) -> bool {
    if (width, height) != (frame.width, frame.height) || width <= 0 || height <= 0 {
        return bitmap(dc, frame, x, y, width, height);
    }
    let start = (dirty[1] - y).clamp(0, height);
    let end = (dirty[3] - y).clamp(start, height);
    let rows = end - start;
    if rows == 0 {
        return true;
    }
    let stride = width as usize * 4;
    let offset = (height - end) as usize * stride;
    let Some(data) = frame.pixels.get(offset..offset + rows as usize * stride) else {
        return false;
    };
    let info = [40, width, rows, 32 << 16 | 1, 0, 0, 0, 0, 0, 0];
    // SAFETY: the bottom-up DIB slice covers exactly the requested physical rows.
    unsafe {
        SetDIBitsToDevice(
            dc,
            x,
            y + start,
            width as u32,
            rows as u32,
            0,
            0,
            0,
            rows as u32,
            data.as_ptr(),
            info.as_ptr(),
            0,
        ) > 0
    }
}

pub fn bitmap(dc: H, frame: &Frame, x: i32, y: i32, w: i32, h: i32) -> bool {
    if w <= 0
        || h <= 0
        || frame.width <= 0
        || frame.height <= 0
        || (frame.width as usize)
            .checked_mul(frame.height as usize)
            .and_then(|n| n.checked_mul(4))
            != Some(frame.pixels.len())
    {
        return false;
    }
    let info = [
        40,
        frame.width,
        frame.height,
        32 << 16 | 1,
        0,
        0,
        0,
        0,
        0,
        0,
    ];
    // SAFETY: this validates the tight BGRA buffer before passing it to the live DC.
    unsafe {
        if (w, h) == (frame.width, frame.height) {
            return SetDIBitsToDevice(
                dc,
                x,
                y,
                w as u32,
                h as u32,
                0,
                0,
                0,
                h as u32,
                frame.pixels.as_ptr(),
                info.as_ptr(),
                0,
            ) > 0;
        }
        SetStretchBltMode(dc, 4);
        StretchDIBits(
            dc,
            x,
            y,
            w,
            h,
            0,
            0,
            frame.width,
            frame.height,
            frame.pixels.as_ptr(),
            info.as_ptr(),
            0,
            0xcc0020,
        ) > 0
    }
}

const MENU_TITLES: [[&str; 6]; 2] = [
    [
        "&Archivo",
        "A&notaciones",
        "Editar &PDF",
        "&Herramientas",
        "&Ver",
        "A&yuda",
    ],
    [
        "&File",
        "&Annotate",
        "Edit &PDF",
        "&Tools",
        "&View",
        "&Help",
    ],
];

fn menu_title(data: usize) -> Option<&'static str> {
    let index = data.checked_sub(1)?;
    let count = MENU_TITLES[0].len();
    MENU_TITLES.get(index / count)?.get(index % count).copied()
}

#[repr(C)]
#[derive(Default)]
struct MenuItemInfo {
    size: u32,
    mask: u32,
    kind: u32,
    state: u32,
    id: u32,
    submenu: H,
    checked: H,
    unchecked: H,
    data: usize,
    text: *mut u16,
    len: u32,
    bitmap: H,
}

#[repr(C)]
struct MenuInfo {
    size: u32,
    mask: u32,
    style: u32,
    max_height: u32,
    brush: H,
    help: u32,
    data: usize,
}

#[repr(C)]
pub struct MenuMeasure {
    pub kind: u32,
    pub control: u32,
    id: u32,
    width: u32,
    pub height: u32,
    data: usize,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SetMenuItemInfoW(menu: H, item: u32, by_position: i32, info: *const MenuItemInfo) -> i32;
    fn SetMenuInfo(menu: H, info: *const MenuInfo) -> i32;
    fn DrawMenuBar(window: H) -> i32;
    fn SetMenu(window: H, menu: H) -> i32;
    fn GetDC(window: H) -> H;
    fn ReleaseDC(window: H, dc: H) -> i32;
}

/// Updates every occurrence of a command and grays out empty submenus.
pub fn sync_menu_commands(window: H, redraw: bool, available: impl Fn(usize) -> bool) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetMenuItemCount(menu: H) -> i32;
        fn GetSubMenu(menu: H, index: i32) -> H;
        fn GetMenuItemID(menu: H, index: i32) -> u32;
        fn GetMenuState(menu: H, index: u32, flags: u32) -> u32;
        fn EnableMenuItem(menu: H, index: u32, flags: u32) -> i32;
    }

    fn sync(menu: H, available: &impl Fn(usize) -> bool) -> (bool, bool) {
        const BY_POSITION: u32 = 0x400;
        let mut any = false;
        let mut changed = false;
        // SAFETY: submenu handles are borrowed from the live reader menu on its UI thread.
        unsafe {
            for index in 0..GetMenuItemCount(menu) {
                let child = GetSubMenu(menu, index);
                let enabled = if child != 0 {
                    sync(child, available).0
                } else {
                    let id = GetMenuItemID(menu, index);
                    if id == 0 || id == u32::MAX {
                        continue;
                    }
                    available(id as usize)
                };
                any |= enabled;
                let state = GetMenuState(menu, index as u32, BY_POSITION);
                if state != u32::MAX && (state & 3 == 0) != enabled {
                    EnableMenuItem(
                        menu,
                        index as u32,
                        BY_POSITION | if enabled { 0 } else { 1 },
                    );
                    changed = true;
                }
            }
        }
        (any, changed)
    }

    // SAFETY: the reader owns this menu.
    unsafe {
        let menu = GetMenu(window);
        if menu != 0 {
            let (_, changed) = sync(menu, &available);
            if changed && redraw {
                DrawMenuBar(window);
            }
        }
    }
}

pub fn replace_menu(window: H, menu: H) -> std::io::Result<()> {
    // SAFETY: this UI thread owns the live window and both menus. SetMenu detaches the old one.
    unsafe {
        let previous = GetMenu(window);
        if SetMenu(window, menu) == 0 {
            let error = std::io::Error::last_os_error();
            DestroyMenu(menu);
            return Err(error);
        }
        if previous != 0 {
            DestroyMenu(previous);
        }
    }
    Ok(())
}

pub fn theme_menu_bar(window: H, color: u32, brush: &mut H) {
    // SAFETY: menu is owned by the live reader; the brush is retained for its lifetime.
    unsafe {
        let menu = GetMenu(window);
        let next = CreateSolidBrush(color);
        if next == 0 {
            return;
        }
        let info = MenuInfo {
            size: size_of::<MenuInfo>() as u32,
            mask: 2,
            style: 0,
            max_height: 0,
            brush: next,
            help: 0,
            data: 0,
        };
        if SetMenuInfo(menu, &info) == 0 {
            DeleteObject(next);
            return;
        }
        let previous = std::mem::replace(brush, next);
        if previous != 0 {
            DeleteObject(previous);
        }
        DrawMenuBar(window);
    }
}

pub fn measure_menu(window: H, item: &mut MenuMeasure, dpi: i32) -> bool {
    if item.kind != 1 {
        return false;
    }
    let Some(title) = menu_title(item.data) else {
        return false;
    };
    let px = |value| metrics::pixels(value, dpi);
    let font = role_font(TextRole::Caption, dpi);
    let mut bounds = [0; 4];
    let text = wide(title);
    // SAFETY: the window and font are live. Restore the font before releasing the DC.
    let measured = unsafe {
        let dc = GetDC(window);
        if dc == 0 {
            0
        } else {
            let previous = if font == 0 { 0 } else { SelectObject(dc, font) };
            let height = DrawTextW(dc, text.as_ptr(), -1, &mut bounds, 0x420);
            if previous != 0 {
                SelectObject(dc, previous);
            }
            ReleaseDC(window, dc);
            height
        }
    };
    let width = if measured > 0 {
        bounds[2] - bounds[0]
    } else {
        px(8 * title.chars().count().saturating_sub(1) as i32)
    };
    item.width = (width + px(12)) as u32;
    item.height = px(20).max(measured + px(6)) as u32;
    true
}

pub fn draw_menu(item: &DrawItem, dpi: i32, colors: Palette) -> bool {
    if item.kind != 1 {
        return false;
    }
    let Some(title) = menu_title(item.data) else {
        return false;
    };
    let disabled = item.state & 0x6 != 0;
    let selected = !disabled && item.state & 0x41 != 0;
    fill(
        item.dc,
        item.rect,
        if selected {
            colors.selection
        } else {
            colors.surface
        },
    );
    draw_label(
        item.dc,
        item.rect,
        title,
        if disabled {
            colors.secondary_text
        } else if selected {
            colors.selection_text
        } else {
            colors.text
        },
        0x25 | if item.state & 0x100 != 0 { 0x100000 } else { 0 },
        role_font(TextRole::Caption, dpi),
    );
    true
}

pub fn menu_key(character: u16, english: bool) -> Option<usize> {
    let key = char::from_u32(u32::from(character))?.to_ascii_lowercase();
    MENU_TITLES[usize::from(english)].iter().position(|label| {
        label
            .split_once('&')
            .and_then(|(_, rest)| rest.chars().next())
            .is_some_and(|letter| letter.to_ascii_lowercase() == key)
    })
}

pub fn menu(english: bool, language: crate::language::Preference) -> std::io::Result<(H, H)> {
    struct OwnedMenu(H);
    impl OwnedMenu {
        fn new(popup: bool) -> std::io::Result<Self> {
            // SAFETY: Windows returns an owned menu or NULL on failure.
            let handle = unsafe {
                if popup {
                    CreatePopupMenu()
                } else {
                    CreateMenu()
                }
            };
            if handle == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(Self(handle))
            }
        }
        fn append(&self, flags: u32, id: usize, label: &str) -> std::io::Result<()> {
            // SAFETY: Windows copies the terminated label during AppendMenuW.
            if unsafe { AppendMenuW(self.0, flags, id, wide(label).as_ptr()) } == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        }
        fn attach(&self, child: Self, label: &str) -> std::io::Result<H> {
            self.append(16, child.0 as usize, label)?;
            let handle = child.0;
            std::mem::forget(child);
            Ok(handle)
        }
    }
    impl Drop for OwnedMenu {
        fn drop(&mut self) {
            // SAFETY: attached children transfer ownership to this menu.
            unsafe {
                DestroyMenu(self.0);
            }
        }
    }
    let menu = OwnedMenu::new(false)?;
    let file = OwnedMenu::new(true)?;
    let edit = OwnedMenu::new(true)?;
    let view = OwnedMenu::new(true)?;
    let theme = OwnedMenu::new(true)?;
    let languages = OwnedMenu::new(true)?;
    let annotate = OwnedMenu::new(true)?;
    let annotate_color = OwnedMenu::new(true)?;
    let annotate_width = OwnedMenu::new(true)?;
    let content = OwnedMenu::new(true)?;
    let content_size = OwnedMenu::new(true)?;
    let content_color = OwnedMenu::new(true)?;
    let content_image = OwnedMenu::new(true)?;
    let export = OwnedMenu::new(true)?;
    let forms = OwnedMenu::new(true)?;
    let help = OwnedMenu::new(true)?;
    if english {
        annotate.append(0, 52, "&Annotate workspace")?;
        annotate.append(0x800, 0, "")?;
        annotate.append(0, 85, "&Select")?;
        annotate.append(0, 60, "&Highlight selection\tCtrl+H")?;
        annotate.append(0, 61, "&Underline selection")?;
        annotate.append(0, 62, "&Strike out selection")?;
        annotate.append(0, 63, "Add &note")?;
        annotate.append(0, 67, "&Rectangle")?;
        annotate.append(0, 68, "&Ellipse")?;
        annotate.append(0, 75, "&Line")?;
        annotate.append(0, 76, "&Arrow")?;
        annotate.append(0, 77, "&Freehand")?;
        annotate.append(0x800, 0, "")?;
        annotate.append(0, 69, "&Comments panel")?;
        annotate.append(0x800, 0, "")?;
        annotate_color.append(0, 70, "&Yellow")?;
        annotate_color.append(0, 71, "&Green")?;
        annotate_color.append(0, 72, "&Blue")?;
        annotate_color.append(0, 73, "Pin&k")?;
        annotate_color.append(0, 74, "&Orange")?;
        annotate_width.append(0, 81, "&Thin")?;
        annotate_width.append(0, 82, "&Medium")?;
        annotate_width.append(0, 83, "&Thick")?;
        annotate.attach(annotate_width, "&Width")?;
        annotate.append(0x800, 0, "")?;
        annotate.append(0, 64, "&Undo\tCtrl+Z")?;
        annotate.append(0, 65, "&Redo\tCtrl+Y")?;
        annotate.append(0x800, 0, "")?;
        annotate.append(0, 66, "Save &as…\tCtrl+S")?;
        edit.append(0, 40, "&Find…\tCtrl+F")?;
        edit.append(0, 46, "&Copy\tCtrl+C")?;
        edit.append(0, 49, "Select &all\tCtrl+A")?;
        export.append(0, 47, "Export &page…")?;
        export.append(0, 48, "Export &document…")?;
        edit.append(0, 22, "&Organize pages…")?;
        edit.append(0, 23, "&Combine PDFs…")?;
        edit.append(0, 24, "Di&vide document…")?;
        export.append(0, 390, "Export as &images…")?;
        edit.attach(export, "&Export")?;
        edit.append(0, 320, "Add &watermark…")?;
        edit.append(0, 360, "&Headers, footers and numbering…")?;
        edit.append(0, 340, "Insert visual &signature…")?;
        forms.append(0, 354, "&Fill form")?;
        forms.append(0, 350, "Read form &fields")?;
        forms.append(0, 351, "Edit &text field…")?;
        forms.append(0, 352, "Toggle check/radio…")?;
        forms.append(0, 353, "Choose list &option…")?;
        edit.attach(forms, "&Forms")?;

        edit.append(0, 370, "&Compress PDF…")?;
        if rspdf::experimental_qpdf::enabled() {
            edit.append(
                0,
                crate::qpdf_dialog::OPTIMIZE,
                "Optimize structure (experimental)…",
            )?;
            edit.append(
                0,
                crate::qpdf_dialog::PROTECT,
                "Protect with AES-256 (experimental)…",
            )?;
        }
        edit.append(
            0,
            crate::batch_dialog::WATERMARK_COMMAND,
            "Batch watermarks…",
        )?;
        edit.append(0, crate::batch_dialog::COMMAND, "Batch compression…")?;
        edit.append(
            0,
            crate::batch_dialog::EXPORT_COMMAND,
            "Batch image export…",
        )?;
        edit.append(0x800, 0, "")?;
        edit.append(0, 380, "Local &OCR…")?;
        content.append(0, 53, "&Edit PDF workspace")?;
        content.append(0x800, 0, "")?;
        content.append(0, 85, "&Select object")?;
        content.append(0, 204, "&Edit object text…")?;
        content.append(0, 206, "Edit object &position…")?;
        content.append(0, 207, "Edit image si&ze…")?;
        content.append(0, 205, "&Delete object")?;
        content.append(0x800, 0, "")?;
        content.append(0, 86, "Insert &text…")?;
        content_size.append(0, 90, "12 pt")?;
        content_size.append(0, 91, "18 pt")?;
        content_size.append(0, 92, "24 pt")?;
        content.attach(content_size, "Text &size")?;
        content_color.append(0, 93, "&Black")?;
        content_color.append(0, 94, "&Blue")?;
        content_color.append(0, 95, "&Red")?;
        content_color.append(0, 96, "&Green")?;
        content.attach(content_color, "Text &color")?;
        content.append(0, 87, "Insert &image…")?;
        content_image.append(0, 97, "&Small")?;
        content_image.append(0, 98, "&Medium")?;
        content_image.append(0, 99, "&Large")?;
        content.attach(content_image, "Image &size")?;
    } else {
        annotate.append(0, 52, "Espacio &Anotaciones")?;
        annotate.append(0x800, 0, "")?;
        annotate.append(0, 85, "&Seleccionar")?;
        annotate.append(0, 60, "&Resaltar selección\tCtrl+H")?;
        annotate.append(0, 61, "&Subrayar selección")?;
        annotate.append(0, 62, "&Tachar selección")?;
        annotate.append(0, 63, "Añadir &nota")?;
        annotate.append(0, 67, "&Rectángulo")?;
        annotate.append(0, 68, "&Elipse")?;
        annotate.append(0, 75, "&Línea")?;
        annotate.append(0, 76, "&Flecha")?;
        annotate.append(0, 77, "Dibujo &libre")?;
        annotate.append(0x800, 0, "")?;
        annotate.append(0, 69, "Panel de &comentarios")?;
        annotate.append(0x800, 0, "")?;
        annotate_color.append(0, 70, "&Amarillo")?;
        annotate_color.append(0, 71, "&Verde")?;
        annotate_color.append(0, 72, "&Azul")?;
        annotate_color.append(0, 73, "R&osa")?;
        annotate_color.append(0, 74, "&Naranja")?;
        annotate_width.append(0, 81, "&Fino")?;
        annotate_width.append(0, 82, "&Medio")?;
        annotate_width.append(0, 83, "&Grueso")?;
        annotate.attach(annotate_width, "&Grosor")?;
        annotate.append(0x800, 0, "")?;
        annotate.append(0, 64, "&Deshacer\tCtrl+Z")?;
        annotate.append(0, 65, "&Rehacer\tCtrl+Y")?;
        annotate.append(0x800, 0, "")?;
        annotate.append(0, 66, "Guardar &como…\tCtrl+S")?;
        edit.append(0, 40, "&Buscar…\tCtrl+F")?;
        edit.append(0, 46, "&Copiar\tCtrl+C")?;
        edit.append(0, 49, "Seleccionar &todo\tCtrl+A")?;
        export.append(0, 47, "Exportar &página…")?;
        export.append(0, 48, "Exportar &documento…")?;
        edit.append(0, 22, "Organizar &páginas…")?;
        edit.append(0, 23, "&Combinar PDFs…")?;
        edit.append(0, 24, "Di&vidir documento…")?;
        export.append(0, 390, "Exportar como &imágenes…")?;
        edit.attach(export, "&Exportar")?;
        edit.append(0, 320, "Añadir &marca de agua…")?;
        edit.append(0, 360, "Encabezados, pies y &numeración…")?;
        edit.append(0, 340, "Insertar &firma visual…")?;
        forms.append(0, 354, "&Rellenar formulario")?;
        forms.append(0, 350, "Leer campos de &formulario")?;
        forms.append(0, 351, "Editar campo de &texto…")?;
        forms.append(0, 352, "Alternar casilla/opción…")?;
        forms.append(0, 353, "Elegir &opción de lista…")?;
        edit.attach(forms, "&Formularios")?;

        edit.append(0, 370, "&Comprimir PDF…")?;
        if rspdf::experimental_qpdf::enabled() {
            edit.append(
                0,
                crate::qpdf_dialog::OPTIMIZE,
                "Optimización estructural (experimental)…",
            )?;
            edit.append(
                0,
                crate::qpdf_dialog::PROTECT,
                "Proteger con AES-256 (experimental)…",
            )?;
        }
        edit.append(
            0,
            crate::batch_dialog::WATERMARK_COMMAND,
            "Marcas de agua por lotes…",
        )?;
        edit.append(0, crate::batch_dialog::COMMAND, "Compresión por lotes…")?;
        edit.append(
            0,
            crate::batch_dialog::EXPORT_COMMAND,
            "Exportar imágenes por lotes…",
        )?;
        edit.append(0x800, 0, "")?;
        edit.append(0, 380, "OCR &local…")?;
        content.append(0, 53, "Espacio &Editar PDF")?;
        content.append(0x800, 0, "")?;
        content.append(0, 85, "&Seleccionar objeto")?;
        content.append(0, 204, "&Editar texto del objeto…")?;
        content.append(0, 206, "Editar &posición del objeto…")?;
        content.append(0, 207, "Editar &tamaño de imagen…")?;
        content.append(0, 205, "&Eliminar objeto")?;
        content.append(0x800, 0, "")?;
        content.append(0, 86, "Insertar &texto…")?;
        content_size.append(0, 90, "12 pt")?;
        content_size.append(0, 91, "18 pt")?;
        content_size.append(0, 92, "24 pt")?;
        content.attach(content_size, "Tamaño de &texto")?;
        content_color.append(0, 93, "&Negro")?;
        content_color.append(0, 94, "&Azul")?;
        content_color.append(0, 95, "&Rojo")?;
        content_color.append(0, 96, "&Verde")?;
        content.attach(content_color, "Color de &texto")?;
        content.append(0, 87, "Insertar &imagen…")?;
        content_image.append(0, 97, "&Pequeña")?;
        content_image.append(0, 98, "&Mediana")?;
        content_image.append(0, 99, "&Grande")?;
        content.attach(content_image, "Tamaño de &imagen")?;
    }
    if english {
        file.append(0, 1, "&Open…")?;
        file.append(0, 410, "&Print…\tCtrl+P")?;
        file.append(0, 20, "&Home")?;
        file.append(0x800, 0, "")?;
        file.append(
            0,
            crate::default_app::CMD_SET_DEFAULT,
            "Set as &default PDF reader…",
        )?;
        file.append(0x800, 0, "")?;
        file.append(0, 21, "Clear &history…")?;
        file.append(0x800, 0, "")?;
        file.append(0, 9, "&Close document")?;
    } else {
        file.append(0, 1, "&Abrir…")?;
        file.append(0, 410, "&Imprimir…\tCtrl+P")?;
        file.append(0, 20, "&Inicio")?;
        file.append(0x800, 0, "")?;
        file.append(
            0,
            crate::default_app::CMD_SET_DEFAULT,
            "Establecer como lector &predeterminado…",
        )?;
        file.append(0x800, 0, "")?;
        file.append(0, 21, "&Limpiar historial…")?;
        file.append(0x800, 0, "")?;
        file.append(0, 9, "&Cerrar documento")?;
    }
    let labels = if english {
        [
            "&Previous page",
            "&Next page",
            "Zoom out",
            "Zoom in",
            "Fit page",
            "Fit width",
        ]
    } else {
        [
            "Página &anterior",
            "Página &siguiente",
            "Reducir zoom",
            "Ampliar zoom",
            "Ajustar página",
            "Ajustar ancho",
        ]
    };
    for (id, label) in [2, 3, 4, 5, 6, 7].into_iter().zip(labels) {
        view.append(0, id, label)?;
    }
    view.append(0x800, 0, "")?;
    view.append(
        0,
        51,
        if english {
            "&Reading mode"
        } else {
            "Modo &lectura"
        },
    )?;
    view.append(
        0,
        84,
        if english {
            "Annotation &bar"
        } else {
            "&Barra de anotaciones"
        },
    )?;
    let labels = if english {
        ["Light", "Dark", "System"]
    } else {
        ["Claro", "Oscuro", "Sistema"]
    };
    for (id, label) in crate::theme::Preference::COMMANDS.into_iter().zip(labels) {
        theme.append(0, id, label)?;
    }
    view.append(
        0,
        33,
        if english {
            "Page &thumbnails"
        } else {
            "&Miniaturas de páginas"
        },
    )?;
    let theme_handle = view.attach(theme, if english { "&Theme" } else { "&Tema" })?;
    let options = if english {
        ["Automatic (system)", "Español", "English"]
    } else {
        ["Automático (sistema)", "Español", "English"]
    };
    for (choice, label) in crate::language::Preference::OPTIONS
        .into_iter()
        .zip(options)
    {
        languages.append(0, choice.command(), label)?;
    }
    // SAFETY: the detached menu owns all three contiguous command items.
    unsafe {
        CheckMenuRadioItem(
            languages.0,
            crate::language::Preference::FIRST as u32,
            crate::language::Preference::LAST as u32,
            language.command() as u32,
            0,
        );
    }
    view.attach(languages, if english { "&Language" } else { "&Idioma" })?;
    if english {
        help.append(0, CMD_CHECK_UPDATES, "Check for &updates…")?;
        help.append(0, CMD_ABOUT, "&About RSPDF…")?;
        help.append(0x800, 0, "")?;
        help.append(0, CMD_SOURCE, "&Source code")?;
        help.append(0, CMD_REPORT_ISSUE, "&Report an issue")?;
        help.append(0x800, 0, "")?;
        help.append(0, CMD_SUPPORT, "&Support the project")?;
        help.append(0, CMD_LICENSES, "&Licenses and notices")?;
    } else {
        help.append(0, CMD_CHECK_UPDATES, "Buscar act&ualizaciones…")?;
        help.append(0, CMD_ABOUT, "&Acerca de RSPDF…")?;
        help.append(0x800, 0, "")?;
        help.append(0, CMD_SOURCE, "Código &fuente")?;
        help.append(0, CMD_REPORT_ISSUE, "&Informar de un problema")?;
        help.append(0x800, 0, "")?;
        help.append(0, CMD_SUPPORT, "&Apoyar el proyecto")?;
        help.append(0, CMD_LICENSES, "&Licencias y avisos")?;
    }
    let _color_menu = annotate.attach(
        annotate_color,
        if english {
            "Annotation &color"
        } else {
            "&Color de anotación"
        },
    )?;
    let titles = MENU_TITLES[usize::from(english)];
    for (index, (submenu, title)) in [file, annotate, content, edit, view, help]
        .into_iter()
        .zip(titles)
        .enumerate()
    {
        menu.attach(submenu, title)?;
        let info = MenuItemInfo {
            size: size_of::<MenuItemInfo>() as u32,
            mask: 0x120,
            kind: 0x100,
            data: 1 + usize::from(english) * titles.len() + index,
            ..MenuItemInfo::default()
        };
        // SAFETY: this item belongs to the menu. Its data identifies this menu's own locale.
        unsafe {
            if SetMenuItemInfoW(menu.0, index as u32, 1, &info) == 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
    }
    let handle = menu.0;
    std::mem::forget(menu);
    Ok((handle, theme_handle))
}
#[cfg(test)]
mod tests {
    use super::Layout;

    #[test]
    fn scales_reader_geometry_at_common_dpi() {
        for dpi in [96, 120, 144, 192] {
            let scale = |dip| dip * dpi / 96;
            let width = scale(1024);
            let height = scale(820);
            let layout = Layout::new([0, 0, width, height], dpi, true);
            assert_eq!(
                layout.canvas,
                [
                    scale(160),
                    scale(
                        crate::design::metrics::TOOLBAR_HEIGHT + crate::design::metrics::TAB_HEIGHT
                    ),
                    width,
                    height - scale(crate::design::metrics::STATUS_HEIGHT)
                ]
            );
            let [left, top, right, bottom] = layout.thumbnail(0);
            assert!(0 <= left && left < right && right < layout.canvas[0]);
            assert!(top >= layout.canvas[1] && bottom <= layout.canvas[3]);
            let narrow = Layout::new([0, 0, scale(560), height], dpi, true);
            assert_eq!(narrow.canvas[0], 0);
        }
    }
}

/// Bounded bitmap retained for the lifetime of an interaction.
pub struct PreviewBitmap {
    dc: H,
    bitmap: H,
    previous: H,
    width: i32,
    height: i32,
}

impl PreviewBitmap {
    fn new(width: i32, height: i32) -> Option<(Self, *mut u8)> {
        let info = [40, width, -height, 32 << 16 | 1, 0, 0, 0, 0, 0, 0];
        // SAFETY: CreateDIBSection receives a complete 32-bit DIB header.
        unsafe {
            let dc = CreateCompatibleDC(0);
            if dc == 0 {
                return None;
            }
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, info.as_ptr().cast(), 0, &mut bits, 0, 0);
            if bitmap == 0 {
                DeleteDC(dc);
                return None;
            }
            let previous = SelectObject(dc, bitmap);
            Some((
                Self {
                    dc,
                    bitmap,
                    previous,
                    width,
                    height,
                },
                bits.cast(),
            ))
        }
    }

    pub fn from_bgra(width: i32, height: i32, pixels: &[u8], alpha: bool) -> Option<Self> {
        let size = rspdf::engine::ObjectLayers::byte_len(width, height)?;
        if pixels.len() != size {
            return None;
        }
        let (bitmap, bits) = Self::new(width, height)?;
        // SAFETY: the top-down DIB owns exactly this writable buffer.
        let dest = unsafe { std::slice::from_raw_parts_mut(bits, size) };
        if !alpha {
            dest.copy_from_slice(pixels);
        } else {
            for (src, dst) in pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dest.as_chunks_mut::<4>().0)
            {
                let alpha = u16::from(src[3]);
                for channel in 0..3 {
                    dst[channel] = ((u16::from(src[channel]) * alpha + 127) / 255) as u8;
                }
                dst[3] = src[3];
            }
        }
        Some(bitmap)
    }

    pub fn page_thumbnail(frame: &Frame) -> Option<Self> {
        if frame.width <= 0 || frame.height <= 0 {
            return None;
        }
        let scale = (420.0 / f64::from(frame.width.max(frame.height))).min(1.0);
        let w = (f64::from(frame.width) * scale).round().max(1.0) as i32;
        let h = (f64::from(frame.height) * scale).round().max(1.0) as i32;
        let (thumbnail, _) = Self::new(w, h)?;
        bitmap(thumbnail.dc, frame, 0, 0, w, h).then_some(thumbnail)
    }

    pub fn from_frame(frame: &Frame, bounds: rspdf::text::TextRect) -> Option<Self> {
        let [x, y, right, bottom] =
            crate::objects::rect_screen([0, 0, frame.width, frame.height], bounds);
        let x = x.clamp(0, frame.width);
        let y = y.clamp(0, frame.height);
        let width = right.clamp(x, frame.width) - x;
        let height = bottom.clamp(y, frame.height) - y;
        if width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > 4_194_304 {
            return None;
        }
        let (bitmap, bits) = Self::new(width, height)?;
        for row in 0..height as usize {
            let start = ((frame.height as usize - 1 - y as usize - row) * frame.width as usize
                + x as usize)
                * 4;
            let src = frame.pixels.get(start..start + width as usize * 4)?;
            // SAFETY: rows are disjoint and fit inside the owned DIB.
            unsafe {
                bits.add(row * width as usize * 4)
                    .copy_from_nonoverlapping(src.as_ptr(), src.len());
            }
        }
        Some(bitmap)
    }

    pub fn from_image(data: &[u8], width: u32, height: u32) -> Option<Self> {
        let longest = width.max(height).max(1);
        let cap = longest.min(768);
        let w = (u64::from(width) * u64::from(cap) / u64::from(longest)).max(1) as i32;
        let h = (u64::from(height) * u64::from(cap) / u64::from(longest)).max(1) as i32;
        let (bitmap, bits) = Self::new(w, h)?;
        // SAFETY: the DIB has exactly this number of writable bytes.
        let pixels = unsafe { std::slice::from_raw_parts_mut(bits, (w * h * 4) as usize) };
        Self::decode_image(data, w, h, pixels, true)?;
        Some(bitmap)
    }

    pub fn decode_image(
        data: &[u8],
        w: i32,
        h: i32,
        pixels: &mut [u8],
        premultiplied: bool,
    ) -> Option<()> {
        use crate::theme::{SystemDll, system_api};
        use std::ptr::null_mut;
        #[repr(C)]
        struct StreamVtable {
            query_interface: usize,
            add_ref: usize,
            release: unsafe extern "system" fn(*mut *const StreamVtable) -> u32,
        }
        #[repr(C)]
        struct Startup {
            version: u32,
            callback: usize,
            suppress_thread: i32,
            suppress_codecs: i32,
        }
        let shlwapi = SystemDll::load("shlwapi.dll")?;
        let gdiplus = SystemDll::load("gdiplus.dll")?;
        let stream_from_bytes = system_api!(
            shlwapi,
            "SHCreateMemStream",
            unsafe extern "system" fn(*const u8, u32) -> *mut *const StreamVtable
        );
        let startup_gdi = system_api!(
            gdiplus,
            "GdiplusStartup",
            unsafe extern "system" fn(*mut usize, *const Startup, *mut c_void) -> i32
        );
        let shutdown_gdi =
            system_api!(gdiplus, "GdiplusShutdown", unsafe extern "system" fn(usize));
        let load_image = system_api!(
            gdiplus,
            "GdipLoadImageFromStream",
            unsafe extern "system" fn(*mut *const StreamVtable, *mut H) -> i32
        );
        let dispose_image = system_api!(
            gdiplus,
            "GdipDisposeImage",
            unsafe extern "system" fn(H) -> i32
        );
        let create_bitmap = system_api!(
            gdiplus,
            "GdipCreateBitmapFromScan0",
            unsafe extern "system" fn(i32, i32, i32, i32, *mut u8, *mut H) -> i32
        );
        let graphics_context = system_api!(
            gdiplus,
            "GdipGetImageGraphicsContext",
            unsafe extern "system" fn(H, *mut H) -> i32
        );
        let delete_graphics = system_api!(
            gdiplus,
            "GdipDeleteGraphics",
            unsafe extern "system" fn(H) -> i32
        );
        let interpolation = system_api!(
            gdiplus,
            "GdipSetInterpolationMode",
            unsafe extern "system" fn(H, i32) -> i32
        );
        let compositing = system_api!(
            gdiplus,
            "GdipSetCompositingMode",
            unsafe extern "system" fn(H, i32) -> i32
        );
        let draw_image = system_api!(
            gdiplus,
            "GdipDrawImageRectI",
            unsafe extern "system" fn(H, H, i32, i32, i32, i32) -> i32
        );
        if rspdf::engine::WatermarkImage::byte_len(w as u32, h as u32) != Some(pixels.len()) {
            return None;
        }
        let format = if premultiplied {
            0x000E200B
        } else {
            0x0026200A
        };
        let mut token = 0;
        // SAFETY: bounded encoded bytes and owned DIB stay alive throughout decoding.
        // GDI+ resources are released in reverse order, then the stream and session.
        unsafe {
            let startup = Startup {
                version: 1,
                callback: 0,
                suppress_thread: 0,
                suppress_codecs: 1,
            };
            if startup_gdi(&mut token, &startup, null_mut()) != 0 {
                return None;
            }
            let stream = stream_from_bytes(data.as_ptr(), data.len() as u32);
            let ok = if stream.is_null() {
                false
            } else {
                let mut source = 0;
                let success =
                    if load_image(stream, &mut source) != 0 {
                        false
                    } else {
                        let mut dest = 0;
                        let success =
                            if create_bitmap(w, h, w * 4, format, pixels.as_mut_ptr(), &mut dest)
                                != 0
                            {
                                false
                            } else {
                                let mut graphics = 0;
                                let success = if graphics_context(dest, &mut graphics) != 0 {
                                    false
                                } else {
                                    interpolation(graphics, 7);
                                    compositing(graphics, 1);
                                    let status = draw_image(graphics, source, 0, 0, w, h);
                                    delete_graphics(graphics);
                                    status == 0
                                };
                                dispose_image(dest);
                                success
                            };
                        dispose_image(source);
                        success
                    };
                ((**stream).release)(stream);
                success
            };
            shutdown_gdi(token);
            ok.then_some(())
        }
    }

    pub fn dimensions(&self) -> [i32; 2] {
        [self.width, self.height]
    }

    pub fn fit(&self, width: i32, height: i32) -> (i32, i32) {
        let scale = (f64::from(width) / f64::from(self.width))
            .min(f64::from(height) / f64::from(self.height));
        (
            (f64::from(self.width) * scale).round().max(1.0) as i32,
            (f64::from(self.height) * scale).round().max(1.0) as i32,
        )
    }

    pub fn paint(&self, dc: H, rect: [i32; 4], alpha: u8, source_alpha: bool) {
        let [left, top, right, bottom] = rect;
        if right <= left || bottom <= top {
            return;
        }
        // SAFETY: the source DIB and destination paint DC are live and independent.
        unsafe {
            if !source_alpha
                && alpha == 255
                && right - left == self.width
                && bottom - top == self.height
            {
                BitBlt(
                    dc,
                    left,
                    top,
                    self.width,
                    self.height,
                    self.dc,
                    0,
                    0,
                    0x00cc0020,
                );
                return;
            }
            AlphaBlend(
                dc,
                left,
                top,
                right - left,
                bottom - top,
                self.dc,
                0,
                0,
                self.width,
                self.height,
                (u32::from(alpha) << 16) | (u32::from(source_alpha) << 24),
            );
        }
    }
}

impl Drop for PreviewBitmap {
    fn drop(&mut self) {
        // SAFETY: this object owns the DC and the selected bitmap.
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}
