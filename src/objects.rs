//! Native overlays for top-level PDF object selection in the Edit PDF workspace.
//!
//! Selection geometry reuses the normalized displayed-page coordinates reported
//! by the backend. Bounding boxes are axis-aligned approximations in displayed
//! space: rotated, clipped or overlapping objects may not match the visible ink
//! exactly. This module never mutates the document.
use crate::{chrome, design::Palette, win::*};
use rspdf::{
    engine::{PageObjectInfo, PageObjectKind},
    text::TextRect,
};

/// Converts normalized displayed-page bounds to screen pixels inside `page`.
pub fn rect_screen(page: [i32; 4], bounds: TextRect) -> [i32; 4] {
    let [x, y, w, h] = page;
    let left = x + (bounds.left * f64::from(w)).round() as i32;
    let top = y + (bounds.top * f64::from(h)).round() as i32;
    let right = x + (bounds.right * f64::from(w)).round() as i32;
    let bottom = y + (bounds.bottom * f64::from(h)).round() as i32;
    [
        left.clamp(x, x + w),
        top.clamp(y, y + h),
        right.clamp(x, x + w),
        bottom.clamp(y, y + h),
    ]
}

/// Returns the topmost object under a normalized point. Paint order decides
/// overlaps: later objects are drawn above earlier ones.
pub fn hit_test(objects: &[PageObjectInfo], point: (f64, f64)) -> Option<usize> {
    const EPSILON: f64 = 0.006;
    objects
        .iter()
        .enumerate()
        .rev()
        .find(|(_, object)| {
            point.0 >= object.bounds.left - EPSILON
                && point.0 <= object.bounds.right + EPSILON
                && point.1 >= object.bounds.top - EPSILON
                && point.1 <= object.bounds.bottom + EPSILON
        })
        .map(|(index, _)| index)
}

pub fn resize_handle_half(dpi: i32) -> i32 {
    dip(dpi, 8).max(6) / 2
}

/// Returns the index of a hit resize handle.
pub fn handle_at(rect: [i32; 4], px: i32, py: i32, size: i32) -> Option<u8> {
    let corners = [
        (rect[2], rect[1]),
        (rect[0], rect[3]),
        (rect[2], rect[3]),
        ((rect[0] + rect[2]) / 2, rect[1]),
        ((rect[0] + rect[2]) / 2, rect[3]),
        (rect[0], (rect[1] + rect[3]) / 2),
        (rect[2], (rect[1] + rect[3]) / 2),
    ];
    corners
        .iter()
        .position(|(cx, cy)| (px - cx).abs() <= size && (py - cy).abs() <= size)
        .and_then(|index| u8::try_from(index).ok())
}

/// Applies a pending move or uniform scale to the object bounds for preview.
pub fn preview_bounds(object: &PageObjectInfo, delta: (f64, f64), scale: Option<f64>) -> TextRect {
    let bounds = object.bounds;
    if let Some(factor) = scale {
        let factor = if factor.is_finite() {
            factor.clamp(0.05, 20.0)
        } else {
            1.0
        };
        let width = (bounds.right - bounds.left) * factor;
        let height = (bounds.bottom - bounds.top) * factor;
        TextRect {
            left: bounds.left,
            top: bounds.top,
            right: (bounds.left + width).min(1.0),
            bottom: (bounds.top + height).min(1.0),
        }
    } else {
        let dx = if delta.0.is_finite() {
            delta.0.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let dy = if delta.1.is_finite() {
            delta.1.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        TextRect {
            left: (bounds.left + dx).clamp(0.0, 1.0),
            top: (bounds.top + dy).clamp(0.0, 1.0),
            right: (bounds.right + dx).clamp(0.0, 1.0),
            bottom: (bounds.bottom + dy).clamp(0.0, 1.0),
        }
    }
}

/// Uniform scale factor derived from a normalized pointer position relative to
/// the object's visible top-left corner. The backend anchors scaling there.
#[cfg(test)]
pub fn scale_factor(object: &PageObjectInfo, pointer: (f64, f64)) -> f64 {
    let width = object.bounds.right - object.bounds.left;
    if !width.is_finite() || width <= 1e-6 {
        return 1.0;
    }
    ((pointer.0 - object.bounds.left) / width).clamp(0.05, 20.0)
}

pub fn kind_label(kind: PageObjectKind, english: bool) -> &'static str {
    match (kind, english) {
        (PageObjectKind::Text, false) => "Texto",
        (PageObjectKind::Text, true) => "Text",
        (PageObjectKind::Image, false) => "Imagen",
        (PageObjectKind::Image, true) => "Image",
        (PageObjectKind::Path, false) => "Vector",
        (PageObjectKind::Path, true) => "Path",
        (PageObjectKind::Shading, false) => "Sombreado",
        (PageObjectKind::Shading, true) => "Shading",
        (PageObjectKind::Form, false) => "Formulario XObject",
        (PageObjectKind::Form, true) => "Form XObject",
        (PageObjectKind::Unknown, false) => "Desconocido",
        (PageObjectKind::Unknown, true) => "Unknown",
    }
}

fn short(text: &str, limit: usize) -> String {
    let mut out: String = text.chars().take(limit).collect();
    if text.chars().count() > limit {
        out.push('…');
    }
    out
}

fn percent(value: f64) -> f64 {
    if value.is_finite() {
        value * 100.0
    } else {
        0.0
    }
}

fn yes_no(value: bool, english: bool) -> &'static str {
    match (value, english) {
        (true, true) => "yes",
        (true, false) => "sí",
        (false, true) | (false, false) => "no",
    }
}

