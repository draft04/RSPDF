//! Native Home screen: recent documents, empty state and local-processing UI.
use crate::{
    chrome::{fill, label, label_role},
    design::{NATIVE_UI_FONT, Palette, TextRole, metrics},
    history, toolbar, wide,
    win::*,
};
use std::{cell::RefCell, path::PathBuf, ptr::null_mut};

pub const OPEN_ID: usize = 401;
pub const LIST_ID: usize = 402;
pub const REMOVE_ID: usize = 403;
pub const CLEAR_ID: usize = 404;
pub const OPEN_SELECTED_COMMAND: usize = 405;
pub const REMOVE_SELECTED_COMMAND: usize = 406;
const HEADING_ID: usize = 407;

const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const WS_VSCROLL: u32 = 0x0020_0000;
const BS_OWNERDRAW: u32 = 0x0000_000B;
const SS_OWNERDRAW: u32 = 0x0000_000D;
const LBS_NOTIFY: u32 = 0x0000_0001;
const LBS_OWNERDRAWFIXED: u32 = 0x0000_0010;
const LBS_HASSTRINGS: u32 = 0x0000_0040;
const LBS_NOINTEGRALHEIGHT: u32 = 0x0000_0100;
const WM_SETFONT: u32 = 0x0030;
const LB_ADDSTRING: u32 = 0x0180;
const LB_RESETCONTENT: u32 = 0x0184;
const LB_SETCURSEL: u32 = 0x0186;
const LB_GETCURSEL: u32 = 0x0188;
const LB_SETITEMHEIGHT: u32 = 0x01A1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    OpenDialog,
    OpenSelected,
    RemoveSelected,
    ClearRequested,
    SelectionChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HomeLayout {
    pub title: [i32; 4],
    pub welcome: [i32; 4],
    pub drop: [i32; 4],
    pub open: [i32; 4],
    pub heading: [i32; 4],
    pub notice: [i32; 4],
    pub list: [i32; 4],
    pub remove: [i32; 4],
    pub clear: [i32; 4],
}

pub fn layout(canvas: [i32; 4], dpi: i32, entries: usize) -> HomeLayout {
    let px = |value| metrics::pixels(value, dpi).max(0);
    let [x0, y0, x1, y1] = canvas;
    let width_available = (x1 - x0).max(0);
    let height = (y1 - y0).max(0);
    let pad = px(metrics::HOME_PADDING)
        .min(width_available / 8)
        .min(height / 12);
    let content = (width_available * 4 / 5)
        .max(px(440).min(width_available - 2 * pad))
        .min(px(metrics::HOME_MAX_WIDTH));
    let left = x0 + (width_available - content) / 2;
    let right = left + content;
    let wide = content >= px(720);
    let top = y0 + pad;
    let bottom = (y1 - pad).max(top);
    let height = bottom - top;
    // Keep usable list space even in short windows; use the usual DIP sizes when they fit.
    let compact = |dip| {
        let reference = px(if wide { 240 } else { 440 }).max(1);
        px(dip) * height.min(reference) / reference
    };
    let row = |left, y: i32, right, height: i32| [left, y, right, (y + height).min(bottom)];
    let title = row(left, top, right, compact(metrics::HOME_TITLE_HEIGHT));
    let welcome = row(
        left,
        title[3] + compact(metrics::GRID),
        right,
        compact(metrics::HOME_LINE_HEIGHT),
    );
    let gap = compact(metrics::HOME_GAP);
    let gutter = px(24).min(content / 8);
    let opening_right = if wide {
        left + (content - gutter) * 2 / 5
    } else {
        right
    };
    let drop = row(
        left,
        welcome[3] + gap,
        opening_right,
        compact(metrics::HOME_DROP_HEIGHT),
    );
    let button_width = px(metrics::HOME_BUTTON_WIDTH).min(opening_right - left);
    let button_left = left + (opening_right - left - button_width) / 2;
    let open = row(
        button_left,
        drop[3] + gap,
        button_left + button_width,
        compact(metrics::HOME_BUTTON_HEIGHT),
    );
    let (recent_left, recent_top) = if wide {
        (opening_right + gutter, drop[1])
    } else {
        (left, (open[3] + 2 * gap).min(bottom))
    };
    let heading = row(
        recent_left,
        recent_top,
        right,
        compact(metrics::HOME_HEADING_HEIGHT),
    );
    let notice = row(
        recent_left,
        heading[3],
        right,
        compact(metrics::HOME_NOTICE_HEIGHT),
    );
    let action_height = if entries == 0 {
        0
    } else {
        compact(metrics::HOME_ACTION_HEIGHT)
    };
    let list_height = if entries == 0 { px(52) } else { px(480) };
    let list_bottom = (notice[3] + list_height)
        .min(bottom - action_height - gap)
        .max(notice[3]);
    let list = [recent_left, notice[3], right, list_bottom];
    let actions_top = (list_bottom + gap).min(bottom);
    let half = (right - recent_left).saturating_sub(gap) / 2;
    let remove = row(recent_left, actions_top, recent_left + half, action_height);
    let clear = row(
        (recent_left + half + gap).min(right),
        actions_top,
        right,
        action_height,
    );
    HomeLayout {
        title,
        welcome,
        drop,
        open,
        heading,
        notice,
        list,
        remove,
        clear,
    }
}

