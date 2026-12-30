//! Native "Edit PDF" workspace bar for content insertion and object editing.
use crate::{
    chrome::{fill, label},
    design::{Palette, metrics},
    wide,
    win::*,
};
use rspdf::engine::AnnotationColor;
use std::{
    ptr::{null, null_mut},
    sync::OnceLock,
};

const BUTTON_HEIGHT_DIP: i32 = 30;
const MARGIN_DIP: i32 = 8;
const GAP_DIP: i32 = 2;
const GROUP_GAP_DIP: i32 = 12;
const OVERFLOW_WIDTH_DIP: i32 = 34;

/// Commands in display order; `group` starts a new visual group.
/// Only implemented content-editing tools are listed.
pub const ITEMS: &[(usize, i32, bool)] = &[
    (85, 34, false),  // Select / cancel tool
    (86, 34, true),   // Insert text
    (87, 34, false),  // Insert image
    (209, 100, true), // PDF font
    (208, 56, false), // Text size
    (93, 28, true),   // Black
    (94, 28, false),  // Blue
    (95, 28, false),  // Red
    (96, 28, false),  // Green
    (64, 34, true),   // Undo
    (65, 34, false),  // Redo
    (204, 34, true),  // Edit object text
    (206, 34, false), // Edit object position
    (207, 34, false), // Edit image size
    (205, 34, false), // Delete object
];

const LABELS: [[&str; 15]; 2] = [
    [
        "Seleccionar",
        "Insertar texto",
        "Insertar imagen",
        "Fuente PDF",
        "Tamaño de texto",
        "Negro",
        "Azul",
        "Rojo",
        "Verde",
        "Deshacer",
        "Rehacer",
        "Editar texto del objeto",
        "Posición y rotación",
        "Editar tamaño de imagen",
        "Eliminar objeto",
    ],
    [
        "Select",
        "Insert text",
        "Insert image",
        "PDF font",
        "Text size",
        "Black",
        "Blue",
        "Red",
        "Green",
        "Undo",
        "Redo",
        "Edit object text",
        "Position and rotation",
        "Edit image size",
        "Delete object",
    ],
];

#[derive(Clone)]
pub struct States {
    pub open: bool,
    pub edit: bool,
    pub active_text: bool,
    pub active_image: bool,
    pub text_size: f32,
    pub font: String,
    pub current_color: Option<AnnotationColor>,
    pub style_edits: Option<u8>,
    pub text_color: AnnotationColor,
    pub can_undo: bool,
    pub can_redo: bool,
    pub can_edit_text: bool,
    pub can_remove: bool,
    pub can_move: bool,
    pub can_scale: bool,
}

impl Default for States {
    fn default() -> Self {
        Self {
            open: false,
            edit: false,
            active_text: false,
            active_image: false,
            text_size: 18.0,
            font: "Helvetica".into(),
            current_color: None,
            style_edits: None,
            text_color: AnnotationColor {
                red: 20,
                green: 20,
                blue: 20,
                alpha: 255,
            },
            can_undo: false,
            can_redo: false,
            can_edit_text: false,
            can_remove: false,
            can_move: false,
            can_scale: false,
        }
    }
}

impl States {
    pub fn enabled(&self, command: usize) -> bool {
        match command {
            85 => self.open && self.edit,
            86 | 87 => self.edit,
            90..=92 | 208 => self.edit && self.allows(rspdf::engine::TextStyleEdit::SIZE),
            93..=96 => self.edit && self.allows(rspdf::engine::TextStyleEdit::COLOR),
            209 => self.edit && self.allows(rspdf::engine::TextStyleEdit::FONT),
            64 => self.open && self.can_undo,
            65 => self.open && self.can_redo,
            204 => self.edit && self.can_edit_text,
            205 => self.edit && self.can_remove,
            206 => self.edit && self.can_move,
            207 => self.edit && self.can_scale,
            _ => false,
        }
    }

