//! Compact overlay search bar with native EDIT, BUTTON and STATIC controls.
use crate::{
    chrome::{fill, label_role},
    design::{Palette, TextRole, metrics},
    wide,
    win::*,
};
use std::{cell::Cell, ptr::null_mut};

thread_local! {
    static QUIET_EDIT: Cell<bool> = const { Cell::new(false) };
}

/// True while the application itself rewrites the search box.
pub fn edit_notifications_suppressed() -> bool {
    QUIET_EDIT.get()
}

pub const EDIT_ID: usize = 420;
pub const PREV_ID: usize = 421;
pub const NEXT_ID: usize = 422;
pub const CASE_ID: usize = 423;
pub const WORD_ID: usize = 424;
pub const CLOSE_ID: usize = 425;
pub const STATUS_ID: usize = 426;

pub const CMD_FIND: usize = 40;
pub const CMD_COPY: usize = 46;
pub const CMD_EXPORT_PAGE: usize = 47;
pub const CMD_EXPORT_DOC: usize = 48;
pub const CMD_SELECT_ALL: usize = 49;
pub const CMD_CANCEL_EXPORT: usize = 50;

#[derive(Clone, Copy, Default)]
pub struct Controls {
    pub edit: H,
    pub prev: H,
    pub next: H,
    pub case: H,
    pub word: H,
    pub close: H,
    pub status: H,
}

fn child(parent: H, instance: H, class: &str, text: &str, style: u32, id: usize) -> H {
    // SAFETY: class and text are NUL-terminated and Windows copies the label.
    unsafe {
        CreateWindowExW(
            0,
            wide(class).as_ptr(),
            wide(text).as_ptr(),
            style,
            0,
            0,
            1,
            1,
            parent,
            id as H,
            instance,
            null_mut(),
        )
    }
}

fn labels(english: bool) -> [&'static str; 5] {
    if english {
        [
            "Previous match",
            "Next match",
            "Match case",
            "Whole word",
            "Close search",
        ]
    } else {
        [
            "Coincidencia anterior",
            "Coincidencia siguiente",
            "Coincidir mayúsculas y minúsculas",
            "Palabra completa",
            "Cerrar búsqueda",
        ]
    }
}

fn set_cue(edit: H, english: bool) {
    if edit != 0 {
        let cue = if english {
            "Find in document"
        } else {
            "Buscar en el documento"
        };
        let text = wide(cue);
        // SAFETY: the UI thread owns the edit. It copies the cue during the call.
        unsafe { SendMessageW(edit, 0x1501, 1, text.as_ptr() as H) };
    }
}

pub fn localize(controls: &Controls, english: bool) {
    for (button, label) in [
        controls.prev,
        controls.next,
        controls.case,
        controls.word,
        controls.close,
    ]
    .into_iter()
    .zip(labels(english))
    {
        crate::toolbar::set_caption(button, label);
    }
    set_cue(controls.edit, english);
}

pub fn create(parent: H, instance: H, english: bool) -> Controls {
    let edit = child(
        parent,
        instance,
        "EDIT",
        "",
        0x4001_0080, // WS_CHILD | WS_TABSTOP | ES_AUTOHSCROLL
        EDIT_ID,
    );
    let labels = labels(english);
    let button = |label: &str, id: usize| {
        child(
            parent,
            instance,
            "BUTTON",
            label,
            0x4001_000B, // WS_CHILD | WS_TABSTOP | BS_OWNERDRAW
            id,
        )
    };
    let prev = button(labels[0], PREV_ID);
    let next = button(labels[1], NEXT_ID);
    let case = button(labels[2], CASE_ID);
    let word = button(labels[3], WORD_ID);
    let close = button(labels[4], CLOSE_ID);
    let status = child(
        parent,
        instance,
        "STATIC",
        "",
        0x4000_0200, // WS_CHILD | SS_CENTERIMAGE
        STATUS_ID,
    );
    let controls = Controls {
        edit,
        prev,
        next,
        case,
        word,
        close,
        status,
    };
    for handle in [prev, next, case, word, close] {
        crate::toolbar::attach_hover(handle);
    }
    set_cue(edit, english);
    if edit != 0 {
        // SAFETY: the UI thread owns the edit and EM_LIMITTEXT takes no pointer.
        unsafe { SendMessageW(edit, 0x00C5, 256, 0) };
    }
    controls
}

