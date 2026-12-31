use crate::{
    chrome::{fill, label, label_role},
    design::{Palette, TextRole, metrics},
    wide,
    win::*,
};
use std::{
    ptr::{null, null_mut},
    sync::OnceLock,
};

const LABELS: [[&str; 7]; 2] = [
    [
        "Abrir PDF",
        "Anterior",
        "Siguiente",
        "Alejar",
        "Acercar",
        "Ajustar página",
        "Ajustar ancho",
    ],
    [
        "Open PDF",
        "Previous",
        "Next",
        "Zoom out",
        "Zoom in",
        "Fit page",
        "Fit width",
    ],
];

#[repr(C)]
struct ToolInfo {
    size: u32,
    flags: u32,
    owner: H,
    id: usize,
    rect: [i32; 4],
    instance: H,
    text: *const u16,
    data: H,
    reserved: H,
}

pub fn attach_tooltips(parent: H, instance: H, controls: &[(H, i32)], english: bool) -> H {
    static SPANISH: OnceLock<[Vec<u16>; 7]> = OnceLock::new();
    static ENGLISH: OnceLock<[Vec<u16>; 7]> = OnceLock::new();
    let texts = if english {
        ENGLISH.get_or_init(|| {
            [
                "Open PDF (Ctrl+O)",
                "Previous page (Page Up)",
                "Next page (Page Down)",
                "Zoom out (−)",
                "Zoom in (+)",
                "Fit page (0)",
                "Fit width",
            ]
            .map(wide)
        })
    } else {
        SPANISH.get_or_init(|| {
            [
                "Abrir PDF (Ctrl+O)",
                "Página anterior (Re Pág)",
                "Página siguiente (Av Pág)",
                "Alejar (−)",
                "Acercar (+)",
                "Ajustar página (0)",
                "Ajustar ancho",
            ]
            .map(wide)
        })
    };
    // SAFETY: the tooltip is owned by the main window. Its text lives for the process.
    unsafe {
        InitCommonControlsEx(&[8, 0xff]);
        let tooltip = CreateWindowExW(
            0,
            wide("tooltips_class32").as_ptr(),
            null(),
            0x80000001,
            0,
            0,
            0,
            0,
            parent,
            0,
            instance,
            null_mut(),
        );
        if tooltip == 0 {
            return 0;
        }
        for (&(button, _), text) in controls.iter().zip(texts) {
            if button == 0 {
                continue;
            }
            let info = ToolInfo {
                size: size_of::<ToolInfo>() as u32,
                flags: 0x11,
                owner: parent,
                id: button as usize,
                rect: [0; 4],
                instance: 0,
                text: text.as_ptr(),
                data: 0,
                reserved: 0,
            };
            SendMessageW(tooltip, 0x432, 0, &info as *const ToolInfo as H);
        }
        tooltip
    }
}

pub fn create_buttons(window: H, instance: H, english: bool) -> Vec<(H, i32)> {
    metrics::CONTROL_WIDTHS
        .into_iter()
        .zip(LABELS[usize::from(english)])
        .enumerate()
        .map(|(index, (width, label))| {
            // SAFETY: BUTTON is a system class; only drawing is delegated to the parent.
            unsafe {
                let button = CreateWindowExW(
                    0,
                    wide("BUTTON").as_ptr(),
                    wide(label).as_ptr(),
                    0x5001000b,
                    0,
                    0,
                    1,
                    1,
                    window,
                    (index + 1) as H,
                    instance,
                    null_mut(),
                );
                attach_hover(button);
                (button, width)
            }
        })
        .collect()
}

pub(crate) fn set_caption(button: H, label: &str) {
    if button != 0 {
        // SAFETY: the caller provides a live owned control. Windows copies the label.
        unsafe { SetWindowTextW(button, wide(label).as_ptr()) };
    }
}

pub fn localize(controls: &[(H, i32)], english: bool) {
    for (&(button, _), label) in controls.iter().zip(LABELS[usize::from(english)]) {
        set_caption(button, label);
    }
}

