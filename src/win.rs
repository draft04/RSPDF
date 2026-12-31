//! Win32 ABI for the x64 prototype. Handles are pointer-sized opaque values.
use std::ffi::c_void;
pub type H = isize;
#[repr(C)]
pub struct FileIdInfo {
    pub volume_serial: u64,
    pub file_id: [u8; 16],
}
#[repr(C)]
pub struct FileIdentity {
    pub volume_serial: u64,
    pub file_id: [u8; 16],
}
#[repr(C)]
pub struct Class {
    pub style: u32,
    pub proc: unsafe extern "system" fn(H, u32, usize, H) -> H,
    pub extra: i32,
    pub win_extra: i32,
    pub instance: H,
    pub icon: H,
    pub cursor: H,
    pub background: H,
    pub menu: *const u16,
    pub name: *const u16,
}
#[repr(C)]
#[derive(Default)]
pub struct Msg {
    pub window: H,
    pub id: u32,
    pub w: usize,
    pub l: H,
    pub time: u32,
    pub point: [i32; 2],
    pub private: u32,
}
#[repr(C)]
#[derive(Default)]
pub struct Open {
    pub size: u32,
    pub owner: H,
    pub instance: H,
    pub filter: *const u16,
    pub custom: H,
    pub max_custom: u32,
    pub index: u32,
    pub file: *mut u16,
    pub max: u32,
    pub title: H,
    pub max_title: u32,
    pub dir: H,
    pub caption: H,
    pub flags: u32,
    pub offset: u16,
    pub ext: u16,
    pub default_ext: H,
    pub data: H,
    pub hook: H,
    pub template: H,
    pub reserved: H,
    pub dw: u32,
    pub flags_ex: u32,
}
#[link(name = "comdlg32")]
unsafe extern "system" {
    pub fn GetOpenFileNameW(o: *mut Open) -> i32;
}
#[link(name = "shell32")]
unsafe extern "system" {
    pub fn DragQueryFileW(h: H, i: u32, p: *mut u16, n: u32) -> u32;
    pub fn DragFinish(h: H);
}
#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn GetModuleHandleW(p: *const u16) -> H;
    pub fn GetFileInformationByHandleEx(
        hFile: H,
        fileInfoClass: u32,
        lpFileInformation: *mut u8,
        nSize: u32,
    ) -> i32;
}
#[link(name = "gdi32")]
unsafe extern "system" {
    pub fn StretchDIBits(
        dc: H,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        sx: i32,
        sy: i32,
        sw: i32,
        sh: i32,
        p: *const u8,
        info: *const i32,
        usage: u32,
        op: u32,
    ) -> i32;
    pub fn SetStretchBltMode(dc: H, mode: i32) -> i32;
}
#[link(name = "user32")]
unsafe extern "system" {
    pub fn RegisterClassW(c: *const Class) -> u16;
    pub fn SetCursor(cursor: H) -> H;
    pub fn IsIconic(window: H) -> i32;
    pub fn IsZoomed(window: H) -> i32;
    pub fn LoadCursorW(inst: H, id: *const u16) -> H;
    pub fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: H,
        menu: H,
        instance: H,
        param: *mut c_void,
    ) -> H;
    pub fn CreateMenu() -> H;
    pub fn AppendMenuW(m: H, flags: u32, id: usize, s: *const u16) -> i32;
    pub fn DefWindowProcW(h: H, id: u32, w: usize, l: H) -> H;
    pub fn GetMessageW(m: *mut Msg, h: H, min: u32, max: u32) -> i32;
    pub fn TranslateMessage(m: *const Msg) -> i32;
    pub fn DispatchMessageW(m: *const Msg) -> H;
    pub fn PostQuitMessage(code: i32);
    pub fn PostMessageW(h: H, id: u32, w: usize, l: H) -> i32;
    pub fn GetClientRect(h: H, r: *mut [i32; 4]) -> i32;
    pub fn ScreenToClient(h: H, point: *mut [i32; 2]) -> i32;
    pub fn BeginPaint(h: H, p: *mut [u64; 9]) -> H;
    pub fn EndPaint(h: H, p: *const [u64; 9]) -> i32;
    pub fn FillRect(dc: H, r: *const [i32; 4], brush: H) -> i32;
    pub fn SetWindowTextW(h: H, s: *const u16) -> i32;
    pub fn InvalidateRect(h: H, r: *const [i32; 4], erase: i32) -> i32;
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<Open>() == 152);
    assert!(size_of::<Class>() == 72);
    assert!(size_of::<Msg>() == 48);
};