struct BarGeometry {
    outer: [i32; 4],
    // Edit, status, previous, next, case, whole word, close.
    controls: [[i32; 4]; 7],
}

fn geometry(canvas: [i32; 4], dpi: i32) -> BarGeometry {
    let px = |value| metrics::pixels(value, dpi);
    let gap = px(metrics::GRID);
    let pad = px(metrics::SEARCH_PADDING);
    let control = px(metrics::CONTROL_HEIGHT_COMPACT);
    let width = (canvas[2] - canvas[0] - 2 * gap).clamp(0, px(metrics::SEARCH_MAX_WIDTH));
    let wrap = width < px(metrics::SEARCH_WRAP_WIDTH);
    let height = 2 * pad + control + if wrap { gap + control } else { 0 };
    let right = canvas[2] - gap;
    let top = canvas[1] + gap;
    let left = right - width;
    let mut controls = [[0; 4]; 7];
    let mut row = |y, items: &[(usize, i32)]| {
        let mut x = left + pad;
        for &(id, width) in items {
            let end = (x + width.max(0)).min(right - pad).max(x);
            controls[id] = [x, y, end, y + control];
            x = (end + gap).min(right - pad).max(left + pad);
        }
    };
    let usable = (width - 2 * pad).max(0);
    let word = px(54);
    let navigation = [control, control, control, word];
    let used = navigation.iter().sum::<i32>();
    if wrap {
        row(top + pad, &[(0, usable - control - gap), (6, control)]);
        let available = (usable - 4 * gap).max(0);
        let status = (available - used).max(0);
        row(
            top + pad + control + gap,
            &[
                (1, status),
                (2, control),
                (3, control),
                (4, control),
                (5, word),
            ],
        );
    } else {
        let content = usable - used - control - 6 * gap;
        let status = (content / 2).min(px(metrics::SEARCH_STATUS_MAX_WIDTH));
        row(
            top + pad,
            &[
                (0, content - status),
                (1, status),
                (2, control),
                (3, control),
                (4, control),
                (5, word),
                (6, control),
            ],
        );
    }
    BarGeometry {
        outer: [left, top, right, top + height],
        controls,
    }
}

/// Overlay bar rectangle at the top-right of the canvas.
pub fn rect(canvas: [i32; 4], dpi: i32) -> [i32; 4] {
    geometry(canvas, dpi).outer
}

pub fn layout(controls: &Controls, canvas: [i32; 4], dpi: i32, visible: bool) -> [i32; 4] {
    let bar = geometry(canvas, dpi);
    for (handle, [left, top, right, bottom]) in [
        controls.edit,
        controls.status,
        controls.prev,
        controls.next,
        controls.case,
        controls.word,
        controls.close,
    ]
    .into_iter()
    .zip(bar.controls)
    {
        if handle == 0 {
            continue;
        }
        let show = visible && left < right;
        // SAFETY: handles are owned children of the live main window.
        unsafe {
            if show {
                MoveWindow(handle, left, top, right - left, bottom - top, 1);
            }
            ShowWindow(handle, if show { 5 } else { 0 });
        }
    }
    bar.outer
}

pub fn set_status(controls: &Controls, text: &str) {
    if controls.status != 0 {
        // SAFETY: status is a live owned control; Windows copies the text.
        unsafe {
            SetWindowTextW(controls.status, wide(text).as_ptr());
        }
    }
}

