use crate::{
    design::{NATIVE_UI_FONT, metrics},
    tabs::DocId,
    toolbar::{TabPart, draw_tab_part},
    wide,
    win::*,
};
use std::{
    cell::RefCell,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};

const ACTIVATE: usize = 200;
const CLOSE: usize = 201;
const MORE: usize = 202;
const START_MENU: usize = 1;
const CLOSE_WIDTH: i32 = metrics::TAB_CLOSE_WIDTH;
const MORE_WIDTH: i32 = metrics::TAB_OVERFLOW_WIDTH;
const GAP: i32 = metrics::GRID;

#[derive(Clone, Copy)]
pub enum Action {
    Activate(DocId),
    Close(DocId),
}

#[derive(Default)]
struct Strip {
    items: Vec<(DocId, PathBuf, bool)>,
    keys: Vec<DocId>,
    buttons: Vec<(DocId, H, H)>,
    active: Option<DocId>,
    more: H,
    tip: H,
    texts: Vec<Vec<u16>>,
    english: bool,
}

thread_local! { static STRIP: RefCell<Strip> = RefCell::default(); }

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

#[repr(C)]
pub(crate) struct Point {
    pub(crate) x: i32,
    pub(crate) y: i32,
}

fn caption(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .replace('&', "&&")
}

fn visible_range(total: usize, active: usize, width: i32, dpi: i32) -> std::ops::Range<usize> {
    let px = |dip| metrics::pixels(dip, dpi);
    let available = (width - px(2 * GAP + MORE_WIDTH)).max(0);
    let capacity = if available >= px(metrics::TAB_MIN_WIDTH + GAP) {
        (available / px(metrics::TAB_PREFERRED_WIDTH + GAP).max(1)).max(1) as usize
    } else {
        0
    };
    let end = (active + 1).max(capacity).min(total);
    end.saturating_sub(capacity)..end
}

impl Strip {
    fn clear_controls(&mut self) {
        // SAFETY: the tooltip is destroyed before its retained strings or child tools.
        unsafe {
            if self.tip != 0 {
                DestroyWindow(self.tip);
            }
            for button in self
                .buttons
                .drain(..)
                .flat_map(|(_, main, close)| [main, close])
                .chain([self.more])
            {
                if button != 0 {
                    DestroyWindow(button);
                }
            }
        }
        self.tip = 0;
        self.more = 0;
        self.texts.clear();
    }

    fn add_tip(&mut self, parent: H, button: H, text: Vec<u16>) {
        if self.tip == 0 || button == 0 {
            return;
        }
        self.texts.push(text);
        let info = ToolInfo {
            size: size_of::<ToolInfo>() as u32,
            flags: 0x11,
            owner: parent,
            id: button as usize,
            rect: [0; 4],
            instance: 0,
            text: self.texts.last().map_or(null(), |value| value.as_ptr()),
            data: 0,
            reserved: 0,
        };
        // SAFETY: Win32 copies the descriptor and the text allocation lives until tooltip destruction.
        unsafe {
            SendMessageW(self.tip, 0x432, 0, &info as *const ToolInfo as H);
        }
    }
}

fn button(parent: H, id: usize, label: &str) -> H {
    // SAFETY: BUTTON is a system class. Windows copies the label.
    unsafe {
        let child = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide(label).as_ptr(),
            0x4001000b,
            0,
            0,
            1,
            1,
            parent,
            id as H,
            GetModuleHandleW(null()),
            null_mut(),
        );
        if child != 0 {
            SendMessageW(child, 0x30, GetStockObject(NATIVE_UI_FONT) as usize, 1);
            crate::toolbar::attach_hover(child);
        }
        child
    }
}

