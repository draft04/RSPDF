use crate::{design::metrics, history::sanitize_zoom, theme::write_preference, win::*};
use serde::{Deserialize, Serialize};
use std::{fs::File, io::Read, path::Path};

pub const RAIL_MIN: i32 = 132;
pub const RAIL_MAX: i32 = 320;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct ViewPreferences {
    pub window: Option<WindowState>,
    pub zoom: i32,
    pub rail_collapsed: bool,
    pub rail_width: i32,
}

impl Default for ViewPreferences {
    fn default() -> Self {
        Self {
            window: None,
            zoom: 0,
            rail_collapsed: false,
            rail_width: metrics::PANEL_WIDTH,
        }
    }
}

impl ViewPreferences {
    pub fn read(path: &Path) -> Self {
        let mut bytes = Vec::new();
        if File::open(path)
            .and_then(|file| file.take(2048).read_to_end(&mut bytes))
            .is_err()
        {
            return Self::default();
        }
        let mut value: Self = serde_json::from_slice(&bytes).unwrap_or_default();
        value.zoom = sanitize_zoom(value.zoom);
        value.rail_width = value.rail_width.clamp(RAIL_MIN, RAIL_MAX);
        value.window = value.window.filter(WindowState::valid);
        value
    }

    pub fn write(self, path: &Path) -> std::io::Result<()> {
        write_preference(path, &serde_json::to_vec(&self)?)
    }
}

#[repr(C)]
#[derive(Default)]
struct Placement {
    size: u32,
    flags: u32,
    show: u32,
    min: [i32; 2],
    max: [i32; 2],
    normal: [i32; 4],
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetWindowPlacement(window: H, placement: *mut Placement) -> i32;
    fn MonitorFromRect(rect: *const [i32; 4], flags: u32) -> H;
    fn EnumDisplayMonitors(
        dc: H,
        clip: *const [i32; 4],
        callback: unsafe extern "system" fn(H, H, *const [i32; 4], H) -> i32,
        data: H,
    ) -> i32;
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct WindowState {
    // Physical screen coordinates and the associated monitor work area.
    normal: [i32; 4],
    work: [i32; 4],
    dpi: i32,
    pub maximized: bool,
    #[serde(default)]
    monitor: [u16; 32],
}

#[repr(C)]
#[derive(Default)]
struct MonitorDetails {
    info: MonitorInfo,
    device: [u16; 32],
}

fn monitor_info(monitor: H) -> Option<MonitorDetails> {
    let mut details = MonitorDetails::default();
    details.info.cb_size = std::mem::size_of::<MonitorDetails>() as u32;
    // SAFETY: the monitor is obtained from User32 and info is writable.
    (monitor != 0 && unsafe { GetMonitorInfoW(monitor, (&raw mut details).cast()) } != 0)
        .then_some(details)
}

unsafe extern "system" fn match_monitor(monitor: H, _: H, _: *const [i32; 4], data: H) -> i32 {
    // SAFETY: EnumDisplayMonitors invokes this synchronously with a live search tuple.
    let (name, found) = unsafe { &mut *(data as *mut ([u16; 32], H)) };
    if monitor_info(monitor).is_some_and(|details| details.device == *name) {
        *found = monitor;
        return 0;
    }
    1
}

impl WindowState {
    fn valid(&self) -> bool {
        let rect = |r: [i32; 4]| {
            r.iter().all(|&v| (-100_000..=100_000).contains(&v)) && r[0] < r[2] && r[1] < r[3]
        };
        rect(self.normal) && rect(self.work) && (96..=768).contains(&self.dpi)
    }

    pub fn capture(window: H, last_maximized: bool) -> Option<Self> {
        let mut placement = Placement {
            size: std::mem::size_of::<Placement>() as u32,
            ..Default::default()
        };
        // SAFETY: the caller supplies the live main window and placement is writable.
        let details = unsafe {
            if GetWindowPlacement(window, &mut placement) == 0 {
                return None;
            }
            monitor_info(MonitorFromWindow(window, 2))?
        };
        let info = details.info;
        let [mut l, mut t, mut r, mut b] = placement.normal;
        // GetWindowPlacement uses workspace coordinates for this non-tool window.
        let dx = info.work[0] - info.monitor[0];
        let dy = info.work[1] - info.monitor[1];
        l += dx;
        r += dx;
        t += dy;
        b += dy;
        let state = Self {
            normal: [l, t, r, b],
            work: info.work,
            dpi: dpi_of(window),
            maximized: placement.show == 3 || (placement.show == 2 && last_maximized),
            monitor: details.device,
        };
        state.valid().then_some(state)
    }

    pub fn bounds(self, dpi: i32) -> Option<[i32; 4]> {
        let mut search = (self.monitor, 0);
        // SAFETY: enumeration is synchronous and the saved RECT and search tuple are live.
        let monitor = unsafe {
            if self.monitor[0] != 0 {
                EnumDisplayMonitors(0, std::ptr::null(), match_monitor, (&raw mut search) as H);
            }
            if search.1 != 0 {
                search.1
            } else {
                MonitorFromRect(&self.normal, 2)
            }
        };
        Some(self.fit(monitor_info(monitor)?.info.work, dpi))
    }

    fn fit(self, work: [i32; 4], dpi: i32) -> [i32; 4] {
        let scale = |n: i32| (i64::from(n) * i64::from(dpi) / i64::from(self.dpi)) as i32;
        let [l, t, r, b] = self.normal;
        let [x, y, right, bottom] = work;
        let w = scale(r - l).clamp(dip(dpi, 360).min(right - x), right - x);
        let h = scale(b - t).clamp(dip(dpi, 300).min(bottom - y), bottom - y);
        [
            (x + scale(l - self.work[0])).clamp(x, right - w),
            (y + scale(t - self.work[1])).clamp(y, bottom - h),
            w,
            h,
        ]
    }
}

#[test]
fn disconnected_monitor_and_dpi_change_keep_normal_bounds_visible() {
    let state = WindowState {
        normal: [2120, 180, 3620, 1080],
        work: [1920, 0, 3840, 1040],
        dpi: 144,
        maximized: true,
        monitor: [0; 32],
    };
    assert_eq!(state.fit([0, 0, 1366, 728], 96), [133, 120, 1000, 600]);
    assert_eq!(state.fit(state.work, 144), [2120, 140, 1500, 900]);
}