#[link(name = "gdi32")]
unsafe extern "system" {
    pub fn SaveDC(dc: H) -> i32;
    pub fn RestoreDC(dc: H, saved: i32) -> i32;
    pub fn GetClipBox(dc: H, rect: *mut [i32; 4]) -> i32;
    pub fn SetDIBitsToDevice(
        dc: H,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        src_x: i32,
        src_y: i32,
        first_scan: u32,
        scans: u32,
        bits: *const u8,
        info: *const i32,
        usage: u32,
    ) -> i32;
    pub fn IntersectClipRect(dc: H, left: i32, top: i32, right: i32, bottom: i32) -> i32;
    pub fn SetBkMode(dc: H, mode: i32) -> i32;
    pub fn SetTextColor(dc: H, color: u32) -> u32;
    pub fn SelectObject(dc: H, object: H) -> H;
    pub fn GetStockObject(index: i32) -> H;
    pub fn CreatePen(style: i32, width: i32, color: u32) -> H;
    pub fn RoundRect(dc: H, left: i32, top: i32, right: i32, bottom: i32, w: i32, h: i32) -> i32;
    pub fn MoveToEx(dc: H, x: i32, y: i32, old: *mut [i32; 2]) -> i32;
    pub fn LineTo(dc: H, x: i32, y: i32) -> i32;
    pub fn Rectangle(dc: H, left: i32, top: i32, right: i32, bottom: i32) -> i32;
    pub fn Ellipse(dc: H, left: i32, top: i32, right: i32, bottom: i32) -> i32;
}
#[link(name = "user32")]
unsafe extern "system" {
    pub fn DrawTextW(dc: H, text: *const u16, count: i32, rect: *mut [i32; 4], flags: u32) -> i32;
    pub fn GetDpiForWindow(window: H) -> u32;
    pub fn MoveWindow(window: H, x: i32, y: i32, w: i32, h: i32, repaint: i32) -> i32;
    pub fn ShowWindow(window: H, command: i32) -> i32;
    pub fn SendMessageW(window: H, msg: u32, w: usize, l: H) -> H;
    pub fn CreatePopupMenu() -> H;
    pub fn GetKeyState(key: i32) -> i16;
    pub fn IsDialogMessageW(window: H, msg: *mut Msg) -> i32;
}
#[link(name = "user32")]
unsafe extern "system" {}

pub const APP_ICON_ID: usize = 1;

pub fn app_icon() -> H {
    // SAFETY: this is a shared icon from the current executable.
    unsafe {
        LoadIconW(
            GetModuleHandleW(std::ptr::null()),
            APP_ICON_ID as *const u16,
        )
    }
}

pub fn app_small_icon() -> H {
    static SMALL: std::sync::OnceLock<H> = std::sync::OnceLock::new();
    // SAFETY: LR_SHARED leaves icon ownership with Windows.
    *SMALL.get_or_init(|| unsafe {
        LoadImageW(
            GetModuleHandleW(std::ptr::null()),
            APP_ICON_ID as *const u16,
            1,
            GetSystemMetrics(49),
            GetSystemMetrics(50),
            0x8000,
        )
    })
}

pub fn set_app_icons(window: H) {
    let small = app_small_icon();
    let icon = app_icon();
    // SAFETY: the window is live, and both icons are shared.
    unsafe {
        if icon != 0 {
            SendMessageW(window, 0x0080, 1, icon);
        }
        if small != 0 {
            SendMessageW(window, 0x0080, 0, small);
        }
    }
}

/// # Safety
/// The class must be registered, and creation data must outlive its WM_CREATE.
pub unsafe fn app_popup(
    owner: H,
    class: &str,
    title: &str,
    style: u32,
    bounds: [i32; 4],
    creation: *mut std::ffi::c_void,
) -> H {
    let class = crate::wide(class);
    let base = title.trim_end_matches(" — RSPDF");
    let full = if base.ends_with("RSPDF") {
        base.to_string()
    } else {
        format!("{base} — RSPDF")
    };
    let title = crate::wide(&full);
    // SAFETY: the owned window uses a normal caption so Windows shows its
    // icon. The UTF-16 strings remain live throughout synchronous creation.
    let window = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            style,
            bounds[0],
            bounds[1],
            bounds[2],
            bounds[3],
            owner,
            0,
            GetModuleHandleW(std::ptr::null()),
            creation,
        )
    };
    if window != 0 {
        set_app_icons(window);
    }
    window
}