pub fn sync(
    parent: H,
    width: i32,
    dpi: i32,
    items: Vec<(DocId, PathBuf, bool)>,
    active: Option<DocId>,
    english: bool,
) {
    let _ = STRIP.try_with(|cell| {
        let Ok(mut strip) = cell.try_borrow_mut() else {
            return;
        };
        let current = items
            .iter()
            .position(|(id, _, _)| Some(*id) == active)
            .unwrap_or(0);
        let range = visible_range(items.len(), current, width, dpi);
        let keys: Vec<_> = items[range.clone()].iter().map(|(id, _, _)| *id).collect();
        let rebuild = strip.items != items
            || strip.keys != keys
            || strip.more == 0
            || strip.english != english;
        let changed_active = strip.active != active;
        strip.active = active;
        if rebuild {
            // SAFETY: a focus destination is chosen before removing the current child.
            let previous_focus = unsafe { GetFocus() };
            let focused = strip.buttons.iter().find_map(|&(id, main, close)| {
                if previous_focus != 0 && (previous_focus == main || previous_focus == close) {
                    Some((id, previous_focus == close))
                } else {
                    None
                }
            });
            let overflow_focused = previous_focus != 0 && previous_focus == strip.more;
            strip.clear_controls();
            strip.english = english;
            // SAFETY: the owned tooltip popup is explicitly destroyed before releasing its strings.
            strip.tip = unsafe {
                CreateWindowExW(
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
                    GetModuleHandleW(null()),
                    null_mut(),
                )
            };
            for (id, path, _) in &items[range] {
                let main = button(parent, ACTIVATE, &caption(path));
                let close = button(parent, CLOSE, if english { "Close" } else { "Cerrar" });
                strip.buttons.push((*id, main, close));
                let full = path.as_os_str().encode_wide().chain([0]).collect();
                strip.add_tip(parent, main, full);
                strip.add_tip(
                    parent,
                    close,
                    wide(&format!(
                        "{} {}",
                        if english { "Close" } else { "Cerrar" },
                        path.display()
                    )),
                );
            }
            strip.more = button(
                parent,
                MORE,
                if english {
                    "All documents"
                } else {
                    "Documentos"
                },
            );
            let more = strip.more;
            strip.add_tip(
                parent,
                more,
                wide(if english {
                    "All documents"
                } else {
                    "Todos los documentos"
                }),
            );
            strip.items = items;
            strip.keys = keys;
            place(&strip, width, dpi);
            if focused.is_some() || overflow_focused {
                let focus = focused
                    .and_then(|(id, close)| {
                        strip
                            .buttons
                            .iter()
                            .find(|entry| entry.0 == id)
                            .map(|entry| if close { entry.2 } else { entry.1 })
                    })
                    .or_else(|| {
                        (overflow_focused && strip.items.len() > strip.buttons.len())
                            .then_some(strip.more)
                    })
                    .or_else(|| {
                        strip
                            .buttons
                            .iter()
                            .find(|entry| Some(entry.0) == active)
                            .map(|entry| entry.1)
                    })
                    .unwrap_or(strip.more);
                // SAFETY: focus targets are newly created children of this window.
                unsafe {
                    SetFocus(if focus != 0 && IsWindowVisible(focus) != 0 {
                        focus
                    } else {
                        parent
                    });
                }
            }
        } else {
            place(&strip, width, dpi);
        }
        if rebuild || changed_active {
            for &(id, main, close) in &strip.buttons {
                if let Some((_, path, dirty)) = strip.items.iter().find(|entry| entry.0 == id) {
                    let name = path
                        .file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy();
                    let mut effective = if Some(id) == active {
                        format!(
                            "{} {name}",
                            if english {
                                "Active tab:"
                            } else {
                                "Pestaña activa:"
                            }
                        )
                    } else {
                        name.to_string()
                    };
                    if *dirty {
                        effective.push_str(if english {
                            ", unsaved changes"
                        } else {
                            ", cambios sin guardar"
                        });
                    }
                    let close_name = format!("{} {name}", if english { "Close" } else { "Cerrar" });
                    // SAFETY: Windows copies accessible names. The visible labels remain shorter.
                    unsafe {
                        if main != 0 {
                            SetWindowTextW(main, wide(&effective).as_ptr());
                            InvalidateRect(main, null(), 0);
                        }
                        if close != 0 {
                            SetWindowTextW(close, wide(&close_name).as_ptr());
                            InvalidateRect(close, null(), 0);
                        }
                    }
                }
            }
        }
    });
}

fn place(strip: &Strip, width: i32, dpi: i32) {
    let px = |dip| metrics::pixels(dip, dpi);
    let mut x = px(GAP);
    let y = px(metrics::TOOLBAR_HEIGHT + GAP);
    let height = px(metrics::TAB_HEIGHT - 2 * GAP);
    let place = |child: H, x: i32, w: i32| {
        if child == 0 {
            return;
        }
        // SAFETY: positions apply to owned native children. Homing focus is handled on rebuild.
        unsafe {
            if x + w <= width {
                MoveWindow(child, x, y, w, height, 1);
                ShowWindow(child, 5);
            } else {
                ShowWindow(child, 0);
            }
        }
    };
    let count = strip.buttons.len().max(1) as i32;
    let reserved = if strip.items.len() > strip.buttons.len() {
        px(MORE_WIDTH)
    } else {
        0
    };
    let tab_width =
        ((width - reserved - (count + 2) * px(GAP)) / count).clamp(0, px(metrics::TAB_MAX_WIDTH));
    for &(_, main, close) in &strip.buttons {
        let main_width = tab_width - px(CLOSE_WIDTH);
        place(main, x, main_width);
        place(close, x + main_width, px(CLOSE_WIDTH));
        x += tab_width + px(GAP);
    }
    let more_x = if strip.items.len() > strip.buttons.len() {
        x
    } else {
        width.max(0)
    };
    place(
        strip.more,
        more_x,
        px(MORE_WIDTH).min((width - more_x).max(1)),
    );
}

pub fn destroy() {
    let _ = STRIP.try_with(|cell| {
        if let Ok(mut strip) = cell.try_borrow_mut() {
            strip.clear_controls();
        }
    });
}

