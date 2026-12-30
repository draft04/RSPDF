//! Native contextual annotation bar.
use crate::{
    chrome::fill,
    design::{Palette, metrics},
    wide,
    win::*,
};
use rspdf::engine::{AnnotationColor, AnnotationKind};
use std::{
    ptr::{null, null_mut},
    sync::OnceLock,
};

pub const HEIGHT_DIP: i32 = 36;
const BUTTON_HEIGHT_DIP: i32 = 30;
const MARGIN_DIP: i32 = 8;
const GAP_DIP: i32 = 2;
const GROUP_GAP_DIP: i32 = 12;
const OVERFLOW_WIDTH_DIP: i32 = 34;

/// Commands in display order; `group` starts a new visual group.
pub const ITEMS: &[(usize, i32, bool)] = &[
    (85, 34, false), // Select
    (60, 34, true),  // Highlight
    (61, 34, false), // Underline
    (62, 34, false), // Strikeout
    (63, 34, true),  // Note
    (67, 34, true),  // Rectangle
    (68, 34, false), // Ellipse
    (75, 34, true),  // Line
    (76, 34, false), // Arrow
    (77, 34, false), // Ink
    (81, 32, true),  // Width 1
    (82, 32, false), // Width 3
    (83, 32, false), // Width 6
    (70, 28, false), // Yellow
    (71, 28, false), // Green
    (72, 28, false), // Blue
    (73, 28, false), // Pink
    (74, 28, false), // Orange
    (64, 34, true),  // Undo
    (65, 34, false), // Redo
    (69, 34, true),  // Comments
];

const LABELS: [[&str; 21]; 2] = [
    [
        "Seleccionar",
        "Resaltar",
        "Subrayar",
        "Tachar",
        "Nota",
        "Rectángulo",
        "Elipse",
        "Línea",
        "Flecha",
        "Dibujo libre",
        "Grosor 1 pt",
        "Grosor 3 pt",
        "Grosor 6 pt",
        "Amarillo",
        "Verde",
        "Azul",
        "Rosa",
        "Naranja",
        "Deshacer",
        "Rehacer",
        "Comentarios",
    ],
    [
        "Select",
        "Highlight",
        "Underline",
        "Strikeout",
        "Note",
        "Rectangle",
        "Ellipse",
        "Line",
        "Arrow",
        "Freehand",
        "Width 1 pt",
        "Width 3 pt",
        "Width 6 pt",
        "Yellow",
        "Green",
        "Blue",
        "Pink",
        "Orange",
        "Undo",
        "Redo",
        "Comments",
    ],
];

#[derive(Clone, Copy)]
pub struct States {
    pub open: bool,
    pub annotate: bool,
    pub has_selection: bool,
    pub active_tool: Option<AnnotationKind>,
    pub color: AnnotationColor,
    pub width: f32,
    pub can_undo: bool,
    pub can_redo: bool,
}

impl Default for States {
    fn default() -> Self {
        Self {
            open: false,
            annotate: false,
            has_selection: false,
            active_tool: None,
            color: AnnotationColor::YELLOW,
            width: 3.0,
            can_undo: false,
            can_redo: false,
        }
    }
}

impl States {
    pub fn enabled(&self, command: usize) -> bool {
        match command {
            60..=62 => self.annotate && self.has_selection,
            63 | 67 | 68 | 75..=77 => self.annotate,
            81..=83 | 70..=74 => self.annotate,
            64 => self.open && self.can_undo,
            65 => self.open && self.can_redo,
            69 | 85 => self.open,
            _ => false,
        }
    }

    pub fn selected(&self, command: usize) -> bool {
        match command {
            70 => self.color == AnnotationColor::YELLOW,
            71 => self.color == AnnotationColor::GREEN,
            72 => self.color == AnnotationColor::BLUE,
            73 => self.color == AnnotationColor::PINK,
            74 => self.color == AnnotationColor::ORANGE,
            81 => self.width <= 1.5,
            82 => (1.5..4.5).contains(&self.width),
            83 => self.width >= 4.5,
            85 => self.active_tool.is_none(),
            67 => self.active_tool == Some(AnnotationKind::Rectangle),
            68 => self.active_tool == Some(AnnotationKind::Circle),
            75 => self.active_tool == Some(AnnotationKind::Line),
            76 => self.active_tool == Some(AnnotationKind::Arrow),
            77 => self.active_tool == Some(AnnotationKind::Ink),
            _ => false,
        }
    }
}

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