pub fn attach_hover(button: H) {
    if button == 0 {
        return;
    }
    // SAFETY: button is a live Win32 child on this UI thread. Retain its previous procedure.
    unsafe {
        let previous = GetWindowLongPtrW(button, -4);
        if previous != 0
            && SetPropW(button, previous_proc().as_ptr(), previous) != 0
            && SetWindowLongPtrW(button, -4, hover_button as *const () as H) == 0
        {
            RemovePropW(button, previous_proc().as_ptr());
        }
    }
}

pub fn is_hot(window: H) -> bool {
    // SAFETY: reads a property previously set on this owned control.
    unsafe { GetPropW(window, hover_property().as_ptr()) != 0 }
}

fn native_face_property() -> &'static [u16] {
    static KEY: OnceLock<Vec<u16>> = OnceLock::new();
    KEY.get_or_init(|| wide("RSPDF.NativeButtonFace"))
}

pub fn attach_radio(window: H) {
    attach_native_face(window, 1);
}

pub fn attach_checkbox(window: H) {
    attach_native_face(window, 2);
}

fn attach_native_face(window: H, face: H) {
    attach_hover(window);
    // SAFETY: the caller supplies a native button on this UI thread.
    unsafe {
        if window != 0 && GetPropW(window, previous_proc().as_ptr()) != 0 {
            SetPropW(window, native_face_property().as_ptr(), face);
        }
    }
}

pub fn clip_native_button_face(dc: H, window: H) {
    // SAFETY: WM_CTLCOLOR supplies the DC about to be used by the native button.
    unsafe {
        if window != 0 && GetPropW(window, native_face_property().as_ptr()) != 0 {
            IntersectClipRect(dc, 0, 0, 0, 0);
        }
    }
}

fn paint_native_face(window: H, dc: H, checkbox: bool) {
    let colors = crate::PALETTE.get();
    let dpi = dpi_of(window);
    let px = |value| metrics::pixels(value, dpi);
    let mut rect = [0; 4];
    let mut title = [0u16; 96];
    // SAFETY: a live button supplies its state and writes to the local buffers.
    let (checked, enabled, pressed, focused, length) = unsafe {
        GetClientRect(window, &mut rect);
        (
            SendMessageW(window, 0x00F0, 0, 0) == 1,
            IsWindowEnabled(window) != 0,
            SendMessageW(window, 0x00F2, 0, 0) & 4 != 0,
            GetFocus() == window,
            GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32).max(0) as usize,
        )
    };
    if checkbox {
        let size = px(19);
        let x = px(2);
        let y = (rect[3] - size) / 2;
        let box_rect = [x, y, x + size, y + size];
        let hot = enabled && (pressed || is_hot(window));
        fill(dc, rect, colors.surface);
        let border = if enabled && (focused || hot) {
            colors.selection_marker
        } else {
            colors.border
        };
        let inside = if checked && enabled {
            colors.accent
        } else if checked || hot {
            colors.selection
        } else {
            colors.panel
        };
        let inset = px(1).max(1);
        crate::chrome::rounded(dc, box_rect, border, px(8));
        crate::chrome::rounded(
            dc,
            [x + inset, y + inset, x + size - inset, y + size - inset],
            inside,
            px(6),
        );
        if checked {
            let icon = px(14);
            let pad = (size - icon) / 2;
            crate::chrome::outline_icon(
                dc,
                [x + pad, y + pad, icon],
                usize::MAX,
                [
                    if enabled {
                        colors.accent_text
                    } else {
                        colors.secondary_text
                    },
                    inside,
                ],
                &[&[[3, 8], [7, 12], [14, 5]]],
            );
        }
        label(
            dc,
            [x + size + px(8), 0, rect[2] - px(3), rect[3]],
            &String::from_utf16_lossy(&title[..length]),
            if enabled {
                colors.text
            } else {
                colors.secondary_text
            },
            0x8824,
        );
        if focused && enabled {
            let focus = [0, 0, rect[2], rect[3]];
            // SAFETY: focus rectangle and paint DC are valid during this call.
            unsafe {
                DrawFocusRect(dc, &focus);
            }
        }
        return;
    }
    let background = if checked || pressed {
        colors.selection
    } else if enabled && is_hot(window) {
        colors.surface
    } else {
        colors.panel
    };
    let marker = if checked && enabled {
        colors.selection_marker
    } else {
        colors.secondary_text
    };
    fill(dc, rect, colors.surface);
    crate::chrome::rounded(
        dc,
        rect,
        if focused && enabled {
            colors.selection_marker
        } else {
            colors.border
        },
        px(18),
    );
    let inset = px(1).max(1);
    crate::chrome::rounded(
        dc,
        [inset, inset, rect[2] - inset, rect[3] - inset],
        background,
        px(16),
    );
    let size = px(16);
    crate::chrome::discs(
        dc,
        [px(10), (rect[3] - size) / 2, size],
        background,
        [
            (100, marker),
            (78, background),
            (if checked { 47 } else { 0 }, marker),
        ],
    );
    label(
        dc,
        [px(35), 0, rect[2] - px(8), rect[3]],
        &String::from_utf16_lossy(&title[..length]),
        if !enabled {
            colors.secondary_text
        } else if checked || pressed {
            colors.selection_text
        } else {
            colors.text
        },
        0x8824,
    );
}