pub fn action(parent: H, w: usize, l: H) -> Option<Action> {
    if l == 0 || w >> 16 != 0 {
        return None;
    }
    if matches!(w & 65535, ACTIVATE | CLOSE) {
        return STRIP.with(|cell| {
            let strip = cell.try_borrow().ok()?;
            strip.buttons.iter().find_map(|&(id, activate, close)| {
                if l == activate {
                    Some(Action::Activate(id))
                } else if l == close {
                    Some(Action::Close(id))
                } else {
                    None
                }
            })
        });
    }
    if w & 65535 != MORE {
        return None;
    }
    let (items, active, english) = STRIP.with(|cell| {
        cell.try_borrow()
            .ok()
            .map(|strip| (strip.items.clone(), strip.active, strip.english))
    })?;
    if items.is_empty() {
        return None;
    }
    let count = items.len();
    // SAFETY: the menus and their Win32-owned copies of labels live through TrackPopupMenu.
    unsafe {
        let menu = CreatePopupMenu();
        let closing = CreatePopupMenu();
        if menu == 0 || closing == 0 {
            if menu != 0 {
                DestroyMenu(menu);
            }
            if closing != 0 {
                DestroyMenu(closing);
            }
            return None;
        }
        for (index, (id, path, dirty)) in items.iter().enumerate() {
            let label = wide(&format!(
                "{}{}",
                caption(path),
                if *dirty { " *" } else { "" }
            ));
            AppendMenuW(
                menu,
                if Some(*id) == active { 8 } else { 0 },
                START_MENU + index,
                label.as_ptr(),
            );
            AppendMenuW(closing, 0, START_MENU + count + index, label.as_ptr());
        }
        if AppendMenuW(
            menu,
            0x10,
            closing as usize,
            wide(if english {
                "Close document"
            } else {
                "Cerrar documento"
            })
            .as_ptr(),
        ) == 0
        {
            DestroyMenu(closing);
        }
        let mut point = Point { x: 0, y: 0 };
        let mut rect = [0; 4];
        if GetWindowRect(l, &mut rect) != 0 {
            point.x = rect[0];
            point.y = rect[3];
        } else {
            GetCursorPos(&mut point);
        }
        let picked = TrackPopupMenu(menu, 0x180, point.x, point.y, 0, parent, null());
        DestroyMenu(menu);
        let index = (picked as usize).checked_sub(START_MENU)?;
        if index < count {
            items.get(index).map(|item| Action::Activate(item.0))
        } else {
            items.get(index - count).map(|item| Action::Close(item.0))
        }
    }
}

#[link(name = "user32")]
unsafe extern "system" {
    pub(crate) fn GetWindowRect(window: H, rect: *mut [i32; 4]) -> i32;
    pub(crate) fn GetCursorPos(point: *mut Point) -> i32;
    pub(crate) fn TrackPopupMenu(
        menu: H,
        flags: u32,
        x: i32,
        y: i32,
        reserved: i32,
        owner: H,
        rect: *const [i32; 4],
    ) -> i32;
}

pub fn tip_handle() -> H {
    STRIP.with(|cell| cell.try_borrow().map_or(0, |strip| strip.tip))
}

pub fn draw(item: &DrawItem, colors: crate::design::Palette, _english: bool) -> bool {
    if item.kind != 4 {
        return false;
    }
    STRIP.with(|cell| {
        let Ok(strip) = cell.try_borrow() else {
            return false;
        };
        match item.control as usize {
            ACTIVATE => {
                let Some((id, _, _)) = strip.buttons.iter().find(|entry| entry.1 == item.window)
                else {
                    return false;
                };
                let Some((_, path, dirty)) = strip.items.iter().find(|entry| entry.0 == *id) else {
                    return false;
                };
                let name = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy();
                draw_tab_part(
                    item,
                    TabPart::Document {
                        name: &name,
                        dirty: *dirty,
                    },
                    strip.active == Some(*id),
                    colors,
                );
            }
            CLOSE => {
                let selected = strip
                    .buttons
                    .iter()
                    .any(|&(id, _, close)| close == item.window && strip.active == Some(id));
                draw_tab_part(item, TabPart::Close, selected, colors);
            }
            MORE => draw_tab_part(item, TabPart::More, false, colors),
            _ => return false,
        }
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_tab_stays_visible_when_tabs_overflow() {
        for dpi in [96, 120, 144, 192] {
            let normal = metrics::pixels(1024, dpi);
            let narrow = metrics::pixels(430, dpi);
            assert_eq!(visible_range(10, 8, normal, dpi), 3..9);
            assert_eq!(visible_range(10, 0, narrow, dpi), 0..2);
            assert_eq!(visible_range(10, 8, narrow, dpi), 7..9);
            assert!(visible_range(10, 8, 50, dpi).is_empty());
            assert!(visible_range(0, 0, normal, dpi).is_empty());
        }
    }
}