    pub fn allows(&self, flag: u8) -> bool {
        self.style_edits.is_none_or(|edits| edits & flag != 0)
    }

    pub fn selected(&self, command: usize) -> bool {
        match command {
            85 => !self.active_text && !self.active_image,
            86 => self.active_text,
            87 => self.active_image,
            90 => (self.text_size - 12.0).abs() < 0.5,
            91 => (self.text_size - 18.0).abs() < 0.5,
            92 => (self.text_size - 24.0).abs() < 0.5,
            93 => self.text_color == TEXT_BLACK,
            94 => self.text_color == TEXT_BLUE,
            95 => self.text_color == TEXT_RED,
            96 => self.text_color == TEXT_GREEN,
            _ => false,
        }
    }
}

pub const TEXT_BLACK: AnnotationColor = AnnotationColor {
    red: 20,
    green: 20,
    blue: 20,
    alpha: 255,
};
pub const TEXT_BLUE: AnnotationColor = AnnotationColor {
    red: 0,
    green: 90,
    blue: 200,
    alpha: 255,
};
pub const TEXT_RED: AnnotationColor = AnnotationColor {
    red: 190,
    green: 40,
    blue: 40,
    alpha: 255,
};
pub const TEXT_GREEN: AnnotationColor = AnnotationColor {
    red: 0,
    green: 130,
    blue: 70,
    alpha: 255,
};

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

pub fn create(window: H, instance: H, english: bool) -> Vec<(H, i32)> {
    ITEMS
        .iter()
        .zip(LABELS[usize::from(english)])
        .map(|(&(command, width, _), text)| {
            // SAFETY: BUTTON is a system class; drawing stays in the parent.
            unsafe {
                let button = CreateWindowExW(
                    0,
                    wide("BUTTON").as_ptr(),
                    wide(text).as_ptr(),
                    0x5001000b,
                    0,
                    0,
                    1,
                    1,
                    window,
                    command as H,
                    instance,
                    null_mut(),
                );
                crate::toolbar::attach_hover(button);
                (button, width)
            }
        })
        .collect()
}

pub fn localize(controls: &[(H, i32)], english: bool) {
    for (&(button, _), label) in controls.iter().zip(LABELS[usize::from(english)]) {
        crate::toolbar::set_caption(button, label);
    }
}