fn previous_proc() -> &'static [u16] {
    static KEY: OnceLock<Vec<u16>> = OnceLock::new();
    KEY.get_or_init(|| wide("RSPDF.PreviousButtonProc"))
}

fn hover_property() -> &'static [u16] {
    static KEY: OnceLock<Vec<u16>> = OnceLock::new();
    KEY.get_or_init(|| wide("RSPDF.ButtonHot"))
}

unsafe extern "system" fn hover_button(window: H, msg: u32, w: usize, l: H) -> H {
    // SAFETY: the previous procedure is the per-control token from Win32.
    unsafe {
        let previous = GetPropW(window, previous_proc().as_ptr());
        let face = GetPropW(window, native_face_property().as_ptr());
        match msg {
            0x0F if face != 0 => {
                let mut paint = [0; 9];
                let dc = BeginPaint(window, &mut paint);
                if dc != 0 {
                    paint_native_face(window, dc, face == 2);
                    EndPaint(window, &paint);
                }
                return 0;
            }
            0x14 if face != 0 => return 1,
            0x318 if face != 0 => {
                paint_native_face(window, w as H, face == 2);
                return 0;
            }
            0x200 if GetPropW(window, hover_property().as_ptr()) == 0 => {
                let mut track = MouseTrack {
                    size: size_of::<MouseTrack>() as u32,
                    flags: 2,
                    window,
                    hover_time: 0,
                };
                if TrackMouseEvent(&mut track) != 0 {
                    SetPropW(window, hover_property().as_ptr(), 1);
                    InvalidateRect(window, null(), 0);
                }
            }
            0x2a3 => {
                RemovePropW(window, hover_property().as_ptr());
                InvalidateRect(window, null(), 0);
            }
            _ => {}
        }
        let result = if previous == 0 {
            DefWindowProcW(window, msg, w, l)
        } else {
            CallWindowProcW(previous, window, msg, w, l)
        };
        if face != 0 && matches!(msg, 0x07 | 0x08 | 0x0A | 0x0C | 0xF1 | 0xF3 | 0xF5) {
            InvalidateRect(window, null(), 0);
        }
        // Keep the forwarding token available during synchronous reentry.
        if msg == 0x82 {
            RemovePropW(window, hover_property().as_ptr());
            RemovePropW(window, previous_proc().as_ptr());
            RemovePropW(window, native_face_property().as_ptr());
        }
        result
    }
}
fn positions(
    controls: &[(H, i32)],
    width: i32,
    dpi: i32,
) -> impl Iterator<Item = (H, [i32; 4], bool, bool)> + '_ {
    let px = move |value| metrics::pixels(value, dpi);
    let mut x = px(metrics::TOOLBAR_INSET);
    controls.iter().enumerate().map(move |(i, &(button, w))| {
        let group = matches!(i, 1 | 3 | 5);
        if group {
            x += px(metrics::CONTROL_GAP);
        }
        let w = if i == 0 && width < px(356) { 32 } else { w };
        let rect = [
            x,
            px(metrics::CONTROL_INSET),
            x + px(w),
            px(metrics::CONTROL_INSET + metrics::CONTROL_HEIGHT),
        ];
        x = rect[2] + px(metrics::CONTROL_GAP);
        (button, rect, rect[2] + px(metrics::GRID) <= width, group)
    })
}