pub fn list_inner(rect: [i32; 4], dpi: i32) -> [i32; 4] {
    let border = metrics::pixels(1, dpi).max(1);
    [
        rect[0] + border,
        rect[1] + border,
        (rect[2] - border).max(rect[0] + border),
        (rect[3] - border).max(rect[1] + border),
    ]
}

fn labels(english: bool) -> (&'static str, &'static str, &'static str) {
    if english {
        ("Open PDF", "Remove selected", "Clear history")
    } else {
        ("Abrir PDF", "Quitar seleccionado", "Limpiar historial")
    }
}

pub fn texts(english: bool) -> HomeTexts {
    if english {
        HomeTexts {
            welcome: "Welcome. Open a PDF to get started.",
            drop: "Drop PDF files here",
            drop_hint: "or use the Open PDF button",
            recent: "Recent documents",
            empty: "No recent documents",
        }
    } else {
        HomeTexts {
            welcome: "Bienvenido. Abre un PDF para comenzar.",
            drop: "Arrastra archivos PDF aquí",
            drop_hint: "o usa el botón Abrir PDF",
            recent: "Documentos recientes",
            empty: "No hay documentos recientes",
        }
    }
}

pub struct HomeTexts {
    pub welcome: &'static str,
    pub drop: &'static str,
    pub drop_hint: &'static str,
    pub recent: &'static str,
    pub empty: &'static str,
}

struct State {
    open: H,
    heading: H,
    list: H,
    remove: H,
    clear: H,
    items: Vec<(PathBuf, String)>,
    selected: i32,
    visible: bool,
    english: bool,
    remove_enabled: bool,
    clear_enabled: bool,
    icon: H,
    dpi: i32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            open: 0,
            heading: 0,
            list: 0,
            remove: 0,
            clear: 0,
            items: Vec::new(),
            selected: -1,
            visible: false,
            english: false,
            remove_enabled: false,
            clear_enabled: false,
            icon: 0,
            dpi: 0,
        }
    }
}

thread_local! { static HOME: RefCell<State> = RefCell::new(State::default()); }