pub fn edit_text(controls: &Controls) -> String {
    if controls.edit == 0 {
        return String::new();
    }
    let mut buffer = vec![0u16; 512];
    // SAFETY: buffer is writable for its full capacity and edited controls are live.
    let length = unsafe { GetWindowTextW(controls.edit, buffer.as_mut_ptr(), buffer.len() as i32) };
    if length <= 0 {
        return String::new();
    }
    let length = (length as usize).min(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

pub fn set_edit_text(controls: &Controls, text: &str) {
    if controls.edit != 0 {
        QUIET_EDIT.set(true);
        // SAFETY: edit is a live owned control; Windows copies the text.
        unsafe {
            SetWindowTextW(controls.edit, wide(text).as_ptr());
        }
        QUIET_EDIT.set(false);
    }
}

pub fn focus(controls: &Controls) {
    if controls.edit != 0 {
        // SAFETY: focus only moves to an owned child of this thread's window.
        unsafe {
            SetFocus(controls.edit);
        }
    }
}

pub fn refresh_buttons(controls: &Controls) {
    for handle in [
        controls.prev,
        controls.next,
        controls.case,
        controls.word,
        controls.close,
    ] {
        if handle != 0 {
            // SAFETY: invalidates an owned child control only.
            unsafe {
                InvalidateRect(handle, std::ptr::null(), 0);
            }
        }
    }
}

pub fn paint(dc: H, rect: [i32; 4], colors: Palette) {
    fill(dc, rect, colors.panel);
    // Thin border around the overlay.
    fill(dc, [rect[0], rect[1], rect[2], rect[1] + 1], colors.border);
    fill(dc, [rect[0], rect[3] - 1, rect[2], rect[3]], colors.border);
    fill(dc, [rect[0], rect[1], rect[0] + 1, rect[3]], colors.border);
    fill(dc, [rect[2] - 1, rect[1], rect[2], rect[3]], colors.border);
}

pub fn draw(
    item: &DrawItem,
    english: bool,
    dpi: i32,
    colors: Palette,
    match_case: bool,
    whole_word: bool,
) -> bool {
    if item.kind != 4 {
        return false;
    }
    let control = item.control as usize;
    let (text, selected) = match control {
        PREV_ID => ("↑", false),
        NEXT_ID => ("↓", false),
        CASE_ID => ("Aa", match_case),
        WORD_ID => (if english { "Word" } else { "Pal." }, whole_word),
        CLOSE_ID => ("×", false),
        _ => return false,
    };
    let pressed = item.state & 1 != 0;
    let disabled = item.state & 4 != 0;
    let hot = crate::toolbar::is_hot(item.window);
    let (background, foreground) = if disabled {
        (colors.surface, colors.secondary_text)
    } else if pressed || selected {
        (colors.selection, colors.selection_text)
    } else if hot {
        (colors.surface, colors.text)
    } else {
        (colors.panel, colors.text)
    };
    let rect = item.rect;
    fill(item.dc, rect, background);
    if selected {
        fill(
            item.dc,
            [rect[0] + 2, rect[3] - 2, rect[2] - 2, rect[3]],
            colors.accent,
        );
    }
    label_role(
        item.dc,
        rect,
        text,
        foreground,
        0x25,
        TextRole::Caption,
        dpi,
    );
    if item.state & 8 != 0 {
        // SAFETY: draws focus only within the item's live DC.
        unsafe {
            DrawFocusRect(item.dc, &rect);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_bar_scales_with_dpi_and_stays_in_canvas() {
        for dpi in [96, 120, 144, 168, 192] {
            let scale = dpi as f64 / 96.0;
            let canvas = [
                (160.0 * scale) as i32,
                (84.0 * scale) as i32,
                (1008.0 * scale) as i32,
                (761.0 * scale) as i32,
            ];
            let bar = rect(canvas, dpi);
            let gap = metrics::pixels(metrics::GRID, dpi);
            assert_eq!(
                bar[3] - bar[1],
                2 * metrics::pixels(metrics::SEARCH_PADDING, dpi)
                    + metrics::pixels(metrics::CONTROL_HEIGHT_COMPACT, dpi)
            );
            assert_eq!(bar[2], canvas[2] - gap);
            assert_eq!(bar[1], canvas[1] + gap);
            assert!(bar[0] >= canvas[0] + gap);
            assert!(bar[2] - bar[0] <= metrics::pixels(680, dpi));
        }
        let narrow = geometry([0, 0, 340, 300], 96);
        assert_eq!(narrow.outer, [4, 4, 336, 76]);
        assert!(narrow.controls[6][3] < narrow.controls[2][1]);
    }

    #[test]
    fn search_controls_fit_usable_canvas_at_desktop_geometries() {
        for dpi in [96, 120, 144, 168, 192] {
            for width in [1366, 1920, 2560, 3840, 3440] {
                for canvas_width in [width, metrics::pixels(240, dpi)] {
                    let bar = geometry([64, 120, 64 + canvas_width, 700], dpi);
                    for (i, a) in bar.controls.iter().enumerate() {
                        assert!(a[0] >= bar.outer[0] && a[2] <= bar.outer[2]);
                        assert!(a[1] >= bar.outer[1] && a[3] <= bar.outer[3]);
                        for b in &bar.controls[i + 1..] {
                            assert!(a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1]);
                        }
                    }
                }
            }
        }
    }
}