pub fn end(controls: &[(H, i32)], width: i32, dpi: i32) -> i32 {
    positions(controls, width, dpi)
        .filter_map(|(_, rect, visible, _)| visible.then_some(rect[2]))
        .last()
        .unwrap_or(0)
}

pub fn layout(parent: H, controls: &[(H, i32)], width: i32, dpi: i32) {
    let fallback = positions(controls, width, dpi)
        .find_map(|(button, _, visible, _)| {
            if visible && button != 0 {
                Some(button)
            } else {
                None
            }
        })
        .unwrap_or(parent);
    for (button, [left, top, right, bottom], visible, _) in positions(controls, width, dpi) {
        if button == 0 {
            continue;
        }
        // SAFETY: these are owned child handles; caller holds no Reader borrow.
        unsafe {
            if visible {
                MoveWindow(button, left, top, right - left, bottom - top, 1);
                ShowWindow(button, 5);
            } else {
                if GetFocus() == button {
                    SetFocus(fallback);
                }
                ShowWindow(button, 0);
            }
        }
    }
}

pub fn separators(dc: H, controls: &[(H, i32)], width: i32, dpi: i32, color: u32) {
    let gap = metrics::pixels(metrics::CONTROL_GAP, dpi);
    for (_, [left, top, _, bottom], visible, group) in positions(controls, width, dpi) {
        if visible && group {
            fill(
                dc,
                [left - gap, top + gap, left - gap + 1, bottom - gap],
                color,
            );
        }
    }
}

pub fn enabled(page: Option<(u32, u32)>) -> [bool; 7] {
    let previous = page.is_some_and(|(index, count)| index > 0 && index < count);
    let next = page.is_some_and(|(index, count)| index.saturating_add(1) < count);
    [
        true,
        previous,
        next,
        page.is_some(),
        page.is_some(),
        page.is_some(),
        page.is_some(),
    ]
}

pub fn focus_open(parent: H, controls: &[(H, i32)]) {
    // SAFETY: handles belong to this window. Retain a focus target even at minimal width.
    unsafe {
        let button = controls.first().map_or(0, |entry| entry.0);
        SetFocus(if button != 0 && IsWindowVisible(button) != 0 {
            button
        } else {
            parent
        });
    }
}