pub fn attach_tooltips(parent: H, instance: H, controls: &[(H, i32)], english: bool) -> H {
    static SPANISH: OnceLock<[Vec<u16>; 15]> = OnceLock::new();
    static ENGLISH: OnceLock<[Vec<u16>; 15]> = OnceLock::new();
    let texts = if english {
        ENGLISH.get_or_init(|| LABELS[1].map(wide))
    } else {
        SPANISH.get_or_init(|| LABELS[0].map(wide))
    };
    // SAFETY: tooltip is owned by the main window; its strings live for the process.
    unsafe {
        InitCommonControlsEx(&[8, 0xff]);
        let tooltip = CreateWindowExW(
            0,
            wide("tooltips_class32").as_ptr(),
            null_mut(),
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

fn item_rects(controls: &[(H, i32)], right_limit: i32, dpi: i32) -> Vec<(H, [i32; 4], bool, bool)> {
    let px = |value: i32| metrics::pixels(value, dpi);
    let top = px(3);
    let bottom = top + px(BUTTON_HEIGHT_DIP);
    let mut left = px(MARGIN_DIP);
    let mut out = Vec::with_capacity(controls.len());
    for (index, &(button, width_dip)) in controls.iter().enumerate() {
        let Some(&(_, _, group)) = ITEMS.get(index) else {
            break;
        };
        if group && index > 0 {
            left += px(GROUP_GAP_DIP - GAP_DIP);
        }
        let right = left + px(width_dip);
        let fits = right <= right_limit;
        out.push((button, [left, top, right, bottom], fits, group));
        left = right + px(GAP_DIP);
    }
    out
}

pub fn preferred_width(controls: &[(H, i32)], dpi: i32) -> i32 {
    item_rects(controls, i32::MAX, dpi)
        .last()
        .map_or(0, |(_, rect, _, _)| {
            rect[2] + metrics::pixels(MARGIN_DIP, dpi)
        })
}

fn compute(controls: &[(H, i32)], width: i32, dpi: i32) -> crate::annotationbar::LayoutParts {
    let px = |value: i32| metrics::pixels(value, dpi);
    let right_limit = width - px(MARGIN_DIP);
    let mut full = item_rects(controls, right_limit, dpi);
    let overflow_needed = full.iter().any(|(_, _, fits, _)| !fits);
    if !overflow_needed {
        let shift = (width - preferred_width(controls, dpi)).max(0) / 2;
        for (_, rect, _, _) in &mut full {
            rect[0] += shift;
            rect[2] += shift;
        }
        return (full, None, Vec::new());
    }
    let reduced = right_limit - px(OVERFLOW_WIDTH_DIP) - px(GAP_DIP);
    let items = item_rects(controls, reduced, dpi);
    let top = px(3);
    let bottom = top + px(BUTTON_HEIGHT_DIP);
    let mut left = (reduced + px(GAP_DIP)).max(px(MARGIN_DIP));
    let mut right = right_limit;
    if right - left < px(OVERFLOW_WIDTH_DIP) {
        left = px(MARGIN_DIP);
        right = (left + px(OVERFLOW_WIDTH_DIP)).min(width.max(left));
    }
    let rect = [left, top, right, bottom];
    let hidden = items
        .iter()
        .enumerate()
        .filter(|(_, (_, _, fits, _))| !fits)
        .filter_map(|(index, _)| ITEMS.get(index).map(|item| item.0))
        .collect();
    (items, Some(rect), hidden)
}

pub fn layout(controls: &[(H, i32)], overflow: H, width: i32, top: i32, dpi: i32, visible: bool) {
    let (items, overflow_rect, _) = compute(controls, width, dpi);
    for (button, rect, fits, _) in items {
        if button == 0 {
            continue;
        }
        // SAFETY: owned child handles; caller holds no Reader borrow.
        unsafe {
            if visible && fits {
                MoveWindow(
                    button,
                    rect[0],
                    top + rect[1],
                    rect[2] - rect[0],
                    rect[3] - rect[1],
                    1,
                );
                ShowWindow(button, 5);
            } else {
                ShowWindow(button, 0);
            }
        }
    }
    crate::overflow::place(
        overflow,
        overflow_rect.map(|[x0, y0, x1, y1]| [x0, top + y0, x1, top + y1]),
        visible,
    );
}

pub fn separators(dc: H, controls: &[(H, i32)], width: i32, top: i32, dpi: i32, color: u32) {
    let gap = metrics::pixels(GROUP_GAP_DIP, dpi);
    let (items, _, _) = compute(controls, width, dpi);
    for (_, [left, item_top, _, item_bottom], visible, group) in items {
        if visible && group {
            fill(
                dc,
                [
                    left - gap / 2 - 1,
                    top + item_top + gap / 2,
                    left - gap / 2,
                    top + item_bottom - gap / 2,
                ],
                color,
            );
        }
    }
}

pub fn refresh(parent: H, controls: &[(H, i32)], overflow: H, states: States) {
    for (index, &(button, _)) in controls.iter().enumerate() {
        if button == 0 {
            continue;
        }
        let command = ITEMS.get(index).map_or(0, |item| item.0);
        let enable = states.enabled(command);
        // SAFETY: enable and repaint only owned controls outside Reader borrow.
        unsafe {
            if (IsWindowEnabled(button) != 0) != enable {
                if !enable && GetFocus() == button {
                    SetFocus(parent);
                }
                EnableWindow(button, i32::from(enable));
            }
            InvalidateRect(button, null(), 0);
        }
    }
    if overflow != 0 {
        // SAFETY: overflow is an owned child of the live parent.
        unsafe {
            let enable = states.open && states.edit;
            if (IsWindowEnabled(overflow) != 0) != enable {
                EnableWindow(overflow, i32::from(enable));
            }
            InvalidateRect(overflow, null(), 0);
        }
    }
}

pub fn hidden_commands(controls: &[(H, i32)], width: i32, dpi: i32) -> Vec<usize> {
    compute(controls, width, dpi).2
}

pub fn overflow_entries(
    hidden: &[usize],
    states: States,
    english: bool,
) -> Vec<(usize, &'static str, bool, bool)> {
    hidden
        .iter()
        .filter_map(|&command| {
            let index = ITEMS.iter().position(|&(c, _, _)| c == command)?;
            Some((
                command,
                LABELS[usize::from(english)][index],
                states.enabled(command),
                states.selected(command),
            ))
        })
        .collect()
}

fn swatch(command: usize) -> u32 {
    let color = match command {
        94 => TEXT_BLUE,
        95 => TEXT_RED,
        96 => TEXT_GREEN,
        _ => TEXT_BLACK,
    };
    u32::from(color.red) | (u32::from(color.green) << 8) | (u32::from(color.blue) << 16)
}

pub fn draw(item: &DrawItem, dpi: i32, colors: Palette, states: States) -> bool {
    if item.kind != 4 {
        return false;
    }
    if item.control as usize == crate::overflow::EDIT_COMMAND {
        let enabled = states.open && states.edit;
        return crate::overflow::draw(item, dpi, colors, enabled);
    }
    let Some(index) = ITEMS
        .iter()
        .position(|&(command, _, _)| command == item.control as usize)
    else {
        return false;
    };
    let (command, _, _) = ITEMS[index];
    let enabled = states.enabled(command);
    let selected = states.selected(command);
    let pressed = item.state & 1 != 0;
    let hover = crate::toolbar::is_hot(item.window);
    let background = if selected || pressed {
        colors.selection
    } else if hover && enabled {
        colors.surface
    } else {
        colors.panel
    };
    let foreground = if !enabled {
        colors.secondary_text
    } else if selected || pressed {
        colors.selection_text
    } else {
        colors.text
    };
    let rect = item.rect;
    fill(item.dc, rect, background);
    if selected && !matches!(command, 93..=96) {
        fill(
            item.dc,
            [rect[0], rect[3] - 2, rect[2], rect[3]],
            colors.accent,
        );
    } else if hover && enabled {
        fill(
            item.dc,
            [rect[0], rect[3] - 1, rect[2], rect[3]],
            colors.border,
        );
    }
    let px = |value: i32| metrics::pixels(value, dpi);
    let size = px(20);
    let x = (rect[0] + rect[2] - size) / 2;
    let y = (rect[1] + rect[3] - size) / 2;
    match command {
        93..=96 => {
            let color = if enabled { swatch(command) } else { background };
            let layers = if selected {
                [
                    (100, colors.selection_marker),
                    (83, background),
                    (63, color),
                ]
            } else {
                [(89, colors.secondary_text), (78, color), (0, color)]
            };
            crate::chrome::discs(item.dc, [x, y, size], background, layers);
        }
        209 => label(item.dc, rect, &states.font, foreground, 0x8025),
        208 => {
            let mut text_rect = rect;
            if let Some(color) = states.current_color {
                let dot = px(9);
                let x = rect[0] + px(5);
                let y = (rect[1] + rect[3] - dot) / 2;
                let rgb = u32::from(color.red)
                    | u32::from(color.green) << 8
                    | u32::from(color.blue) << 16;
                crate::chrome::discs(
                    item.dc,
                    [x, y, dot],
                    background,
                    [(100, colors.secondary_text), (75, rgb), (0, rgb)],
                );
                text_rect[0] += px(13);
            }
            let size = if states.text_size > 0.0 {
                format!("{} pt", states.text_size)
            } else {
                "—".into()
            };
            label(item.dc, text_rect, &size, foreground, 0x8025);
        }
        _ => icon(item.dc, command, x, y, dpi, [foreground, background]),
    }
    if item.state & 0x10 != 0 && item.state & 0x200 == 0 {
        let focus = [rect[0] + 2, rect[1] + 2, rect[2] - 2, rect[3] - 2];
        // SAFETY: RECT and DC are valid during WM_DRAWITEM.
        unsafe {
            DrawFocusRect(item.dc, &focus);
        }
    }
    true
}

fn icon(dc: H, command: usize, x: i32, y: i32, dpi: i32, [color, background]: [u32; 2]) {
    match command {
        85 | 64 | 65 => {
            crate::annotationbar::icon(dc, command, x, y, dpi, [color, background]);
            return;
        }
        _ => {}
    }
    let strokes: &[&[[i32; 2]]] = match command {
        86 => &[
            &[[3, 2], [3, 13]],
            &[[3, 2], [11, 2]],
            &[[7, 7], [15, 7]],
            &[[11, 7], [11, 15]],
        ],
        87 => &[
            &[[2, 3], [14, 3], [14, 13], [2, 13], [2, 3]],
            &[[3, 11], [7, 7], [10, 10], [12, 8], [14, 10]],
        ],
        204 => &[
            &[[2, 3], [9, 3]],
            &[[6, 3], [6, 13]],
            &[[8, 13], [9, 10], [13, 6], [15, 8], [11, 12], [8, 13]],
        ],
        205 => &[
            &[[3, 5], [13, 5]],
            &[[6, 3], [10, 3]],
            &[[4, 5], [5, 14], [11, 14], [12, 5]],
            &[[7, 7], [7, 12]],
            &[[9, 7], [9, 12]],
        ],
        206 => &[
            &[[8, 2], [8, 14]],
            &[[2, 8], [14, 8]],
            &[[6, 4], [8, 2], [10, 4]],
            &[[6, 12], [8, 14], [10, 12]],
            &[[4, 6], [2, 8], [4, 10]],
            &[[12, 6], [14, 8], [12, 10]],
        ],
        207 => &[
            &[[3, 3], [8, 3], [8, 8], [3, 8], [3, 3]],
            &[[3, 10], [3, 14], [14, 14], [14, 3], [10, 3]],
            &[[9, 9], [14, 14]],
            &[[10, 14], [14, 14], [14, 10]],
        ],
        _ => &[],
    };
    crate::chrome::outline_icon(
        dc,
        [x, y, metrics::pixels(20, dpi)],
        command + 500,
        [color, background],
        strokes,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_tools_enable_with_edit_capability() {
        let mut states = States {
            open: true,
            ..States::default()
        };
        assert!(!states.enabled(86) && !states.enabled(90) && !states.enabled(85));
        states.edit = true;
        assert!(states.enabled(86) && states.enabled(87) && states.enabled(90));
        assert!(states.enabled(85) && !states.enabled(64));
        states.can_undo = true;
        assert!(states.enabled(64));
    }

    #[test]
    fn edit_tools_show_current_size_color_and_tool() {
        let states = States {
            active_text: true,
            text_size: 24.0,
            text_color: TEXT_RED,
            ..States::default()
        };
        assert!(!states.selected(85) && states.selected(86) && states.selected(92));
        assert!(states.selected(95) && !states.selected(94));
    }

    #[test]
    fn object_tools_follow_selection_and_document_capabilities() {
        let mut states = States {
            open: true,
            edit: true,
            ..States::default()
        };
        assert!((204..=207).all(|command| !states.enabled(command)));

        states.can_edit_text = true;
        states.can_remove = true;
        states.can_move = true;
        assert!((204..=206).all(|command| states.enabled(command)));
        assert!(!states.enabled(207));

        states.can_edit_text = false;
        states.can_scale = true;
        assert!(!states.enabled(204) && states.enabled(207));
        states.edit = false;
        assert!((204..=207).all(|command| !states.enabled(command)));
    }
}