pub fn app_error(message: &str) {
    #[repr(C)]
    struct Params {
        size: u32,
        owner: H,
        instance: H,
        text: *const u16,
        caption: *const u16,
        style: u32,
        icon: *const u16,
        help: usize,
        callback: usize,
        language: u32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxIndirectW(params: *const Params) -> i32;
    }
    let text = crate::wide(message);
    let caption = crate::wide("Error — RSPDF");
    // SAFETY: the parameter block and strings live until the modal box returns.
    unsafe {
        MessageBoxIndirectW(&Params {
            size: std::mem::size_of::<Params>() as u32,
            owner: 0,
            instance: GetModuleHandleW(std::ptr::null()),
            text: text.as_ptr(),
            caption: caption.as_ptr(),
            style: 0x80, // MB_USERICON
            icon: APP_ICON_ID as *const u16,
            help: 0,
            callback: 0,
            language: 0,
        });
    }
}

#[link(name = "user32")]
unsafe extern "system" {
    pub fn DestroyIcon(icon: H) -> i32;
    pub fn LoadIconW(instance: H, name: *const u16) -> H;
    pub fn LoadImageW(instance: H, name: *const u16, kind: u32, cx: i32, cy: i32, flags: u32) -> H;
    pub fn GetSystemMetrics(index: i32) -> i32;
    pub fn DrawIconEx(
        dc: H,
        x: i32,
        y: i32,
        icon: H,
        width: i32,
        height: i32,
        step: u32,
        brush: H,
        flags: u32,
    ) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    pub fn IsWindowVisible(window: H) -> i32;
    pub fn UpdateWindow(window: H) -> i32;
    pub fn DestroyWindow(window: H) -> i32;
    pub fn DestroyMenu(menu: H) -> i32;
    pub fn GetMenu(window: H) -> H;
    pub fn CheckMenuItem(menu: H, id: u32, flags: u32) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    pub fn SetForegroundWindow(window: H) -> i32;
    pub fn GetWindowRect(window: H, rect: *mut [i32; 4]) -> i32;
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct LogFont {
    pub height: i32,
    pub width: i32,
    pub escapement: i32,
    pub orientation: i32,
    pub weight: i32,
    pub italic: u8,
    pub underline: u8,
    pub strike_out: u8,
    pub char_set: u8,
    pub out_precision: u8,
    pub clip_precision: u8,
    pub quality: u8,
    pub pitch_and_family: u8,
    pub face_name: [u16; 32],
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<LogFont>() == 92);
};

#[link(name = "gdi32")]
unsafe extern "system" {
    pub fn CreateFontIndirectW(font: *const LogFont) -> H;
    pub fn DeleteObject(object: H) -> i32;
    pub fn GetObjectW(object: H, size: i32, buffer: *mut c_void) -> i32;
}

#[repr(C)]
pub struct DrawItem {
    pub kind: u32,
    pub control: u32,
    pub item: u32,
    pub action: u32,
    pub state: u32,
    pub window: H,
    pub dc: H,
    pub rect: [i32; 4],
    pub data: usize,
}

