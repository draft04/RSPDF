//! Shared overflow button and popup menu for the contextual bars.
use crate::{
    design::{Palette, metrics},
    wide,
    win::*,
};
use std::ptr::null_mut;

pub const ANNOTATION_COMMAND: usize = 54;
pub const EDIT_COMMAND: usize = 55;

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

pub fn create(window: H, instance: H, command: usize) -> H {
    // SAFETY: BUTTON is a system class; drawing stays in the parent.
    unsafe {
        let button = CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("").as_ptr(),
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
        button
    }
}

pub fn attach_tooltip(parent: H, tooltip: H, button: H, text: &str) {
    if button == 0 || tooltip == 0 {
        return;
    }
    let text = wide(text);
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
    // SAFETY: tooltip belongs to the main window; text lives through the call
    // and the tooltip copies it.
    unsafe {
        SendMessageW(tooltip, 0x432, 0, &info as *const ToolInfo as H);
    }
}

/// Places the overflow button at `rect` and toggles its visibility.
pub fn place(button: H, rect: Option<[i32; 4]>, visible: bool) {
    if button == 0 {
        return;
    }
    // SAFETY: owned child handle; caller holds no Reader borrow.
    unsafe {
        if let Some([left, top, right, bottom]) = rect
            && visible
        {
            MoveWindow(button, left, top, right - left, bottom - top, 1);
            ShowWindow(button, 5);
        } else {
            ShowWindow(button, 0);
        }
    }
}

pub fn draw(item: &DrawItem, dpi: i32, colors: Palette, enabled: bool) -> bool {
    if item.kind != 4
        || (item.control as usize != ANNOTATION_COMMAND && item.control as usize != EDIT_COMMAND)
    {
        return false;
    }
    let pressed = item.state & 1 != 0;
    let hover = crate::toolbar::is_hot(item.window);
    let background = if pressed {
        colors.selection
    } else if hover && enabled {
        colors.surface
    } else {
        colors.panel
    };
    let foreground = if !enabled {
        colors.secondary_text
    } else if pressed {
        colors.selection_text
    } else {
        colors.text
    };
    let rect = item.rect;
    crate::chrome::fill(item.dc, rect, background);
    if hover && enabled {
        crate::chrome::fill(
            item.dc,
            [rect[0], rect[3] - 1, rect[2], rect[3]],
            colors.border,
        );
    }
    let px = |value: i32| metrics::pixels(value, dpi);
    let size = px(4);
    let cx = (rect[0] + rect[2]) / 2;
    let cy = (rect[1] + rect[3]) / 2;
    // SAFETY: draw three dots with the borrowed DC brush and restore state.
    unsafe {
        let old_brush = SetDCBrushColor(item.dc, foreground);
        let old_pen = SelectObject(item.dc, GetStockObject(8));
        let old_brush_obj = SelectObject(item.dc, GetStockObject(18));
        for offset in [-1, 0, 1] {
            let x = cx + offset * px(6);
            Ellipse(
                item.dc,
                x - size / 2,
                cy - size / 2,
                x + size / 2,
                cy + size / 2,
            );
        }
        SelectObject(item.dc, old_brush_obj);
        SelectObject(item.dc, old_pen);
        if old_brush != u32::MAX {
            SetDCBrushColor(item.dc, old_brush);
        }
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

/// Shows a popup menu at the overflow button and posts the chosen command to
/// the main window, so the original command handlers run unchanged.
pub fn show(parent: H, anchor: H, entries: &[(usize, &'static str, bool, bool)]) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    // SAFETY: we own the popup menu and destroy it before returning.
    unsafe {
        let menu = CreatePopupMenu();
        if menu == 0 {
            return None;
        }
        for &(command, label, enabled, checked) in entries {
            let mut flags = 0u32; // MF_STRING
            if !enabled {
                flags |= 0x3; // MF_GRAYED | MF_DISABLED
            }
            if checked {
                flags |= 0x8; // MF_CHECKED
            }
            AppendMenuW(menu, flags, command, wide(label).as_ptr());
        }
        let mut point = crate::tabbar::Point { x: 0, y: 0 };
        if crate::tabbar::GetCursorPos(&mut point) == 0 {
            let mut rect = [0i32; 4];
            GetWindowRect(anchor, &mut rect);
            point.x = rect[0];
            point.y = rect[3];
        }
        SetForegroundWindow(parent);
        let selected = crate::tabbar::TrackPopupMenu(
            menu,
            0x100 | 0x2, // TPM_RETURNCMD | TPM_RIGHTBUTTON
            point.x,
            point.y,
            0,
            parent,
            std::ptr::null(),
        ) as usize;
        DestroyMenu(menu);
        PostMessageW(parent, 0x0000, 0, 0); // WM_NULL
        if selected != 0 {
            PostMessageW(parent, 0x0111, selected, 0); // WM_COMMAND
            Some(selected)
        } else {
            None
        }
    }
}