pub fn refresh(parent: H, controls: &[(H, i32)], page: Option<(u32, u32)>) {
    for (&(button, _), enable) in controls.iter().zip(enabled(page)) {
        if button == 0 {
            continue;
        }
        // SAFETY: enable and repaint only owned controls, outside the Reader borrow.
        unsafe {
            if (IsWindowEnabled(button) != 0) != enable {
                if !enable && GetFocus() == button {
                    focus_open(parent, controls);
                }
                EnableWindow(button, i32::from(enable));
            }
            InvalidateRect(button, null(), 0);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Face {
    Normal,
    Hover,
    Pressed,
    Disabled,
}

fn face(state: u32, hover: bool) -> Face {
    if state & 4 != 0 {
        Face::Disabled
    } else if state & 1 != 0 {
        Face::Pressed
    } else if hover {
        Face::Hover
    } else {
        Face::Normal
    }
}

pub fn draw(item: &DrawItem, english: bool, dpi: i32, colors: Palette) -> bool {
    if item.kind != 4 || !(1..=7).contains(&item.control) {
        return false;
    }
    let (background, foreground, _) = button_colors(item, colors, false);
    let rect = item.rect;
    fill(item.dc, rect, background);
    let px = move |value| metrics::pixels(value, dpi);
    let index = item.control as usize - 1;
    let icon_size = px(metrics::CONTROL_ICON);
    let with_label = index == 0 && rect[2] - rect[0] >= px(88);
    icon(
        item.dc,
        index,
        if with_label {
            rect[0] + px(8)
        } else {
            (rect[0] + rect[2] - icon_size) / 2
        },
        (rect[1] + rect[3] - icon_size) / 2,
        dpi,
        [foreground, background],
    );
    if with_label {
        label_role(
            item.dc,
            [rect[0] + px(30), rect[1], rect[2] - px(4), rect[3]],
            LABELS[usize::from(english)][index],
            foreground,
            0x24 | 0x8000,
            TextRole::Caption,
            dpi,
        );
    }
    draw_focus(item);
    true
}

fn button_colors(item: &DrawItem, colors: Palette, selected: bool) -> (u32, u32, Face) {
    let hot = is_hot(item.window);
    let mode = face(item.state, hot);
    let (background, foreground) = match mode {
        Face::Disabled => (colors.surface, colors.secondary_text),
        Face::Pressed => (colors.selection, colors.selection_text),
        _ if selected => (colors.selection, colors.selection_text),
        Face::Hover => (colors.panel, colors.text),
        Face::Normal => (colors.surface, colors.text),
    };
    (background, foreground, mode)
}

pub(crate) enum TabPart<'a> {
    Document { name: &'a str, dirty: bool },
    Close,
    More,
}

pub(crate) fn draw_tab_part(item: &DrawItem, part: TabPart<'_>, selected: bool, colors: Palette) {
    let (background, foreground, mode) = button_colors(item, colors, selected);
    let [left, top, right, bottom] = item.rect;
    let dpi = dpi_of(item.window);
    let px = |value| metrics::pixels(value, dpi);
    let background = match (mode, selected) {
        (Face::Hover, _) => colors.surface,
        (Face::Normal, false) => colors.panel,
        _ => background,
    };
    let icon_size = px(metrics::CONTROL_ICON);
    let [icon_x, icon_y] = [
        (left + right - icon_size) / 2,
        (top + bottom - icon_size) / 2,
    ];
    fill(item.dc, item.rect, background);
    if selected {
        fill(
            item.dc,
            [left, bottom - px(2), right, bottom],
            colors.accent,
        );
    }
    match part {
        TabPart::Document { name, dirty } => {
            let logo = crate::win::app_small_icon();
            if logo != 0 {
                // SAFETY: Windows owns the shared application icon.
                unsafe {
                    DrawIconEx(item.dc, left + px(8), icon_y, logo, px(16), px(16), 0, 0, 3);
                }
            }

            let text_right = right - px(if dirty { 14 } else { 4 });
            label_role(
                item.dc,
                [left + px(29), top, text_right, bottom],
                name,
                foreground,
                0x8824,
                TextRole::Caption,
                dpi,
            );
            if dirty {
                fill(
                    item.dc,
                    [
                        right - px(9),
                        (top + bottom - px(4)) / 2,
                        right - px(5),
                        (top + bottom + px(4)) / 2,
                    ],
                    colors.selection_marker,
                );
            }
        }
        TabPart::Close => icon(item.dc, 8, icon_x, icon_y, dpi, [foreground, background]),
        TabPart::More => icon(item.dc, 9, icon_x, icon_y, dpi, [foreground, background]),
    }
    draw_focus(item);
}

fn draw_focus(item: &DrawItem) {
    if item.state & 0x10 != 0 && item.state & 0x200 == 0 {
        let rect = item.rect;
        let focus = [rect[0] + 2, rect[1] + 2, rect[2] - 2, rect[3] - 2];
        // SAFETY: the RECT and DC are valid during WM_DRAWITEM.
        unsafe {
            DrawFocusRect(item.dc, &focus);
        }
    }
}
fn icon(dc: H, index: usize, x: i32, y: i32, dpi: i32, [color, background]: [u32; 2]) {
    let strokes: &[&[[i32; 2]]] = match index {
        0 => &[&[[1, 13], [1, 3], [6, 3], [8, 5], [15, 5], [13, 13], [1, 13]]],
        1 => &[&[[10, 3], [5, 8], [10, 13]]],
        2 => &[&[[6, 3], [11, 8], [6, 13]]],
        3 => &[
            &[
                [5, 2],
                [9, 2],
                [12, 5],
                [12, 9],
                [9, 12],
                [5, 12],
                [2, 9],
                [2, 5],
            ],
            &[[2, 5], [5, 2]],
            &[[11, 11], [15, 15]],
            &[[4, 7], [10, 7]],
        ],
        4 => &[
            &[
                [5, 2],
                [9, 2],
                [12, 5],
                [12, 9],
                [9, 12],
                [5, 12],
                [2, 9],
                [2, 5],
            ],
            &[[2, 5], [5, 2]],
            &[[11, 11], [15, 15]],
            &[[4, 7], [10, 7]],
            &[[7, 4], [7, 10]],
        ],
        5 => &[
            &[[4, 2], [12, 2], [12, 14], [4, 14], [4, 2]],
            &[[6, 6], [10, 6]],
            &[[6, 9], [10, 9]],
        ],
        6 => &[
            &[[1, 4], [1, 12]],
            &[[15, 4], [15, 12]],
            &[[4, 8], [12, 8]],
            &[[6, 6], [4, 8], [6, 10]],
            &[[10, 6], [12, 8], [10, 10]],
        ],
        7 => &[
            &[[3, 1], [9, 1], [13, 5], [13, 15], [3, 15], [3, 1]],
            &[[9, 1], [9, 5], [13, 5]],
            &[[5, 8], [11, 8]],
            &[[5, 11], [10, 11]],
        ],
        8 => &[&[[5, 5], [11, 11]], &[[11, 5], [5, 11]]],
        _ => &[&[[3, 6], [8, 11], [13, 6]]],
    };
    crate::chrome::outline_icon(
        dc,
        [x, y, metrics::pixels(20, dpi)],
        index,
        [color, background],
        strokes,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_and_pressed_take_precedence_over_hover() {
        assert_eq!(face(5, true), Face::Disabled);
        assert_eq!(face(1, true), Face::Pressed);
        assert_eq!(face(0, true), Face::Hover);
        assert_eq!(face(0, false), Face::Normal);
        assert_eq!(
            enabled(None),
            [true, false, false, false, false, false, false]
        );
        assert_eq!(
            enabled(Some((0, 3))),
            [true, false, true, true, true, true, true]
        );
        assert_eq!(
            enabled(Some((2, 3))),
            [true, true, false, true, true, true, true]
        );
    }
    #[test]
    fn toolbar_fits_without_overlap_or_unreachable_gaps() {
        let controls: Vec<_> = metrics::CONTROL_WIDTHS
            .into_iter()
            .map(|width| (1, width))
            .collect();
        for dpi in [96, 120, 144, 192] {
            let rows: Vec<_> = positions(&controls, metrics::pixels(176, dpi), dpi).collect();
            assert!(rows[0].2);
            assert!(!rows[6].2);
            assert!(
                rows.windows(2)
                    .all(|pair| pair[0].1[2] < pair[1].1[0] && (pair[0].2 || !pair[1].2))
            );
            assert!(positions(&controls, metrics::pixels(320, dpi), dpi).all(|row| row.2));
        }
    }
}