#[repr(C)]
pub struct MouseTrack {
    pub size: u32,
    pub flags: u32,
    pub window: H,
    pub hover_time: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    pub fn EnableWindow(window: H, enable: i32) -> i32;
    pub fn IsWindowEnabled(window: H) -> i32;
    pub fn GetFocus() -> H;
    pub fn IsChild(parent: H, child: H) -> i32;
    pub fn SetFocus(window: H) -> H;
    pub fn DrawFocusRect(dc: H, rect: *const [i32; 4]) -> i32;
    pub fn GetSysColor(index: i32) -> u32;
    pub fn SystemParametersInfoW(action: u32, param: u32, data: *mut c_void, flags: u32) -> i32;
    pub fn TrackMouseEvent(event: *mut MouseTrack) -> i32;
}
#[link(name = "gdi32")]
unsafe extern "system" {
    pub fn Polyline(dc: H, points: *const [i32; 2], count: i32) -> i32;
}
#[link(name = "user32")]
unsafe extern "system" {
    pub fn GetWindowLongPtrW(window: H, index: i32) -> H;
    pub fn SetWindowLongPtrW(window: H, index: i32, value: H) -> H;
    pub fn CallWindowProcW(proc: H, window: H, message: u32, w: usize, l: H) -> H;
    pub fn SetPropW(window: H, name: *const u16, data: H) -> i32;
    pub fn GetPropW(window: H, name: *const u16) -> H;
    pub fn RemovePropW(window: H, name: *const u16) -> H;
}
#[link(name = "comctl32")]
unsafe extern "system" {
    pub fn InitCommonControlsEx(info: *const [u32; 2]) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    pub fn SetDCBrushColor(dc: H, color: u32) -> u32;
    pub fn SetBkColor(dc: H, color: u32) -> u32;
    pub fn SetDCPenColor(dc: H, color: u32) -> u32;
}
#[link(name = "user32")]
unsafe extern "system" {
    pub fn CheckMenuRadioItem(menu: H, first: u32, last: u32, check: u32, flags: u32) -> i32;
    pub fn RedrawWindow(window: H, rect: *const [i32; 4], region: H, flags: u32) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    pub fn GetWindowTextW(window: H, buffer: *mut u16, max: i32) -> i32;
    pub fn SetCapture(window: H) -> H;
    pub fn ReleaseCapture() -> i32;
    pub fn OpenClipboard(owner: H) -> i32;
    pub fn EmptyClipboard() -> i32;
    pub fn SetClipboardData(format: u32, memory: H) -> H;
    pub fn CloseClipboard() -> i32;
}
#[link(name = "comdlg32")]
unsafe extern "system" {
    pub fn GetSaveFileNameW(o: *mut Open) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
    pub fn GlobalLock(memory: *mut c_void) -> *mut c_void;
    pub fn GlobalUnlock(memory: *mut c_void) -> i32;
    pub fn GlobalFree(memory: *mut c_void) -> *mut c_void;
}
#[repr(C)]
pub struct BitmapInfoHeader {
    pub size: u32,
    pub width: i32,
    pub height: i32,
    pub planes: u16,
    pub bit_count: u16,
    pub compression: u32,
    pub size_image: u32,
    pub x_pels: i32,
    pub y_pels: i32,
    pub clr_used: u32,
    pub clr_important: u32,
}
#[repr(C)]
pub struct BitmapInfo {
    pub header: BitmapInfoHeader,
    pub colors: [u32; 3],
}
#[link(name = "gdi32")]
unsafe extern "system" {
    pub fn CreateCompatibleDC(dc: H) -> H;
    pub fn DeleteDC(dc: H) -> i32;
    pub fn CreateSolidBrush(color: u32) -> H;
    pub fn BitBlt(
        destination: H,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        source: H,
        source_x: i32,
        source_y: i32,
        operation: u32,
    ) -> i32;
    pub fn CreateDIBSection(
        dc: H,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: H,
        offset: u32,
    ) -> H;
}

/// Owns the memory DC and bitmap used to compose one reader window.
pub struct PaintBuffer {
    dc: H,
    bitmap: H,
    previous: H,
    size: (i32, i32),
}

impl PaintBuffer {
    /// Reuses the buffer at the same client size and bounds its memory at 32 MiB.
    pub fn resize(buffer: &mut Option<Self>, dc: H, width: i32, height: i32) {
        const MAX_PIXELS: i64 = 8 * 1024 * 1024;
        if buffer.as_ref().is_some_and(|b| b.size == (width, height)) {
            return;
        }
        *buffer = None;
        if width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > MAX_PIXELS {
            return;
        }
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                size: size_of::<BitmapInfoHeader>() as u32,
                width,
                height: -height,
                planes: 1,
                bit_count: 32,
                compression: 0,
                size_image: 0,
                x_pels: 0,
                y_pels: 0,
                clr_used: 0,
                clr_important: 0,
            },
            colors: [0; 3],
        };
        // SAFETY: the destination is a live painting DC and the memory DC and bitmap stay owned
        // by the buffer. The output bits are exclusively accessed through GDI.
        unsafe {
            let memory = CreateCompatibleDC(dc);
            if memory == 0 {
                return;
            }
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(memory, &info, 0, &mut bits, 0, 0);
            if bitmap == 0 {
                DeleteDC(memory);
                return;
            }
            let previous = SelectObject(memory, bitmap);
            if previous == 0 || previous == -1 {
                DeleteObject(bitmap);
                DeleteDC(memory);
                return;
            }
            *buffer = Some(Self {
                dc: memory,
                bitmap,
                previous,
                size: (width, height),
            });
        }
    }

    /// Composes the invalidated rectangle before copying it to the window's paint DC.
    pub fn present(&self, dc: H, rect: [i32; 4], compose: impl FnOnce(H) -> bool) -> Option<bool> {
        let [left, top, right, bottom] = rect;
        // SAFETY: the buffer owns its DC and selected bitmap. The destination is live for the
        // caller's paint session, with clipping for child windows and the exact update region.
        unsafe {
            let saved = SaveDC(self.dc);
            if saved == 0 {
                return None;
            }
            if IntersectClipRect(self.dc, left, top, right, bottom) == 0 {
                RestoreDC(self.dc, saved);
                return None;
            }
            let painted = compose(self.dc);
            RestoreDC(self.dc, saved);
            const SRCCOPY: u32 = 0x00cc_0020;
            (BitBlt(
                dc,
                left,
                top,
                right - left,
                bottom - top,
                self.dc,
                left,
                top,
                SRCCOPY,
            ) != 0)
                .then_some(painted)
        }
    }
}