fn child(parent: H, instance: H, class: &str, text: &str, style: u32, id: usize) -> H {
    // SAFETY: system class names are terminated by `wide`; Windows copies the label.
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

pub fn create(parent: H, instance: H, english: bool) -> bool {
    let (open_label, remove_label, clear_label) = labels(english);
    let open = child(
        parent,
        instance,
        "BUTTON",
        open_label,
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW,
        OPEN_ID,
    );
    let heading = child(
        parent,
        instance,
        "STATIC",
        texts(english).recent,
        WS_CHILD | WS_VISIBLE | SS_OWNERDRAW,
        HEADING_ID,
    );
    let list_style = WS_CHILD
        | WS_VISIBLE
        | WS_TABSTOP
        | WS_VSCROLL
        | LBS_NOTIFY
        | LBS_OWNERDRAWFIXED
        | LBS_HASSTRINGS
        | LBS_NOINTEGRALHEIGHT;
    let list = child(parent, instance, "LISTBOX", "", list_style, LIST_ID);
    let remove = child(
        parent,
        instance,
        "BUTTON",
        remove_label,
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW,
        REMOVE_ID,
    );
    let clear = child(
        parent,
        instance,
        "BUTTON",
        clear_label,
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW,
        CLEAR_ID,
    );
    let ok = [open, heading, list, remove, clear]
        .into_iter()
        .all(|h| h != 0);
    if !ok {
        // SAFETY: destroy only handles created for this Home screen.
        unsafe {
            for handle in [open, heading, list, remove, clear] {
                if handle != 0 {
                    DestroyWindow(handle);
                }
            }
        }
        return false;
    }
    // SAFETY: owned children; DEFAULT_GUI_FONT is a borrowed stock object.
    unsafe {
        SendMessageW(open, WM_SETFONT, GetStockObject(NATIVE_UI_FONT) as usize, 1);
        SendMessageW(list, WM_SETFONT, GetStockObject(NATIVE_UI_FONT) as usize, 1);
        SendMessageW(
            remove,
            WM_SETFONT,
            GetStockObject(NATIVE_UI_FONT) as usize,
            1,
        );
        SendMessageW(
            clear,
            WM_SETFONT,
            GetStockObject(NATIVE_UI_FONT) as usize,
            1,
        );
        EnableWindow(remove, 0);
        EnableWindow(clear, 0);
        for handle in [open, heading, list, remove, clear] {
            ShowWindow(handle, 0);
        }
    }
    // SAFETY: resource icon belongs to this module's executable image.
    let icon = unsafe {
        let dpi = GetDpiForWindow(parent) as i32;
        let size = metrics::pixels(32, dpi).max(16);
        LoadImageW(instance, APP_ICON_ID as *const u16, 1, size, size, 0)
    };
    for handle in [open, remove, clear] {
        toolbar::attach_hover(handle);
    }
    HOME.with(|cell| {
        *cell.borrow_mut() = State {
            open,
            heading,
            list,
            remove,
            clear,
            english,
            icon,
            ..State::default()
        };
    });
    true
}

pub fn destroy() {
    let _ = HOME.try_with(|cell| {
        if let Ok(mut state) = cell.try_borrow_mut() {
            // SAFETY: destroy owned children only.
            unsafe {
                for handle in [
                    state.open,
                    state.heading,
                    state.list,
                    state.remove,
                    state.clear,
                ] {
                    if handle != 0 {
                        DestroyWindow(handle);
                    }
                }
            }
            state.open = 0;
            state.heading = 0;
            state.list = 0;
            state.remove = 0;
            state.clear = 0;
            if state.icon != 0 {
                // SAFETY: owned HICON created in create; freed once.
                unsafe {
                    DestroyIcon(state.icon);
                }
                state.icon = 0;
            }
            state.items.clear();
        }
    });
}

fn show(handle: H, visible: bool) {
    if handle != 0 {
        // SAFETY: owned child handle.
        unsafe {
            ShowWindow(handle, if visible { 5 } else { 0 });
        }
    }
}

fn set_enabled(handle: H, enabled: bool, previous: &mut bool) {
    if handle == 0 || *previous == enabled {
        return;
    }
    // SAFETY: owned child handle, called outside borrows of other modules.
    unsafe {
        EnableWindow(handle, i32::from(enabled));
        InvalidateRect(handle, std::ptr::null(), 0);
    }
    *previous = enabled;
}

fn safe_focus(state: &State, parent: H) -> H {
    // SAFETY: visibility, enablement and focus queries belong to this UI thread.
    unsafe {
        if state.list != 0 && IsWindowVisible(state.list) != 0 && IsWindowEnabled(state.list) != 0 {
            state.list
        } else if state.open != 0
            && IsWindowVisible(state.open) != 0
            && IsWindowEnabled(state.open) != 0
        {
            state.open
        } else {
            parent
        }
    }
}

fn repair_focus(state: &State, parent: H, previous: H) -> Option<H> {
    // SAFETY: focus and state queries belong to this UI thread.
    unsafe {
        let owned = [state.open, state.list, state.remove, state.clear];
        (previous != 0
            && owned.contains(&previous)
            && (IsWindowVisible(previous) == 0 || IsWindowEnabled(previous) == 0))
            .then(|| safe_focus(state, parent))
    }
}

pub fn sync(
    parent: H,
    width: i32,
    height: i32,
    dpi: i32,
    visible: bool,
    entries: &[history::Entry],
    english: bool,
) {
    let mut captions = None;
    let focus = HOME.try_with(|cell| {
        let mut state = cell.try_borrow_mut().ok()?;
        if state.open == 0 {
            return None;
        }
        if state.english != english {
            state.english = english;
            let (open, remove, clear) = labels(english);
            captions = Some([
                (state.open, open),
                (state.heading, texts(english).recent),
                (state.remove, remove),
                (state.clear, clear),
            ]);
        }
        // SAFETY: capture focus on this UI thread before hiding or disabling controls.
        let previous_focus = unsafe { GetFocus() };
        if !visible {
            if state.visible {
                for handle in [
                    state.open,
                    state.heading,
                    state.list,
                    state.remove,
                    state.clear,
                ] {
                    show(handle, false);
                }
            }
            state.visible = false;
            return repair_focus(&state, parent, previous_focus);
        }
        let canvas = crate::chrome::Layout::new([0, 0, width, height], dpi, false).canvas;
        let geometry = layout(canvas, dpi, entries.len());
        let changed = state.items.len() != entries.len()
            || state
                .items
                .iter()
                .zip(entries)
                .any(|((path, _), entry)| path != &entry.path);
        if state.dpi != dpi {
            state.dpi = dpi;
            // SAFETY: update the owned listbox at the same DPI used by its paint layout.
            unsafe {
                SendMessageW(
                    state.list,
                    LB_SETITEMHEIGHT,
                    0,
                    metrics::pixels(metrics::HOME_LIST_ITEM_HEIGHT, dpi) as H,
                );
            }
        }
        if changed {
            // SAFETY: query the owned listbox selection before rebuilding its items.
            let previous = unsafe { SendMessageW(state.list, LB_GETCURSEL, 0, 0) } as i32;
            let previous = if previous >= 0 {
                previous
            } else {
                state.selected
            };
            let selected = selection_after_update(&state.items, previous, entries);
            state.items = entries
                .iter()
                .map(|entry| (entry.path.clone(), entry.name()))
                .collect();
            state.selected = selected;
            // SAFETY: list is an owned child; item text is copied by the listbox.
            unsafe {
                SendMessageW(state.list, LB_RESETCONTENT, 0, 0);
                for (_, name) in &state.items {
                    SendMessageW(state.list, LB_ADDSTRING, 0, wide(name).as_ptr() as H);
                }
                SendMessageW(
                    state.list,
                    LB_SETCURSEL,
                    if selected >= 0 {
                        selected as usize
                    } else {
                        usize::MAX
                    },
                    0,
                );
            }
        }
        state.visible = true;
        // SAFETY: owned child handles; layout rectangles are inside the client area.
        unsafe {
            MoveWindow(
                state.open,
                geometry.open[0],
                geometry.open[1],
                (geometry.open[2] - geometry.open[0]).max(1),
                (geometry.open[3] - geometry.open[1]).max(1),
                1,
            );
            let list = list_inner(geometry.list, dpi);
            MoveWindow(
                state.list,
                list[0],
                list[1],
                (list[2] - list[0]).max(1),
                (list[3] - list[1]).max(1),
                1,
            );
            for (handle, rect) in [
                (state.heading, geometry.heading),
                (state.remove, geometry.remove),
                (state.clear, geometry.clear),
            ] {
                MoveWindow(
                    handle,
                    rect[0],
                    rect[1],
                    (rect[2] - rect[0]).max(1),
                    (rect[3] - rect[1]).max(1),
                    1,
                );
            }
        }
        show(state.open, true);
        show(state.heading, true);
        show(state.list, !state.items.is_empty());
        show(state.remove, !state.items.is_empty());
        show(state.clear, !state.items.is_empty());
        let remove_enabled = state.selected >= 0 && (state.selected as usize) < state.items.len();
        let clear_enabled = !state.items.is_empty();
        set_enabled(state.remove, remove_enabled, &mut state.remove_enabled);
        set_enabled(state.clear, clear_enabled, &mut state.clear_enabled);
        repair_focus(&state, parent, previous_focus)
    });
    if let Some(captions) = captions {
        for (control, caption) in captions {
            toolbar::set_caption(control, caption);
        }
    }
    if let Ok(Some(target)) = focus {
        // SAFETY: target is on this UI thread. No Home borrow survives reentry.
        unsafe { SetFocus(target) };
    }
}

fn selection_after_update(
    old: &[(std::path::PathBuf, String)],
    selected: i32,
    entries: &[history::Entry],
) -> i32 {
    old.get(selected as usize)
        .and_then(|(path, _)| entries.iter().position(|entry| entry.path == *path))
        .map_or(-1, |index| index as i32)
}

pub fn action(w: usize, l: H) -> Option<Action> {
    if l == 0 {
        return None;
    }
    let id = w & 0xFFFF;
    let code = (w >> 16) & 0xFFFF;
    match id {
        OPEN_ID if code == 0 => Some(Action::OpenDialog),
        REMOVE_ID if code == 0 => Some(Action::RemoveSelected),
        CLEAR_ID if code == 0 => Some(Action::ClearRequested),
        LIST_ID => match code {
            1 => Some(Action::SelectionChanged),
            2 => Some(Action::OpenSelected),
            _ => None,
        },
        _ => None,
    }
}

pub fn refresh_selection(parent: H) {
    let focus = HOME.try_with(|cell| {
        let mut state = cell.try_borrow_mut().ok()?;
        if state.list == 0 || !state.visible {
            return None;
        }
        // SAFETY: query the owned listbox selection.
        let selected = unsafe { SendMessageW(state.list, LB_GETCURSEL, 0, 0) } as i32;
        state.selected = selected;
        let enabled =
            selected >= 0 && (selected as usize) < state.items.len() && !state.items.is_empty();
        // SAFETY: capture focus before EnableWindow can change it.
        let previous_focus = unsafe { GetFocus() };
        set_enabled(state.remove, enabled, &mut state.remove_enabled);
        repair_focus(&state, parent, previous_focus)
    });
    if let Ok(Some(target)) = focus {
        // SAFETY: target is on this UI thread. No Home borrow survives reentry.
        unsafe { SetFocus(target) };
    }
}

pub fn selected_index() -> Option<usize> {
    HOME.with(|cell| {
        let state = cell.try_borrow().ok()?;
        if state.list == 0 || !state.visible || state.items.is_empty() {
            return None;
        }
        // SAFETY: query the owned listbox selection.
        let selected = unsafe { SendMessageW(state.list, LB_GETCURSEL, 0, 0) } as i32;
        (selected >= 0 && (selected as usize) < state.items.len()).then_some(selected as usize)
    })
}

pub fn focused_command() -> Option<usize> {
    HOME.with(|cell| {
        let state = cell.try_borrow().ok()?;
        if !state.visible {
            return None;
        }
        // SAFETY: query focus on this UI thread.
        let focus = unsafe { GetFocus() };
        if focus == state.open {
            Some(OPEN_ID)
        } else if focus == state.remove && state.remove_enabled {
            Some(REMOVE_ID)
        } else if focus == state.clear && state.clear_enabled {
            Some(CLEAR_ID)
        } else {
            None
        }
    })
}

pub fn list_visible() -> bool {
    HOME.with(|cell| {
        cell.try_borrow()
            .map(|state| state.visible && state.list != 0 && !state.items.is_empty())
            .unwrap_or(false)
    })
}

pub fn list_handle() -> H {
    HOME.with(|cell| cell.try_borrow().map_or(0, |state| state.list))
}

pub fn paint(
    dc: H,
    canvas: [i32; 4],
    dpi: i32,
    colors: Palette,
    english: bool,
    entries: usize,
    notice: Option<&str>,
) {
    let geometry = layout(canvas, dpi, entries);
    let texts = texts(english);
    let px = |value| metrics::pixels(value, dpi).max(0);
    let border = px(1).max(1);
    let accent_bar = px(metrics::GRID);
    fill(
        dc,
        [
            geometry.title[0],
            geometry.title[1] + px(metrics::GRID),
            geometry.title[0] + accent_bar,
            geometry.title[3] - px(metrics::GRID),
        ],
        colors.accent,
    );
    let icon = HOME.with_borrow(|state| state.icon);
    let mut brand_left = geometry.title[0] + accent_bar + px(metrics::GRID);
    if icon != 0 {
        let title_height = (geometry.title[3] - geometry.title[1]).max(0);
        let icon_size = px(32).min(title_height);
        let icon_top = geometry.title[1] + (title_height - icon_size) / 2;
        // SAFETY: paint DC is live; icon is owned by Home and destroyed in destroy.
        unsafe {
            DrawIconEx(
                dc, brand_left, icon_top, icon, icon_size, icon_size, 0, 0, 3,
            );
        }
        brand_left += icon_size + px(metrics::GRID);
    }
    label_role(
        dc,
        [
            brand_left,
            geometry.title[1],
            geometry.title[2],
            geometry.title[3],
        ],
        "RSPDF",
        colors.text,
        0x24,
        TextRole::Brand,
        dpi,
    );
    label_role(
        dc,
        geometry.welcome,
        texts.welcome,
        colors.secondary_text,
        0x24,
        TextRole::Body,
        dpi,
    );
    let opening_card = [
        geometry.drop[0],
        geometry.drop[1],
        geometry.drop[2],
        geometry.open[3] + px(metrics::GRID * 2),
    ];
    fill(dc, opening_card, colors.panel);
    let [dx0, dy0, dx1, dy1] = geometry.drop;
    fill(dc, [dx0, dy0, dx1, dy0 + border], colors.border);
    let card_bottom = opening_card[3];
    fill(
        dc,
        [dx0, card_bottom - border, dx1, card_bottom],
        colors.border,
    );
    fill(dc, [dx0, dy0, dx0 + border, card_bottom], colors.border);
    fill(dc, [dx1 - border, dy0, dx1, card_bottom], colors.border);
    let middle = (dy0 + dy1) / 2;
    let inset = px(metrics::GRID * 2);
    label_role(
        dc,
        [dx0 + inset, dy0 + px(metrics::GRID), dx1 - inset, middle],
        texts.drop,
        colors.text,
        0x8025,
        TextRole::Emphasis,
        dpi,
    );
    label_role(
        dc,
        [dx0 + inset, middle, dx1 - inset, dy1 - px(metrics::GRID)],
        texts.drop_hint,
        colors.secondary_text,
        0x8025,
        TextRole::Caption,
        dpi,
    );
    if let Some(notice) = notice {
        label_role(
            dc,
            geometry.notice,
            notice,
            colors.text,
            0x8024,
            TextRole::Caption,
            dpi,
        );
    }
    fill(dc, geometry.list, colors.panel);
    let [lx0, ly0, lx1, ly1] = geometry.list;
    fill(dc, [lx0, ly0, lx1, ly0 + border], colors.border);
    fill(dc, [lx0, ly1 - border, lx1, ly1], colors.border);
    fill(dc, [lx0, ly0, lx0 + border, ly1], colors.border);
    fill(dc, [lx1 - border, ly0, lx1, ly1], colors.border);
    if entries == 0 {
        label_role(
            dc,
            [lx0 + inset, ly0, lx1 - inset, ly1],
            texts.empty,
            colors.secondary_text,
            0x25,
            TextRole::Body,
            dpi,
        );
    }
}

#[repr(C)]
struct MeasureItem {
    kind: u32,
    control: u32,
    item: u32,
    width: u32,
    height: u32,
    data: usize,
}

pub fn measure(l: H, dpi: i32) -> bool {
    if l == 0 {
        return false;
    }
    // SAFETY: l is the live MEASUREITEMSTRUCT supplied by WM_MEASUREITEM.
    unsafe {
        let item = &mut *(l as *mut MeasureItem);
        if item.kind == 2 && item.control == LIST_ID as u32 {
            item.height = metrics::pixels(metrics::HOME_LIST_ITEM_HEIGHT, dpi).max(1) as u32;
            return true;
        }
    }
    false
}

fn face(state: u32, hover: bool) -> u32 {
    if state & 4 != 0 {
        3
    } else if state & 1 != 0 {
        2
    } else if hover {
        1
    } else {
        0
    }
}

fn document_icon(dc: H, x: i32, y: i32, dpi: i32, color: u32) {
    let px = |value| metrics::pixels(value, dpi);
    let points = [[2, 1], [9, 1], [14, 6], [14, 17], [2, 17], [2, 1]];
    let fold = [[9, 1], [9, 6], [14, 6]];
    let lines = [[5, 10], [11, 10], [5, 13], [11, 13]];
    // SAFETY: the paint DC is live. The borrowed stock pen and its color are restored.
    unsafe {
        let previous_color = SetDCPenColor(dc, color);
        let previous_pen = SelectObject(dc, GetStockObject(19));
        if previous_pen != 0 {
            for path in [&points[..], &fold, &lines[..2], &lines[2..]] {
                let mut mapped = [[0; 2]; 6];
                for (point, [dx, dy]) in mapped.iter_mut().zip(path) {
                    *point = [x + px(*dx), y + px(*dy)];
                }
                Polyline(dc, mapped.as_ptr(), path.len() as i32);
            }
            SelectObject(dc, previous_pen);
        }
        if previous_color != u32::MAX {
            SetDCPenColor(dc, previous_color);
        }
    }
}

fn draw_button(item: &DrawItem, colors: Palette, dpi: i32, english: bool) -> bool {
    let (open_label, remove_label, clear_label) = labels(english);
    let text = match item.control as usize {
        OPEN_ID => open_label,
        REMOVE_ID => remove_label,
        CLEAR_ID => clear_label,
        _ => return false,
    };
    let hot = toolbar::is_hot(item.window);
    let mode = face(item.state, hot);
    let primary = item.control as usize == OPEN_ID;
    let (background, foreground) = match mode {
        3 => (colors.surface, colors.secondary_text),
        2 => (colors.selection, colors.selection_text),
        0 if primary => (colors.accent, colors.accent_text),
        1 if primary => (colors.selection, colors.selection_text),
        1 => (colors.panel, colors.text),
        _ => (colors.surface, colors.text),
    };
    let rect = item.rect;
    fill(item.dc, rect, background);
    if mode != 0 || !primary {
        let border = metrics::pixels(1, dpi).max(1);
        fill(
            item.dc,
            [rect[0], rect[1], rect[2], rect[1] + border],
            colors.border,
        );
        fill(
            item.dc,
            [rect[0], rect[3] - border, rect[2], rect[3]],
            colors.border,
        );
        fill(
            item.dc,
            [rect[0], rect[1], rect[0] + border, rect[3]],
            colors.border,
        );
        fill(
            item.dc,
            [rect[2] - border, rect[1], rect[2], rect[3]],
            colors.border,
        );
    }
    if primary {
        let icon_space = metrics::pixels(28, dpi);
        let show_icon = rect[2] - rect[0] >= metrics::pixels(104, dpi);
        let left = if show_icon {
            document_icon(
                item.dc,
                rect[0] + metrics::pixels(14, dpi),
                (rect[1] + rect[3] - metrics::pixels(18, dpi)) / 2,
                dpi,
                foreground,
            );
            rect[0] + icon_space
        } else {
            rect[0]
        };
        label_role(
            item.dc,
            [left, rect[1], rect[2], rect[3]],
            text,
            foreground,
            0x8025,
            TextRole::Emphasis,
            dpi,
        );
    } else {
        label(item.dc, rect, text, foreground, 0x8025);
    }
    if item.state & 0x10 != 0 && item.state & 0x200 == 0 {
        let inset = metrics::pixels(metrics::GRID, dpi).max(2);
        let focus = [
            rect[0] + inset,
            rect[1] + inset,
            rect[2] - inset,
            rect[3] - inset,
        ];
        // SAFETY: the RECT and DC are valid during WM_DRAWITEM.
        unsafe {
            DrawFocusRect(item.dc, &focus);
        }
    }
    true
}

fn draw_list(item: &DrawItem, colors: Palette, dpi: i32) -> bool {
    if item.control as usize != LIST_ID {
        return false;
    }
    let rect = item.rect;
    let selected = item.state & 1 != 0;
    let background = if selected {
        colors.selection
    } else {
        colors.panel
    };
    let foreground = if selected {
        colors.selection_text
    } else {
        colors.text
    };
    fill(item.dc, rect, background);
    let px = |value| metrics::pixels(value, dpi);
    let inset = px(metrics::GRID * 3).max(2);
    let line_height = px(1).max(1);
    if !selected && rect[2] - rect[0] > 2 * inset {
        fill(
            item.dc,
            [
                rect[0] + inset,
                rect[3] - line_height,
                rect[2] - inset,
                rect[3],
            ],
            colors.surface,
        );
    }
    if selected {
        let bar = metrics::pixels(metrics::GRID, dpi).max(1);
        fill(
            item.dc,
            [rect[0], rect[1], rect[0] + bar, rect[3]],
            colors.selection_marker,
        );
    }
    let name = HOME.with(|cell| {
        cell.try_borrow().ok().and_then(|state| {
            state
                .items
                .get(item.item as usize)
                .map(|(_, name)| name.clone())
        })
    });
    if let Some(name) = name {
        let mut name_left = rect[0] + inset;
        if rect[2] - rect[0] >= px(72) {
            document_icon(
                item.dc,
                name_left,
                (rect[1] + rect[3] - px(18)) / 2,
                dpi,
                colors.secondary_text,
            );
            name_left += px(26);
        }
        label_role(
            item.dc,
            [name_left, rect[1], rect[2] - inset, rect[3]],
            &name,
            foreground,
            0x8024,
            TextRole::Body,
            dpi,
        );
    }
    if item.state & 0x10 != 0 && item.state & 0x200 == 0 {
        let focus = [rect[0] + 1, rect[1] + 1, rect[2] - 1, rect[3] - 1];
        // SAFETY: the RECT and DC are valid during WM_DRAWITEM.
        unsafe {
            DrawFocusRect(item.dc, &focus);
        }
    }
    true
}

pub fn draw(item: &DrawItem, colors: Palette, dpi: i32, english: bool) -> bool {
    if item.kind == 4 {
        draw_button(item, colors, dpi, english)
    } else if item.kind == 2 {
        draw_list(item, colors, dpi)
    } else if item.kind == 5 && item.control as usize == HEADING_ID {
        fill(item.dc, item.rect, colors.canvas);
        label_role(
            item.dc,
            item.rect,
            texts(english).recent,
            colors.text,
            0x8024,
            TextRole::Heading,
            dpi,
        );
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlaps(first: [i32; 4], second: [i32; 4]) -> bool {
        first[0] < second[2] && second[0] < first[2] && first[1] < second[3] && second[1] < first[3]
    }

    #[test]
    fn home_layout_stays_inside_canvas_and_does_not_overlap() {
        for dpi in [96, 120, 144, 192] {
            let scale = |value: i32| value * dpi / 96;
            for (width, height) in [
                (1024, 708),
                (510, 538),
                (430, 500),
                (1366, 768),
                (1920, 1080),
                (2560, 1440),
                (3440, 1440),
            ] {
                let canvas = [0, 0, scale(width), scale(height)];
                let geometry = layout(canvas, dpi, 40);
                let clickable = [
                    ("open", geometry.open),
                    ("list", geometry.list),
                    ("remove", geometry.remove),
                    ("clear", geometry.clear),
                ];
                for (name, rect) in clickable {
                    assert!(
                        rect[0] >= canvas[0]
                            && rect[1] >= canvas[1]
                            && rect[2] <= canvas[2]
                            && rect[3] <= canvas[3]
                            && rect[2] > rect[0]
                            && rect[3] > rect[1],
                        "{name} at {dpi} DPI {width}x{height}: {rect:?}"
                    );
                }
                for (index, (name, first)) in clickable.iter().enumerate() {
                    for (other_name, second) in &clickable[index + 1..] {
                        assert!(
                            !overlaps(*first, *second),
                            "{name} overlaps {other_name} at {dpi} DPI {width}x{height}"
                        );
                    }
                }
                let inner = list_inner(geometry.list, dpi);
                assert!(inner[2] > inner[0] && inner[3] > inner[1]);
            }
        }
    }

    #[test]
    fn wide_home_uses_two_columns_and_keeps_empty_history_compact() {
        for dpi in [96, 120, 144, 192] {
            let px = |value| metrics::pixels(value, dpi);
            let canvas = [0, 0, px(1366), px(768)];
            let empty = layout(canvas, dpi, 0);
            let populated = layout(canvas, dpi, 40);
            assert!(empty.drop[2] < empty.list[0]);
            assert_eq!(empty.list[3] - empty.list[1], px(52));
            assert!(populated.list[3] - populated.list[1] > px(52));
            assert_eq!(empty.remove[1], empty.remove[3]);
        }
    }

    #[test]
    fn recent_selection_follows_the_path_across_updates() {
        let entry = |name: &str| history::Entry {
            path: name.into(),
            last_opened: 0,
            page: 0,
            zoom: 0,
            size: 0,
            modified: 0,
        };
        let earlier = entry("first/report.pdf");
        let selected = entry("other/report.pdf");
        let items = [
            (earlier.path.clone(), earlier.name()),
            (selected.path.clone(), selected.name()),
        ];
        assert_eq!(
            selection_after_update(&items, 1, &[selected, earlier.clone()]),
            0
        );
        assert_eq!(selection_after_update(&items, 1, &[earlier]), -1);
        assert_eq!(selection_after_update(&items, -1, &[]), -1);
    }

    #[test]
    fn action_classification_handles_buttons_and_list_notifications() {
        assert_eq!(action(OPEN_ID, 1), Some(Action::OpenDialog));
        assert_eq!(action(REMOVE_ID, 1), Some(Action::RemoveSelected));
        assert_eq!(action(CLEAR_ID, 1), Some(Action::ClearRequested));
        assert_eq!(
            action(LIST_ID | (1 << 16), 1),
            Some(Action::SelectionChanged)
        );
        assert_eq!(action(LIST_ID | (2 << 16), 1), Some(Action::OpenSelected));
        assert_eq!(action(OPEN_ID, 0), None);
        assert_eq!(action(LIST_ID | (9 << 16), 1), None);
    }
}
