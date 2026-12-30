use crate::{design::Palette, wide, win::*};
use std::{
    ffi::c_void,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    ptr::null_mut,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Preference {
    Light,
    Dark,
    #[default]
    System,
}

impl Preference {
    pub const COMMANDS: [usize; 3] = [30, 31, 32];

    pub fn from_command(command: usize) -> Option<Self> {
        match command {
            30 => Some(Self::Light),
            31 => Some(Self::Dark),
            32 => Some(Self::System),
            _ => None,
        }
    }

    pub fn command(self) -> u32 {
        match self {
            Self::Light => 30,
            Self::Dark => 31,
            Self::System => 32,
        }
    }

    fn encoded(self) -> &'static [u8] {
        match self {
            Self::Light => b"rspdf-theme-v1=light\n",
            Self::Dark => b"rspdf-theme-v1=dark\n",
            Self::System => b"rspdf-theme-v1=system\n",
        }
    }

    pub fn location(enabled: bool) -> Option<PathBuf> {
        if !enabled {
            return None;
        }
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        base.is_absolute()
            .then(|| base.join("RSPDF").join("theme.conf"))
    }

    pub fn read(path: &Path) -> Self {
        let mut content = Vec::new();
        if File::open(path)
            .and_then(|file| file.take(64).read_to_end(&mut content))
            .is_err()
        {
            return Self::System;
        }
        [Self::Light, Self::Dark, Self::System]
            .into_iter()
            .find(|value| value.encoded() == content)
            .unwrap_or_default()
    }

    pub fn write(self, path: &Path) -> io::Result<()> {
        write_preference(path, self.encoded())
    }
}

pub(crate) fn write_preference(path: &Path, encoded: &[u8]) -> io::Result<()> {
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(directory)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = path.with_extension(format!("{}.{stamp}.tmp", std::process::id()));
    let mut file = File::create_new(&temporary)?;
    let written = file.write_all(encoded).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Effective {
    #[default]
    Light,
    Dark,
    HighContrast,
}

pub fn resolve(preference: Preference, system_dark: bool, contrast: bool) -> Effective {
    if contrast {
        return Effective::HighContrast;
    }
    match preference {
        Preference::Dark => Effective::Dark,
        Preference::System if system_dark => Effective::Dark,
        _ => Effective::Light,
    }
}

#[repr(C)]
struct HighContrast {
    size: u32,
    flags: u32,
    scheme: *mut u16,
}

pub fn current(preference: Preference) -> (Effective, Palette) {
    let mut high = HighContrast {
        size: size_of::<HighContrast>() as u32,
        flags: 0,
        scheme: null_mut(),
    };
    // SAFETY: SPI_GETHIGHCONTRAST writes this Win32 structure.
    let contrast = unsafe {
        SystemParametersInfoW(0x42, high.size, (&mut high as *mut HighContrast).cast(), 0) != 0
            && high.flags & 1 != 0
    };
    let effective = resolve(
        preference,
        !contrast && preference == Preference::System && system_dark().unwrap_or(false),
        contrast,
    );
    let palette = match effective {
        Effective::Light => Palette::LIGHT,
        Effective::Dark => Palette::DARK,
        Effective::HighContrast => {
            // SAFETY: GetSysColor returns values from the current Windows palette.
            unsafe {
                let window = GetSysColor(5);
                let text = GetSysColor(8);
                Palette {
                    surface: window,
                    panel: window,
                    canvas: window,
                    text,
                    secondary_text: text,
                    accent: GetSysColor(13),
                    accent_text: GetSysColor(14),
                    selection: GetSysColor(13),
                    selection_text: GetSysColor(14),
                    selection_marker: GetSysColor(14),
                    search_match: GetSysColor(13),
                    search_active: GetSysColor(14),
                    border: text,
                }
            }
        }
    };
    (effective, palette)
}

pub(crate) struct SystemDll(*mut c_void);
impl SystemDll {
    pub(crate) fn load(name: &str) -> Option<Self> {
        // SAFETY: restrict dependency discovery to System32 and pass a terminated name.
        let module = unsafe { LoadLibraryExW(wide(name).as_ptr(), 0, 0x800) };
        (!module.is_null()).then_some(Self(module))
    }

    pub(crate) fn address(&self, name: &std::ffi::CStr) -> *const c_void {
        // SAFETY: the owned module is live and the export name is terminated.
        unsafe { GetProcAddress(self.0, name.as_ptr().cast()) }
    }
}
impl Drop for SystemDll {
    fn drop(&mut self) {
        // SAFETY: this guard owns one LoadLibrary reference.
        unsafe {
            FreeLibrary(self.0);
        }
    }
}
macro_rules! api {
    ($module:expr,$name:literal,$signature:ty) => {{
        // SAFETY: exports are matched by their documented names and ABI.
        let address = $module
            .address(std::ffi::CStr::from_bytes_with_nul(concat!($name, "\0").as_bytes()).ok()?);
        if address.is_null() {
            return None;
        }
        unsafe { std::mem::transmute::<*const std::ffi::c_void, $signature>(address) }
    }};
}

pub(crate) use api as system_api;

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);
const UI_SETTINGS_3: Guid = Guid(
    0x03021be4,
    0x5254,
    0x4781,
    [0x81, 0x94, 0x51, 0x68, 0xf7, 0xd0, 0x6d, 0x7b],
);

#[repr(C)]
#[derive(Default)]
struct Color {
    a: u8,
    r: u8,
    g: u8,
    b: u8,
}