pub fn attach_tooltips(
    parent: H,
    instance: H,
    controls: &[(H, i32)],
    overflow: H,
    english: bool,
) -> H {
    static SPANISH: OnceLock<[Vec<u16>; 21]> = OnceLock::new();
    static ENGLISH: OnceLock<[Vec<u16>; 21]> = OnceLock::new();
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
        crate::overflow::attach_tooltip(
            parent,
            tooltip,
            overflow,
            if english {
                "More tools"
            } else {
                "Más herramientas"
            },
        );
        tooltip
    }
}

fn positions_to(
    controls: &[(H, i32)],
    right_limit: i32,
    dpi: i32,
) -> Vec<(H, [i32; 4], bool, bool)> {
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
        let visible = right <= right_limit;
        out.push((button, [left, top, right, bottom], visible, group));
        left = right + px(GAP_DIP);
    }
    out
}

pub(crate) type LayoutParts = (Vec<(H, [i32; 4], bool, bool)>, Option<[i32; 4]>, Vec<usize>);

pub fn preferred_width(controls: &[(H, i32)], dpi: i32) -> i32 {
    positions_to(controls, i32::MAX, dpi)
        .last()
        .map_or(0, |(_, rect, _, _)| {
            rect[2] + metrics::pixels(MARGIN_DIP, dpi)
        })
}

fn compute(controls: &[(H, i32)], width: i32, dpi: i32) -> LayoutParts {
    let px = |value: i32| metrics::pixels(value, dpi);
    let right_limit = width - px(MARGIN_DIP);
    let mut full = positions_to(controls, right_limit, dpi);
    if !full.iter().any(|(_, _, fits, _)| !fits) {
        let shift = (width - preferred_width(controls, dpi)).max(0) / 2;
        for (_, rect, _, _) in &mut full {
            rect[0] += shift;
            rect[2] += shift;
        }
        return (full, None, Vec::new());
    }
    let reduced = right_limit - px(OVERFLOW_WIDTH_DIP) - px(GAP_DIP);
    let items = positions_to(controls, reduced, dpi);
    let top = px(3);
    let bottom = top + px(BUTTON_HEIGHT_DIP);
    let mut left = (reduced + px(GAP_DIP)).max(px(MARGIN_DIP));
    let mut right = right_limit;
    if right - left < px(OVERFLOW_WIDTH_DIP) {
        left = px(MARGIN_DIP);
        right = (left + px(OVERFLOW_WIDTH_DIP)).min(width.max(left));
    }
    let hidden = items
        .iter()
        .enumerate()
        .filter(|(_, (_, _, fits, _))| !fits)
        .filter_map(|(index, _)| ITEMS.get(index).map(|item| item.0))
        .collect();
    (items, Some([left, top, right, bottom]), hidden)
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
            let enable = states.open && states.annotate;
            if (IsWindowEnabled(overflow) != 0) != enable {
                EnableWindow(overflow, i32::from(enable));
            }
            InvalidateRect(overflow, null(), 0);
        }
    }
}

fn swatch(command: usize) -> u32 {
    let color = match command {
        71 => AnnotationColor::GREEN,
        72 => AnnotationColor::BLUE,
        73 => AnnotationColor::PINK,
        74 => AnnotationColor::ORANGE,
        _ => AnnotationColor::YELLOW,
    };
    u32::from(color.red) | (u32::from(color.green) << 8) | (u32::from(color.blue) << 16)
}