/// Property rows for the selected object panel. `preview` replaces geometry
/// while a move or scale drag is active.
pub fn property_lines(
    object: &PageObjectInfo,
    preview: Option<TextRect>,
    english: bool,
) -> Vec<(String, String)> {
    let bounds = preview.unwrap_or(object.bounds);
    let key = |es: &str, en: &str| {
        if english {
            en.to_string()
        } else {
            es.to_string()
        }
    };
    let mut lines = vec![(
        key("Tipo", "Type"),
        kind_label(object.kind, english).to_string(),
    )];
    match object.kind {
        PageObjectKind::Text => {
            if let Some(text) = &object.text {
                lines.push((key("Contenido", "Content"), short(text, 48)));
            }
            lines.push((
                key("Fuente", "Font"),
                object.font.clone().unwrap_or_else(|| "—".into()),
            ));
            lines.push((
                key("Tamaño", "Size"),
                object
                    .font_size
                    .map_or_else(|| "—".into(), |size| format!("{size:.1} pt")),
            ));
            if let Some(color) = object.color {
                lines.push((
                    key("Color", "Color"),
                    format!("R {} G {} B {}", color.red, color.green, color.blue),
                ));
            }
        }
        PageObjectKind::Image => {
            lines.push((
                key("Píxeles", "Pixels"),
                object.pixel_size.map_or_else(
                    || "—".into(),
                    |(width, height)| format!("{width} × {height} px"),
                ),
            ));
            lines.push((
                key("Transparencia (máscara)", "Transparency (mask)"),
                yes_no(object.transparent, english).to_string(),
            ));
        }
        _ => {}
    }
    lines.push((
        key("Posición en página", "Position on page"),
        format!(
            "{:.1} %, {:.1} %",
            percent(bounds.left),
            percent(bounds.top)
        ),
    ));
    lines.push((
        key("Dimensiones en página", "Page dimensions"),
        format!(
            "{:.1} % × {:.1} %",
            percent(bounds.right - bounds.left),
            percent(bounds.bottom - bounds.top)
        ),
    ));
    lines.push((
        key("Transformación", "Transformation"),
        format!(
            "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2}",
            object.matrix[0],
            object.matrix[1],
            object.matrix[2],
            object.matrix[3],
            object.matrix[4],
            object.matrix[5]
        ),
    ));
    lines.push((
        key("Mover", "Move"),
        yes_no(object.movable, english).to_string(),
    ));
    lines.push((
        key("Escalar", "Scale"),
        yes_no(object.resizable, english).to_string(),
    ));
    lines.push((
        key("Editar texto", "Edit text"),
        yes_no(object.text_editable, english).to_string(),
    ));
    lines
}

/// Short label drawn above the selection rectangle.
pub fn selection_label(
    object: &PageObjectInfo,
    preview: Option<TextRect>,
    scaling: bool,
    dragging: bool,
    english: bool,
) -> String {
    let name = kind_label(object.kind, english);
    if dragging && let Some(target) = preview {
        let width = object.bounds.right - object.bounds.left;
        if scaling && width > 1e-6 {
            return format!(
                "{name} · {:.0} %",
                (target.right - target.left) / width * 100.0
            );
        }
        return format!(
            "{name} · Δ {:.1} %, {:.1} %",
            (target.left - object.bounds.left) * 100.0,
            (target.top - object.bounds.top) * 100.0
        );
    }
    match object.kind {
        PageObjectKind::Text => match &object.text {
            Some(text) if !text.is_empty() => format!("{name} · {}", short(text, 28)),
            _ => name.to_string(),
        },
        PageObjectKind::Image => match object.pixel_size {
            Some((width, height)) => format!("{name} · {width}×{height} px"),
            None => name.to_string(),
        },
        _ => name.to_string(),
    }
}