#[repr(C)]
struct InspectableVtable {
    query: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    inspectable: [usize; 3],
}

#[repr(C)]
struct SettingsVtable {
    base: InspectableVtable,
    color: unsafe extern "system" fn(*mut c_void, i32, *mut Color) -> i32,
}

// UISettings.GetColorValue(Foreground), Microsoft Win32 theme guidance.
pub fn system_dark() -> Option<bool> {
    let dll = SystemDll::load("combase.dll")?;
    let initialize = api!(dll, "RoInitialize", unsafe extern "system" fn(u32) -> i32);
    let uninitialize = api!(dll, "RoUninitialize", unsafe extern "system" fn());
    let create_string = api!(
        dll,
        "WindowsCreateString",
        unsafe extern "system" fn(*const u16, u32, *mut *mut c_void) -> i32
    );
    let delete_string = api!(
        dll,
        "WindowsDeleteString",
        unsafe extern "system" fn(*mut c_void) -> i32
    );
    let activate = api!(
        dll,
        "RoActivateInstance",
        unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32
    );
    let name = wide("Windows.UI.ViewManagement.UISettings");
    // SAFETY: each success path releases HSTRING and COM references before uninitializing
    // this thread and unloading the module. Vtables match the official metadata.
    unsafe {
        if initialize(0) < 0 {
            return None;
        }
        let result = (|| {
            let mut class = null_mut();
            if create_string(name.as_ptr(), (name.len() - 1) as u32, &mut class) < 0 {
                return None;
            }
            let mut object = null_mut();
            let activated = activate(class, &mut object);
            delete_string(class);
            if activated < 0 || object.is_null() {
                return None;
            }
            let base = &**(object as *const *const InspectableVtable);
            let mut settings = null_mut();
            let queried = (base.query)(object, &UI_SETTINGS_3, &mut settings);
            (base.release)(object);
            if queried < 0 || settings.is_null() {
                return None;
            }
            let vtable = &**(settings as *const *const SettingsVtable);
            let mut foreground = Color::default();
            let status = (vtable.color)(settings, 1, &mut foreground);
            (vtable.base.release)(settings);
            let brightness =
                5 * u32::from(foreground.g) + 2 * u32::from(foreground.r) + u32::from(foreground.b);
            (status >= 0).then_some(brightness > 8 * 128)
        })();
        uninitialize();
        result
    }
}

pub fn caption(window: H, effective: Effective, palette: Palette) {
    fn update(window: H, effective: Effective, palette: Palette) -> Option<()> {
        let dll = SystemDll::load("dwmapi.dll")?;
        let attribute = api!(
            dll,
            "DwmSetWindowAttribute",
            unsafe extern "system" fn(H, u32, *const c_void, u32) -> i32
        );
        let dark = u32::from(effective == Effective::Dark);
        let (background, text) = if dark == 1 {
            (palette.surface, palette.text)
        } else {
            (u32::MAX, u32::MAX)
        };
        // SAFETY: these documented attributes consume one four-byte value per call.
        // Unsupported attributes return an HRESULT and leave the native frame in place.
        unsafe {
            for (kind, value) in [(20, dark), (35, background), (36, text)] {
                attribute(window, kind, (&value as *const u32).cast(), 4);
            }
        }
        Some(())
    }
    let _ = update(window, effective, palette);
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: H, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
}

pub fn tooltip(window: H, palette: Palette) {
    fn style(window: H) -> Option<()> {
        let dll = SystemDll::load("uxtheme.dll")?;
        let apply = api!(
            dll,
            "SetWindowTheme",
            unsafe extern "system" fn(H, *const u16, *const u16) -> i32
        );
        // SAFETY: empty terminated strings opt this control out of themed painting.
        unsafe {
            apply(window, [0u16].as_ptr(), [0u16].as_ptr());
        }
        Some(())
    }
    if window != 0 {
        let _ = style(window);
        // SAFETY: the messages use scalar COLORREF values.
        unsafe {
            SendMessageW(window, 0x413, palette.panel as usize, 0);
            SendMessageW(window, 0x414, palette.text as usize, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_follows_changes_and_contrast_wins() {
        assert_eq!(resolve(Preference::System, false, false), Effective::Light);
        assert_eq!(resolve(Preference::System, true, false), Effective::Dark);
        assert_eq!(resolve(Preference::Light, true, false), Effective::Light);
        assert_eq!(resolve(Preference::Dark, false, false), Effective::Dark);
        for selection in [Preference::Light, Preference::Dark, Preference::System] {
            assert_eq!(resolve(selection, true, true), Effective::HighContrast);
        }
    }

    #[test]
    fn preference_round_trip_and_invalid_recovery() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let folder =
            std::env::temp_dir().join(format!("rspdf-theme-test-{}-{nonce}", std::process::id()));
        let path = folder.join("theme.conf");
        assert_eq!(Preference::read(&path), Preference::System);
        for mode in [Preference::Dark, Preference::Light, Preference::System] {
            mode.write(&path).unwrap();
            assert_eq!(Preference::read(&path), mode);
        }
        fs::write(&path, b"rspdf-theme-v2=dark\n").unwrap();
        assert_eq!(Preference::read(&path), Preference::System);
        fs::write(&path, b"rspdf-theme-v1=dark\ntrailing").unwrap();
        assert_eq!(Preference::read(&path), Preference::System);
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&folder).unwrap();
        assert_eq!(Preference::location(false), None);
    }
}