impl Drop for PaintBuffer {
    fn drop(&mut self) {
        // SAFETY: restore the stock bitmap before deleting the owned bitmap and memory DC.
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

#[link(name = "msimg32")]
unsafe extern "system" {
    pub fn AlphaBlend(
        dest: H,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        source: H,
        sx: i32,
        sy: i32,
        sw: i32,
        sh: i32,
        blend: u32,
    ) -> i32;
}

use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

pub fn file_identity(path: &Path) -> Option<FileIdentity> {
    let file = File::open(path).ok()?;
    let handle = file.as_raw_handle() as H;
    let mut info = FileIdInfo {
        volume_serial: 0,
        file_id: [0; 16],
    };
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            18, // FileIdInfo class
            &mut info as *mut _ as *mut u8,
            std::mem::size_of::<FileIdInfo>() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(FileIdentity {
        volume_serial: info.volume_serial,
        file_id: info.file_id,
    })
}

pub fn same_file_identity(first: &Path, second: &Path) -> bool {
    match (file_identity(first), file_identity(second)) {
        (Some(a), Some(b)) => a.volume_serial == b.volume_serial && a.file_id == b.file_id,
        _ => false,
    }
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        string: *const u16,
        revision: u32,
        descriptor: *mut *mut c_void,
        size: *mut u32,
    ) -> i32;
    fn GetSecurityDescriptorDacl(
        descriptor: *const c_void,
        present: *mut i32,
        dacl: *mut *mut c_void,
        defaulted: *mut i32,
    ) -> i32;
    fn SetNamedSecurityInfoW(
        name: *mut u16,
        kind: u32,
        info: u32,
        owner: *mut c_void,
        group: *mut c_void,
        dacl: *mut c_void,
        sacl: *mut c_void,
    ) -> u32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
}

/// Restricts a directory DACL to its owner, SYSTEM and Administrators,
/// blocking inheritance so other local users cannot read edit snapshots.
pub fn restrict_directory(path: &Path) -> Result<(), String> {
    // SDDL: protected DACL, full control (object inherit + container inherit)
    // for owner rights, SYSTEM and Administrators.
    fn to_wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let sddl = to_wide("D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
    let mut descriptor: *mut c_void = std::ptr::null_mut();
    // SAFETY: SDDL and out pointers are valid for the call.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err("Cannot build snapshot security descriptor".into());
        }
        let mut present = 0;
        let mut dacl: *mut c_void = std::ptr::null_mut();
        let mut defaulted = 0;
        if GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) == 0
            || present == 0
        {
            LocalFree(descriptor);
            return Err("Cannot read snapshot DACL".into());
        }
        let mut name = to_wide(&path.to_string_lossy());
        // SE_FILE_OBJECT = 1; PROTECTED_DACL_SECURITY_INFORMATION (0x80000000)
        // | DACL_SECURITY_INFORMATION (4) removes inherited ACEs.
        let status = SetNamedSecurityInfoW(
            name.as_mut_ptr(),
            1,
            0x8000_0004,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null_mut(),
        );
        LocalFree(descriptor);
        if status != 0 {
            return Err(format!("Cannot restrict snapshot folder (error {status})"));
        }
    }
    Ok(())
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MonitorInfo {
    pub cb_size: u32,
    pub monitor: [i32; 4],
    pub work: [i32; 4],
    pub flags: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    pub fn GetDpiForSystem() -> u32;
    pub fn GetDesktopWindow() -> H;
    pub fn AdjustWindowRectExForDpi(
        rect: *mut [i32; 4],
        style: u32,
        menu: i32,
        ex_style: u32,
        dpi: u32,
    ) -> i32;
    pub fn MonitorFromWindow(window: H, flags: u32) -> H;
    pub fn GetMonitorInfoW(monitor: H, info: *mut MonitorInfo) -> i32;
    pub fn SetWindowPos(window: H, after: H, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
    fn GetWindow(window: H, command: u32) -> H;
}

/// Adopt a system-suggested outer rectangle and scale the owned control bounds once.
pub fn resize_tool_for_dpi(window: H, [left, top, right, bottom]: [i32; 4], old: i32, next: i32) {
    let scale =
        |value: i32| (f64::from(value) * f64::from(next) / f64::from(old.max(1))).round() as i32;
    // SAFETY: tool handlers call this with their live HWND. Only its direct children are moved.
    unsafe {
        SetWindowPos(window, 0, left, top, right - left, bottom - top, 0x14);
        if old != next {
            let mut child = GetWindow(window, 5);
            while child != 0 {
                let mut rect = [0; 4];
                if GetWindowRect(child, &mut rect) != 0 {
                    let mut origin = [rect[0], rect[1]];
                    if ScreenToClient(window, &mut origin) != 0 {
                        SetWindowPos(
                            child,
                            0,
                            scale(origin[0]),
                            scale(origin[1]),
                            scale(rect[2] - rect[0]),
                            scale(rect[3] - rect[1]),
                            0x14,
                        );
                    }
                }
                child = GetWindow(child, 2);
            }
        }
        InvalidateRect(window, std::ptr::null(), 0);
    }
}

/// DPI of a live window, or the system DPI when no window is available.
pub fn dpi_of(window: H) -> i32 {
    // SAFETY: GetDpiForWindow/GetDpiForSystem are pure queries.
    let dpi = unsafe {
        if window != 0 {
            GetDpiForWindow(window)
        } else {
            GetDpiForSystem()
        }
    };
    dpi.max(96) as i32
}

/// Converts a logical (96 DPI) size to physical pixels.
pub fn dip(dpi: i32, value: i32) -> i32 {
    crate::design::metrics::pixels(value, dpi.max(crate::design::metrics::BASE_DPI))
}

/// Outer window size for a desired client size in logical units, including the frame.
pub fn outer_size(
    style: u32,
    ex_style: u32,
    dpi: i32,
    client_w_dip: i32,
    client_h_dip: i32,
) -> (i32, i32) {
    let mut rect = [0, 0, dip(dpi, client_w_dip), dip(dpi, client_h_dip)];
    // SAFETY: rect is a valid RECT and the style values are caller-provided constants.
    unsafe {
        AdjustWindowRectExForDpi(&mut rect, style, 0, ex_style, dpi.max(96) as u32);
    }
    (rect[2] - rect[0], rect[3] - rect[1])
}

/// Computes an initial window rectangle in physical pixels from a logical client size.
/// The result is clamped to the monitor work area and kept on screen; `anchor` is the
/// desired outer top-left corner, or `None` to centre the window on the work area.
pub fn fit_window(
    owner: H,
    style: u32,
    ex_style: u32,
    client_w_dip: i32,
    client_h_dip: i32,
    anchor: Option<(i32, i32)>,
) -> [i32; 4] {
    let dpi = dpi_of(owner);
    let (mut w, mut h) = outer_size(style, ex_style, dpi, client_w_dip, client_h_dip);
    let monitor = {
        // SAFETY: window handles are optional; flags select primary or nearest monitor.
        unsafe {
            if owner != 0 {
                MonitorFromWindow(owner, 2)
            } else {
                MonitorFromWindow(GetDesktopWindow(), 1)
            }
        }
    };
    let mut info = MonitorInfo {
        cb_size: std::mem::size_of::<MonitorInfo>() as u32,
        ..Default::default()
    };
    // SAFETY: info is a valid MONITORINFO for the call.
    let work = if monitor != 0 && unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
        info.work
    } else {
        [0, 0, 1920, 1080]
    };
    let work_w = (work[2] - work[0]).max(1);
    let work_h = (work[3] - work[1]).max(1);
    w = w.min(work_w);
    h = h.min(work_h);
    let (mut x, mut y) =
        anchor.unwrap_or_else(|| (work[0] + (work_w - w) / 2, work[1] + (work_h - h) / 2));
    x = x.clamp(work[0], work[2] - w);
    y = y.clamp(work[1], work[3] - h);
    [x, y, w, h]
}