/// Paints the selection rectangle, its corner handles and a type label.
#[allow(clippy::too_many_arguments)]
pub fn paint_selection(
    dc: H,
    page: [i32; 4],
    object: &PageObjectInfo,
    preview: Option<TextRect>,
    colors: Palette,
    dpi: i32,
    label: &str,
    dragging: bool,
) {
    let [page_x, page_y, page_w, page_h] = page;
    if page_w <= 0 || page_h <= 0 {
        return;
    }
    let rect = rect_screen(page, preview.unwrap_or(object.bounds));
    let line = if dragging { 1 } else { dip(dpi, 2).max(1) };
    // SAFETY: painting DC is live; GDI objects are restored and deleted here.
    unsafe {
        let pen = CreatePen(if dragging { 1 } else { 0 }, line, colors.accent);
        if pen == 0 {
            return;
        }
        let old_pen = SelectObject(dc, pen);
        let old_brush = SelectObject(dc, GetStockObject(5));
        Rectangle(dc, rect[0], rect[1], rect[2], rect[3]);
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        DeleteObject(pen);
    }
    if object.resizable && !dragging {
        let half = resize_handle_half(dpi);
        for (cx, cy) in [
            (rect[2], rect[1]),
            (rect[0], rect[3]),
            (rect[2], rect[3]),
            ((rect[0] + rect[2]) / 2, rect[1]),
            ((rect[0] + rect[2]) / 2, rect[3]),
            (rect[0], (rect[1] + rect[3]) / 2),
            (rect[2], (rect[1] + rect[3]) / 2),
        ] {
            let handle = [cx - half, cy - half, cx + half, cy + half];
            chrome::fill(dc, handle, colors.accent);
        }
    }
    let chip_w = (dip(dpi, 14) + label.chars().count() as i32 * dip(dpi, 7)).max(dip(dpi, 40));
    let chip_h = dip(dpi, 20);
    let chip_y = (rect[1] - chip_h - 2).max(page_y);
    let chip_x = rect[0].clamp(page_x, (page_x + page_w - chip_w).max(page_x));
    let chip = [chip_x, chip_y, chip_x + chip_w, chip_y + chip_h];
    chrome::fill(dc, chip, colors.panel);
    // SAFETY: painting DC is live; the chip rectangle lives for this call.
    unsafe {
        let pen = CreatePen(0, 1, colors.accent);
        if pen != 0 {
            let old_pen = SelectObject(dc, pen);
            let old_brush = SelectObject(dc, GetStockObject(5));
            Rectangle(dc, chip[0], chip[1], chip[2], chip[3]);
            SelectObject(dc, old_brush);
            SelectObject(dc, old_pen);
            DeleteObject(pen);
        }
    }
    chrome::label(
        dc,
        [
            chip[0] + dip(dpi, 4),
            chip[1],
            chip[2] - dip(dpi, 4),
            chip[3],
        ],
        label,
        colors.text,
        0x24,
    );
}