pub fn draw(item: &DrawItem, dpi: i32, colors: Palette, states: States) -> bool {
    if item.kind != 4 {
        return false;
    }
    if item.control as usize == crate::overflow::ANNOTATION_COMMAND {
        let enabled = states.open && states.annotate;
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
    if selected && !matches!(command, 70..=74) {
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
        70..=74 => {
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
        81..=83 => {
            let thickness = match command {
                81 => 1,
                82 => 3,
                _ => 6,
            };
            let height = px(thickness).max(1);
            let center = (rect[1] + rect[3]) / 2;
            let top = center - height / 2;
            fill(item.dc, [x, top, x + size, top + height], foreground);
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

pub(crate) fn icon(dc: H, command: usize, x: i32, y: i32, dpi: i32, [color, background]: [u32; 2]) {
    let strokes: &[&[[i32; 2]]] = match command {
        85 => &[&[
            [2, 2],
            [2, 14],
            [6, 10],
            [9, 15],
            [11, 14],
            [8, 9],
            [13, 9],
            [2, 2],
        ]],
        60 => &[
            &[[3, 12], [4, 7], [10, 2], [14, 6], [9, 12], [3, 12]],
            &[[2, 14], [12, 14]],
        ],
        61 => &[
            &[[5, 2], [5, 11], [6, 14], [9, 14], [10, 11], [10, 2]],
            &[[4, 16], [12, 16]],
        ],
        62 => &[
            &[
                [13, 4],
                [11, 2],
                [5, 2],
                [3, 4],
                [4, 7],
                [11, 9],
                [12, 12],
                [10, 14],
                [4, 14],
                [2, 12],
            ],
            &[[2, 8], [14, 8]],
        ],
        63 => &[&[
            [2, 3],
            [14, 3],
            [14, 11],
            [8, 11],
            [5, 14],
            [5, 11],
            [2, 11],
            [2, 3],
        ]],
        68 => &[&[
            [8, 2],
            [11, 3],
            [13, 5],
            [14, 8],
            [13, 11],
            [11, 13],
            [8, 14],
            [5, 13],
            [3, 11],
            [2, 8],
            [3, 5],
            [5, 3],
            [8, 2],
        ]],
        67 => &[&[[2, 3], [14, 3], [14, 13], [2, 13], [2, 3]]],
        75 => &[&[[2, 13], [14, 3]]],
        76 => &[&[[2, 13], [14, 3]], &[[8, 3], [14, 3], [14, 9]]],
        77 => &[&[[2, 12], [5, 6], [8, 10], [11, 4], [14, 8]]],
        64 => &[
            &[[5, 5], [2, 8], [5, 11]],
            &[[2, 8], [10, 8], [13, 10], [13, 13]],
        ],
        65 => &[
            &[[11, 5], [14, 8], [11, 11]],
            &[[14, 8], [6, 8], [3, 10], [3, 13]],
        ],
        69 => &[
            &[
                [2, 3],
                [14, 3],
                [14, 11],
                [8, 11],
                [5, 14],
                [5, 11],
                [2, 11],
                [2, 3],
            ],
            &[[5, 6], [11, 6]],
            &[[5, 8], [9, 8]],
        ],
        _ => &[],
    };
    crate::chrome::outline_icon(
        dc,
        [x, y, metrics::pixels(20, dpi)],
        command + 100,
        [color, background],
        strokes,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enables_by_capability_and_selection() {
        let closed = States::default();
        assert!(!closed.enabled(63) && !closed.enabled(69) && !closed.enabled(64));
        let mut open = States {
            open: true,
            annotate: true,
            ..States::default()
        };
        assert!(!open.enabled(60));
        assert!(open.enabled(63) && open.enabled(69) && open.enabled(85));
        open.has_selection = true;
        open.can_undo = true;
        assert!(open.enabled(60) && open.enabled(64) && !open.enabled(65));
        open.annotate = false;
        assert!(!open.enabled(60) && !open.enabled(63));
    }

    #[test]
    fn maps_selected_tool_color_and_width() {
        let mut states = States::default();
        assert!(states.selected(85) && states.selected(70) && states.selected(82));
        states.active_tool = Some(AnnotationKind::Ink);
        states.color = AnnotationColor::BLUE;
        states.width = 6.0;
        assert!(!states.selected(85) && states.selected(77));
        assert!(states.selected(72) && states.selected(83));
    }
}