/// Paints the read-only properties panel at the top-right of the canvas.
pub fn paint_properties(
    dc: H,
    canvas: [i32; 4],
    lines: &[(String, String)],
    colors: Palette,
    dpi: i32,
    english: bool,
) -> [i32; 4] {
    if lines.is_empty() || canvas[2] - canvas[0] < dip(dpi, 80) {
        return [0; 4];
    }
    let width = dip(dpi, 300)
        .min(canvas[2] - canvas[0] - dip(dpi, 16))
        .max(dip(dpi, 80));
    let row = dip(dpi, 18);
    let pad = dip(dpi, 10);
    let height = pad * 2 + row * (lines.len() as i32 + 1);
    let x1 = canvas[2] - dip(dpi, 8);
    let x0 = x1 - width;
    let y0 = canvas[1] + dip(dpi, 8);
    let y1 = (y0 + height).min(canvas[3] - dip(dpi, 8).max(0));
    if y1 <= y0 {
        return [0; 4];
    }
    let panel = [x0, y0, x1, y1];
    chrome::fill(dc, panel, colors.panel);
    // SAFETY: painting DC is live; the panel rectangle lives for this call.
    unsafe {
        let pen = CreatePen(0, 1, colors.border);
        if pen != 0 {
            let old_pen = SelectObject(dc, pen);
            let old_brush = SelectObject(dc, GetStockObject(5));
            Rectangle(dc, panel[0], panel[1], panel[2], panel[3]);
            SelectObject(dc, old_brush);
            SelectObject(dc, old_pen);
            DeleteObject(pen);
        }
    }
    let title = if english {
        "Object properties"
    } else {
        "Propiedades del objeto"
    };
    let mut y = y0 + pad / 2;
    chrome::label(
        dc,
        [x0 + pad, y, x1 - pad, y + row],
        title,
        colors.text,
        0x24,
    );
    y += row;
    for (key, value) in lines {
        if y + row > y1 - pad / 2 {
            break;
        }
        let text = format!("{key}: {value}");
        chrome::label(
            dc,
            [x0 + pad, y, x1 - pad, y + row],
            &text,
            colors.secondary_text,
            0x24,
        );
        y += row;
    }
    panel
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspdf::engine::AnnotationColor;

    fn object(kind: PageObjectKind, bounds: TextRect) -> PageObjectInfo {
        PageObjectInfo {
            page: 0,
            generation: 1,
            index: 0,
            kind,
            bounds,
            matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            text: Some("Hello".into()),
            font: Some("Helvetica".into()),
            font_size: Some(12.0),
            color: Some(AnnotationColor {
                red: 0,
                green: 0,
                blue: 0,
                alpha: 255,
            }),
            pixel_size: None,
            transparent: false,
            movable: true,
            resizable: false,
            text_editable: true,
            style_edits: 0,
        }
    }

    #[test]
    fn hit_test_prefers_the_topmost_object() {
        let bounds = TextRect {
            left: 0.1,
            top: 0.1,
            right: 0.5,
            bottom: 0.5,
        };
        let mut first = object(PageObjectKind::Text, bounds);
        first.index = 0;
        let mut second = object(PageObjectKind::Image, bounds);
        second.index = 1;
        let objects = vec![first, second];
        assert_eq!(hit_test(&objects, (0.3, 0.3)), Some(1));
        assert_eq!(hit_test(&objects, (0.9, 0.9)), None);
    }

    #[test]
    fn handles_match_resize_edges_and_skip_the_anchor() {
        let rect = [100, 100, 300, 200];
        assert_eq!(handle_at(rect, 100, 100, 8), None);
        assert_eq!(handle_at(rect, 300, 100, 8), Some(0));
        assert_eq!(handle_at(rect, 100, 200, 8), Some(1));
        assert_eq!(handle_at(rect, 300, 200, 8), Some(2));
        assert_eq!(handle_at(rect, 200, 200, 8), Some(4));
        assert_eq!(handle_at(rect, 200, 150, 8), None);
    }

    #[test]
    fn short_text_center_remains_draggable_at_150_percent() {
        let bounds = [100, 100, 300, 124];
        let half = resize_handle_half(144);
        assert_eq!(handle_at(bounds, 200, 112, half), None);
        assert_eq!(handle_at(bounds, 200, 101, half), Some(3));
    }

    #[test]
    fn preview_bounds_reject_non_finite_values_and_keep_single_line_text() {
        let bounds = TextRect {
            left: 0.2,
            top: 0.2,
            right: 0.4,
            bottom: 0.3,
        };
        let mut text = object(PageObjectKind::Text, bounds);
        text.matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        let scaled = preview_bounds(&text, (0.0, 0.0), Some(0.5));
        assert!((scaled.right - 0.3).abs() < 1e-9);
        assert!((scaled.bottom - 0.25).abs() < 1e-9);
        let shifted = preview_bounds(&text, (f64::NAN, 0.05), None);
        assert!((shifted.left - 0.2).abs() < 1e-9);
        assert!((shifted.top - 0.25).abs() < 1e-9);
        assert_eq!(
            kind_label(PageObjectKind::Image, false),
            "Imagen",
            "Spanish labels stay stable"
        );
        assert!(
            property_lines(&text, None, true)
                .iter()
                .any(|(k, v)| k == "Content" && v == "Hello")
        );
        let scaled = scale_factor(&text, (0.3, 0.3));
        assert!((scaled - 0.5).abs() < 1e-9);
    }
}
