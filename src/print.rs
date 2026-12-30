//! Native Windows printing helpers used by the reader worker.
//!
//! The GUI thread enumerates printers and edits DEVMODE through the driver.
//! The worker thread in the same process creates the print DC and sends pages
//! to the spooler. The isolated auxiliary process never receives a printer
//! handle: it only renders bounded page rasters.

use crate::win::{H, SetStretchBltMode, StretchDIBits};
use rspdf::engine::Frame;

pub const DEVMODE_MIN: usize = 220;
pub const DEVMODE_MAX: usize = 64 * 1024;

// DEVMODE offsets for the Unicode structure (documented Win32 layout).
const OFF_SIZE: usize = 68;
const OFF_FIELDS: usize = 72;
const OFF_ORIENTATION: usize = 76;
const OFF_PAPER_SIZE: usize = 78;
const OFF_COPIES: usize = 86;

const DM_ORIENTATION: u32 = 0x1;
const DM_PAPERSIZE: u32 = 0x2;
const DM_COPIES: u32 = 0x100;

pub const ORIENT_PORTRAIT: i16 = 1;
pub const ORIENT_LANDSCAPE: i16 = 2;

// DocumentProperties flags.
const DM_OUT_BUFFER: u32 = 2;
const DM_IN_BUFFER: u32 = 8;
const DM_IN_PROMPT: u32 = 4;

pub const DC_PAPERS: u16 = 2;
pub const DC_PAPERNAMES: u16 = 16;

const HORZRES: i32 = 8;
const VERTRES: i32 = 10;
const LOGPIXELSX: i32 = 88;
const LOGPIXELSY: i32 = 90;
const PHYSICALWIDTH: i32 = 110;
const PHYSICALHEIGHT: i32 = 111;
const PHYSICALOFFSETX: i32 = 112;
const PHYSICALOFFSETY: i32 = 113;

#[repr(C)]
struct PrinterInfo4W {
    printer_name: *const u16,
    server_name: *const u16,
    attributes: u32,
}

#[repr(C)]
struct DocInfoW {
    size: i32,
    doc_name: *const u16,
    output: *const u16,
    datatype: *const u16,
    kind: u32,
}

#[link(name = "winspool")]
unsafe extern "system" {
    fn EnumPrintersW(
        flags: u32,
        name: *const u16,
        level: u32,
        buffer: *mut u8,
        size: u32,
        needed: *mut u32,
        returned: *mut u32,
    ) -> i32;
    fn GetDefaultPrinterW(buffer: *mut u16, size: *mut u32) -> i32;
    fn DocumentPropertiesW(
        owner: H,
        printer: H,
        device: *const u16,
        output: *mut u8,
        input: *const u8,
        mode: u32,
    ) -> i32;
    fn DeviceCapabilitiesW(
        device: *const u16,
        port: *const u16,
        capability: u16,
        output: *mut u16,
        devmode: *const u8,
    ) -> i32;
    fn OpenPrinterW(name: *const u16, printer: *mut H, defaults: *const u8) -> i32;
    fn ClosePrinter(printer: H) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateDCW(
        driver: *const u16,
        device: *const u16,
        output: *const u16,
        devmode: *const u8,
    ) -> H;
    fn DeleteDC(dc: H) -> i32;
    fn GetDeviceCaps(dc: H, index: i32) -> i32;
    fn StartDocW(dc: H, info: *const DocInfoW) -> i32;
    fn StartPage(dc: H) -> i32;
    fn EndPage(dc: H) -> i32;
    fn EndDoc(dc: H) -> i32;
    fn AbortDoc(dc: H) -> i32;
    fn SaveDC(dc: H) -> i32;
    fn RestoreDC(dc: H, saved: i32) -> i32;
    fn IntersectClipRect(dc: H, left: i32, top: i32, right: i32, bottom: i32) -> i32;
}

/// Reads a NUL-terminated UTF-16 string produced by Win32 with a fixed bound.
unsafe fn wide_ptr_string(pointer: *const u16, limit: usize) -> String {
    let mut length = 0usize;
    while length < limit {
        // SAFETY: Win32 guarantees a terminated string for the returned entry.
        if unsafe { *pointer.add(length) } == 0 {
            break;
        }
        length += 1;
    }
    let units = unsafe { std::slice::from_raw_parts(pointer, length) };
    String::from_utf16_lossy(units)
}

fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
    data.get(offset..offset + 2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn i16_at(data: &[u8], offset: usize) -> Option<i16> {
    u16_at(data, offset).map(|value| value as i16)
}

fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
    data.get(offset..offset + 4)
        .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn put_u16(data: &mut [u8], offset: usize, value: u16) -> bool {
    let Some(slot) = data.get_mut(offset..offset + 2) else {
        return false;
    };
    slot.copy_from_slice(&value.to_le_bytes());
    true
}

fn put_i16(data: &mut [u8], offset: usize, value: i16) -> bool {
    put_u16(data, offset, value as u16)
}

fn put_u32(data: &mut [u8], offset: usize, value: u32) -> bool {
    let Some(slot) = data.get_mut(offset..offset + 4) else {
        return false;
    };
    slot.copy_from_slice(&value.to_le_bytes());
    true
}

/// Validates a raw DEVMODE buffer before any Win32 call or worker request.
pub fn validate_devmode(data: &[u8]) -> Result<(), String> {
    if data.len() < DEVMODE_MIN || data.len() > DEVMODE_MAX {
        return Err("Invalid printer configuration size".into());
    }
    let size = usize::from(u16_at(data, OFF_SIZE).unwrap_or(0));
    if size < DEVMODE_MIN || size > data.len() {
        return Err("Invalid printer configuration header".into());
    }
    Ok(())
}

/// Returns the driver DEVMODE for a printer using DocumentPropertiesW.
pub fn default_devmode(printer: &str) -> Result<Vec<u8>, String> {
    if printer.is_empty() || printer.chars().any(char::is_control) {
        return Err("Invalid printer name".into());
    }
    let device = crate::wide(printer);
    let mut handle: H = 0;
    // SAFETY: the printer name is a terminated string and the handle is local.
    if unsafe { OpenPrinterW(device.as_ptr(), &mut handle, std::ptr::null()) } == 0 || handle == 0 {
        return Err("The selected printer could not be opened".into());
    }
    // SAFETY: documented size query with no output buffer.
    let needed = unsafe {
        DocumentPropertiesW(
            0,
            handle,
            device.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null(),
            0,
        )
    };
    if needed < DEVMODE_MIN as i32 || needed as usize > DEVMODE_MAX {
        // SAFETY: handle was opened above and is closed once.
        unsafe {
            ClosePrinter(handle);
        }
        return Err("The printer driver did not return a valid configuration".into());
    }
    let mut data = vec![0u8; needed as usize];
    // SAFETY: the buffer has exactly the size requested by the first call.
    let result = unsafe {
        DocumentPropertiesW(
            0,
            handle,
            device.as_ptr(),
            data.as_mut_ptr(),
            std::ptr::null(),
            DM_OUT_BUFFER,
        )
    };
    // SAFETY: handle was opened above and is closed once.
    unsafe {
        ClosePrinter(handle);
    }
    if result < 0 {
        return Err("The printer driver could not read its configuration".into());
    }
    validate_devmode(&data)?;
    Ok(data)
}

/// Opens the driver property sheet and returns the updated DEVMODE on accept.
pub fn edit_devmode(owner: H, printer: &str, current: &[u8]) -> Result<Option<Vec<u8>>, String> {
    validate_devmode(current)?;
    let device = crate::wide(printer);
    let mut output = current.to_vec();
    let mut handle: H = 0;
    // SAFETY: the printer name is a terminated string and the handle is local.
    let opened = unsafe { OpenPrinterW(device.as_ptr(), &mut handle, std::ptr::null()) };
    let hprinter = if opened != 0 { handle } else { 0 };
    // SAFETY: both DEVMODE buffers are valid and live through the call.
    let result = unsafe {
        DocumentPropertiesW(
            owner,
            hprinter,
            device.as_ptr(),
            output.as_mut_ptr(),
            current.as_ptr(),
            DM_IN_PROMPT | DM_IN_BUFFER | DM_OUT_BUFFER,
        )
    };
    if hprinter != 0 {
        // SAFETY: handle was opened above and is closed once.
        unsafe {
            ClosePrinter(hprinter);
        }
    }
    match result {
        1 => {
            validate_devmode(&output)?;
            Ok(Some(output))
        }
        2 => Ok(None),
        _ => Err("The printer driver rejected the property sheet".into()),
    }
}

/// Lists installed local and connected printers in system order.
pub fn printers() -> Vec<String> {
    let flags: u32 = 2 | 4;
    let mut needed: u32 = 0;
    let mut returned: u32 = 0;
    // SAFETY: first call queries the required buffer size.
    unsafe {
        EnumPrintersW(
            flags,
            std::ptr::null(),
            4,
            std::ptr::null_mut(),
            0,
            &mut needed,
            &mut returned,
        );
    }
    if needed == 0 || needed as usize > 4 * 1024 * 1024 {
        return Vec::new();
    }
    let words = (needed as usize).div_ceil(8);
    let mut buffer = vec![0u64; words];
    // SAFETY: the buffer is 8-byte aligned and has the reported byte size.
    let ok = unsafe {
        EnumPrintersW(
            flags,
            std::ptr::null(),
            4,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            &mut needed,
            &mut returned,
        )
    };
    if ok == 0 || returned > 1024 {
        return Vec::new();
    }
    let entries = buffer.as_ptr().cast::<PrinterInfo4W>();
    let mut names = Vec::new();
    for index in 0..returned as usize {
        // SAFETY: EnumPrintersW filled `returned` entries in this buffer.
        let entry = unsafe { &*entries.add(index) };
        if entry.printer_name.is_null() {
            continue;
        }
        let name = unsafe { wide_ptr_string(entry.printer_name, 512) };
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
        if names.len() >= 1024 {
            break;
        }
    }
    names
}

pub fn default_printer() -> Option<String> {
    let mut size: u32 = 0;
    // SAFETY: first call queries the required character count.
    let ok = unsafe { GetDefaultPrinterW(std::ptr::null_mut(), &mut size) };
    if ok == 0 || size == 0 || size > 1024 {
        return None;
    }
    let mut buffer = vec![0u16; size as usize];
    // SAFETY: the buffer has the size requested by the first call.
    if unsafe { GetDefaultPrinterW(buffer.as_mut_ptr(), &mut size) } == 0 {
        return None;
    }
    let end = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]))
}

/// Reads the paper sizes reported by the driver for this printer.
pub fn papers(printer: &str, devmode: &[u8]) -> Vec<(u16, String)> {
    validate_devmode(devmode).ok();
    let device = crate::wide(printer);
    // SAFETY: device string and devmode are live; querying the count only.
    let count = unsafe {
        DeviceCapabilitiesW(
            device.as_ptr(),
            std::ptr::null(),
            DC_PAPERS,
            std::ptr::null_mut(),
            devmode.as_ptr(),
        )
    };
    if !(1..=1024).contains(&count) {
        return Vec::new();
    }
    let mut ids = vec![0u16; count as usize];
    let mut names = vec![0u16; count as usize * 64];
    // SAFETY: both output buffers match the count reported by the driver.
    let got_ids = unsafe {
        DeviceCapabilitiesW(
            device.as_ptr(),
            std::ptr::null(),
            DC_PAPERS,
            ids.as_mut_ptr(),
            devmode.as_ptr(),
        )
    };
    let got_names = unsafe {
        DeviceCapabilitiesW(
            device.as_ptr(),
            std::ptr::null(),
            DC_PAPERNAMES,
            names.as_mut_ptr(),
            devmode.as_ptr(),
        )
    };
    if got_ids != count || got_names != count {
        return Vec::new();
    }
    ids.into_iter()
        .zip(names.as_chunks::<64>().0.iter())
        .map(|(id, name)| {
            let end = name
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(name.len());
            (id, String::from_utf16_lossy(&name[..end]))
        })
        .collect()
}

pub fn paper_size(data: &[u8]) -> i16 {
    i16_at(data, OFF_PAPER_SIZE).unwrap_or(0)
}

pub fn orientation(data: &[u8]) -> i16 {
    i16_at(data, OFF_ORIENTATION).unwrap_or(ORIENT_PORTRAIT)
}

pub fn set_orientation(data: &mut [u8], value: i16) -> Result<(), String> {
    let fields = u32_at(data, OFF_FIELDS).ok_or("Invalid printer configuration")?;
    if !put_u32(data, OFF_FIELDS, fields | DM_ORIENTATION) || !put_i16(data, OFF_ORIENTATION, value)
    {
        return Err("Invalid printer configuration".into());
    }
    Ok(())
}

pub fn set_paper(data: &mut [u8], value: i16) -> Result<(), String> {
    let fields = u32_at(data, OFF_FIELDS).ok_or("Invalid printer configuration")?;
    if !put_u32(data, OFF_FIELDS, fields | DM_PAPERSIZE) || !put_i16(data, OFF_PAPER_SIZE, value) {
        return Err("Invalid printer configuration".into());
    }
    Ok(())
}

pub fn set_copies(data: &mut [u8], value: i16) -> Result<(), String> {
    let fields = u32_at(data, OFF_FIELDS).ok_or("Invalid printer configuration")?;
    if !put_u32(data, OFF_FIELDS, fields | DM_COPIES) || !put_i16(data, OFF_COPIES, value) {
        return Err("Invalid printer configuration".into());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceMetrics {
    /// Printable area width in device pixels.
    pub width: i32,
    /// Printable area height in device pixels.
    pub height: i32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub physical_width: i32,
    pub physical_height: i32,
    pub log_x: i32,
    pub log_y: i32,
}

/// Queries the selected printer driver without keeping the DC alive.
pub fn probe_device(printer: &str, devmode: &[u8]) -> Result<DeviceMetrics, String> {
    validate_devmode(devmode)?;
    let driver = crate::wide("WINSPOOL");
    let device = crate::wide(printer);
    // SAFETY: strings and DEVMODE are live for the call.
    let dc = unsafe {
        CreateDCW(
            driver.as_ptr(),
            device.as_ptr(),
            std::ptr::null(),
            devmode.as_ptr(),
        )
    };
    if dc == 0 {
        return Err("Cannot open the selected printer".into());
    }
    // SAFETY: dc is a live device context.
    let (width, height, offset_x, offset_y, physical_width, physical_height, log_x, log_y) = unsafe {
        (
            GetDeviceCaps(dc, HORZRES),
            GetDeviceCaps(dc, VERTRES),
            GetDeviceCaps(dc, PHYSICALOFFSETX),
            GetDeviceCaps(dc, PHYSICALOFFSETY),
            GetDeviceCaps(dc, PHYSICALWIDTH),
            GetDeviceCaps(dc, PHYSICALHEIGHT),
            GetDeviceCaps(dc, LOGPIXELSX),
            GetDeviceCaps(dc, LOGPIXELSY),
        )
    };
    // SAFETY: the DC was created above and is released once.
    unsafe {
        DeleteDC(dc);
    }
    if width <= 0 || height <= 0 || log_x <= 0 || log_y <= 0 {
        return Err("The printer reported an invalid printable area".into());
    }
    let physical_width = if physical_width > 0 {
        physical_width
    } else {
        width.saturating_add(offset_x.max(0).saturating_mul(2))
    };
    let physical_height = if physical_height > 0 {
        physical_height
    } else {
        height.saturating_add(offset_y.max(0).saturating_mul(2))
    };
    Ok(DeviceMetrics {
        width,
        height,
        offset_x: offset_x.max(0),
        offset_y: offset_y.max(0),
        physical_width: physical_width.max(width),
        physical_height: physical_height.max(height),
        log_x,
        log_y,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scale {
    Fit,
    Actual,
    Custom(f64),
}

/// Shared geometry model for preview and printing. Returns the destination
/// rectangle in printable device pixels.
pub fn layout_page(
    metrics: &DeviceMetrics,
    frame_width: i32,
    frame_height: i32,
    dpi: u32,
    scale: Scale,
) -> Option<[i32; 4]> {
    if frame_width <= 0 || frame_height <= 0 || dpi == 0 {
        return None;
    }
    let printable_w = f64::from(metrics.width);
    let printable_h = f64::from(metrics.height);
    let fw = f64::from(frame_width);
    let fh = f64::from(frame_height);
    let (x, y, w, h) = match scale {
        Scale::Fit => {
            let factor = (printable_w / fw).min(printable_h / fh);
            let w = (fw * factor).max(1.0);
            let h = (fh * factor).max(1.0);
            ((printable_w - w) / 2.0, (printable_h - h) / 2.0, w, h)
        }
        Scale::Actual => {
            let sx = f64::from(metrics.log_x) / f64::from(dpi);
            let sy = f64::from(metrics.log_y) / f64::from(dpi);
            (0.0, 0.0, fw * sx, fh * sy)
        }
        Scale::Custom(percent) => {
            if !percent.is_finite() || !(10.0..=400.0).contains(&percent) {
                return None;
            }
            let sx = f64::from(metrics.log_x) / f64::from(dpi) * percent / 100.0;
            let sy = f64::from(metrics.log_y) / f64::from(dpi) * percent / 100.0;
            (0.0, 0.0, fw * sx, fh * sy)
        }
    };
    let limit = 1_000_000.0;
    if ![x, y, w, h].iter().all(|value| value.is_finite())
        || w < 1.0
        || h < 1.0
        || w > limit
        || h > limit
        || x < -limit
        || y < -limit
        || x > limit
        || y > limit
    {
        return None;
    }
    Some([
        x.round() as i32,
        y.round() as i32,
        w.round().max(1.0) as i32,
        h.round().max(1.0) as i32,
    ])
}

/// Returns whether the destination rectangle leaves the printable area.
pub fn is_cropped(metrics: &DeviceMetrics, rect: [i32; 4]) -> bool {
    rect[0] < 0 || rect[1] < 0 || rect[2] > metrics.width || rect[3] > metrics.height
}

/// Converts BGRA pixels to luminance in place, preserving the alpha byte.
pub fn grayscale(frame: &mut Frame) {
    for pixel in frame.pixels.as_chunks_mut::<4>().0 {
        let blue = u32::from(pixel[0]);
        let green = u32::from(pixel[1]);
        let red = u32::from(pixel[2]);
        let value = ((54 * red + 183 * green + 19 * blue + 128) >> 8) as u8;
        pixel[0] = value;
        pixel[1] = value;
        pixel[2] = value;
    }
}

#[derive(Clone, Debug)]
pub struct PrintPlan {
    pub printer: String,
    pub devmode: Vec<u8>,
    pub pages: Vec<u32>,
    pub dpi: u32,
    pub grayscale: bool,
    pub scale: Scale,
}

impl PrintPlan {
    pub const MAX_PAGES: usize = 10_000;
    pub const STANDARD_DPI: u32 = 300;
    pub const RESTRICTED_DPI: u32 = 150;

    pub fn validate(&self) -> Result<(), String> {
        if self.printer.is_empty() || self.printer.chars().count() > 220 {
            return Err("Invalid printer name".into());
        }
        if self.printer.chars().any(|c| c == '\0' || c.is_control()) {
            return Err("Invalid printer name".into());
        }
        validate_devmode(&self.devmode)?;
        if self.pages.is_empty() || self.pages.len() > Self::MAX_PAGES {
            return Err("Invalid page selection".into());
        }
        if self
            .pages
            .iter()
            .any(|&page| page >= Self::MAX_PAGES as u32)
        {
            return Err("Invalid page selection".into());
        }
        if !matches!(self.dpi, Self::STANDARD_DPI | Self::RESTRICTED_DPI) {
            return Err("Unsupported print resolution".into());
        }
        if let Scale::Custom(percent) = self.scale
            && (!percent.is_finite() || !(10.0..=400.0).contains(&percent))
        {
            return Err("Invalid custom scale".into());
        }
        Ok(())
    }
}

/// Owns one spooler document on the worker thread. Dropping an unfinished job
/// aborts it and releases its DC.
pub struct Job {
    dc: H,
    metrics: DeviceMetrics,
    finished: bool,
}

impl Job {
    pub fn start(
        printer: &str,
        devmode: &[u8],
        title: &str,
        metrics: DeviceMetrics,
    ) -> Result<Self, String> {
        validate_devmode(devmode)?;
        let driver = crate::wide("WINSPOOL");
        let device = crate::wide(printer);
        // SAFETY: strings and DEVMODE are live for the call.
        let dc = unsafe {
            CreateDCW(
                driver.as_ptr(),
                device.as_ptr(),
                std::ptr::null(),
                devmode.as_ptr(),
            )
        };
        if dc == 0 {
            return Err("Cannot open the selected printer".into());
        }
        let doc_name = crate::wide(title);
        let info = DocInfoW {
            size: std::mem::size_of::<DocInfoW>() as i32,
            doc_name: doc_name.as_ptr(),
            output: std::ptr::null(),
            datatype: std::ptr::null(),
            kind: 0,
        };
        // SAFETY: dc is live and DOCINFOW and title outlive the call.
        let job = unsafe { StartDocW(dc, &info) };
        if job <= 0 {
            // SAFETY: dc was created above.
            unsafe {
                DeleteDC(dc);
            }
            return Err("Windows could not start the print job".into());
        }
        Ok(Self {
            dc,
            metrics,
            finished: false,
        })
    }

    /// Sends one rendered page. Every stage result is checked.
    pub fn print_page(&mut self, frame: &Frame, plan: &PrintPlan) -> Result<(), String> {
        if self.finished {
            return Err("The print job already finished".into());
        }
        let expected = (frame.width as usize)
            .checked_mul(frame.height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or("Invalid page bitmap size")?;
        if frame.width <= 0 || frame.height <= 0 || frame.pixels.len() != expected {
            return Err("Invalid page bitmap size".into());
        }
        let rect = layout_page(
            &self.metrics,
            frame.width,
            frame.height,
            plan.dpi,
            plan.scale,
        )
        .ok_or("Page cannot be placed at this scale")?;
        // SAFETY: dc is live for this job.
        if unsafe { StartPage(self.dc) } <= 0 {
            return Err("Windows could not start the page".into());
        }
        let info = [
            40,
            frame.width,
            frame.height,
            32 << 16 | 1,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        // Clip to the printable area; the page itself is never modified.
        // SAFETY: dc, bitmap and clip bounds are valid and the saved DC is restored.
        let ok = unsafe {
            let saved = SaveDC(self.dc);
            if saved != 0 {
                IntersectClipRect(self.dc, 0, 0, self.metrics.width, self.metrics.height);
            }
            SetStretchBltMode(self.dc, 4);
            let drawn = StretchDIBits(
                self.dc,
                rect[0],
                rect[1],
                rect[2],
                rect[3],
                0,
                0,
                frame.width,
                frame.height,
                frame.pixels.as_ptr(),
                info.as_ptr(),
                0,
                0x00cc_0020,
            ) > 0;
            if saved != 0 {
                RestoreDC(self.dc, saved);
            }
            drawn
        };
        if !ok {
            // SAFETY: the page was started above.
            unsafe {
                EndPage(self.dc);
            }
            return Err("Could not send the page to the printer".into());
        }
        // SAFETY: dc is live and the page was started above.
        if unsafe { EndPage(self.dc) } <= 0 {
            return Err("Windows could not finish the page".into());
        }
        Ok(())
    }

    /// Ends the document after the spooler accepts every page.
    pub fn finish(mut self) -> Result<(), String> {
        self.finished = true;
        // SAFETY: dc is live and was started above.
        let ok = unsafe { EndDoc(self.dc) } > 0;
        // SAFETY: the DC is released after EndDoc.
        unsafe {
            DeleteDC(self.dc);
        }
        if ok {
            Ok(())
        } else {
            Err("Windows could not complete the print job".into())
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if !self.finished {
            // SAFETY: the DC is live and the job is not finished.
            unsafe {
                AbortDoc(self.dc);
                DeleteDC(self.dc);
            }
            self.finished = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics() -> DeviceMetrics {
        DeviceMetrics {
            width: 2400,
            height: 3300,
            offset_x: 100,
            offset_y: 100,
            physical_width: 2600,
            physical_height: 3500,
            log_x: 300,
            log_y: 300,
        }
    }

    #[test]
    fn fit_centers_and_preserves_aspect() {
        let rect = layout_page(&metrics(), 1000, 500, 96, Scale::Fit).unwrap();
        assert!(rect[0] >= 0 && rect[1] >= 0);
        assert!(rect[2] <= 2400 && rect[3] <= 3300);
        let ratio = f64::from(rect[2]) / f64::from(rect[3]);
        assert!((ratio - 2.0).abs() < 0.01);
        assert!(!is_cropped(&metrics(), rect));
    }

    #[test]
    fn actual_size_uses_device_and_render_dpi() {
        let rect = layout_page(&metrics(), 300, 150, 300, Scale::Actual).unwrap();
        assert_eq!(rect, [0, 0, 300, 150]);
        let half = layout_page(&metrics(), 1000, 500, 300, Scale::Custom(50.0)).unwrap();
        assert_eq!(half, [0, 0, 500, 250]);
    }

    #[test]
    fn rejects_invalid_custom_scale() {
        assert!(layout_page(&metrics(), 100, 100, 300, Scale::Custom(f64::NAN)).is_none());
        assert!(layout_page(&metrics(), 100, 100, 300, Scale::Custom(5.0)).is_none());
        assert!(layout_page(&metrics(), 100, 100, 300, Scale::Custom(401.0)).is_none());
    }

    #[test]
    fn detects_crop_against_printable_area() {
        let m = metrics();
        assert!(is_cropped(&m, [0, 0, 2500, 100]));
        assert!(!is_cropped(&m, [0, 0, 2400, 3300]));
    }

    #[test]
    fn devmode_mutation_sets_fields_and_values() {
        let mut dm = vec![0u8; DEVMODE_MIN];
        put_u16(&mut dm, OFF_SIZE, DEVMODE_MIN as u16);
        assert!(validate_devmode(&dm).is_ok());
        set_orientation(&mut dm, ORIENT_LANDSCAPE).unwrap();
        set_paper(&mut dm, 9).unwrap();
        set_copies(&mut dm, 3).unwrap();
        assert_eq!(orientation(&dm), ORIENT_LANDSCAPE);
        assert_eq!(paper_size(&dm), 9);
        assert_eq!(i16_at(&dm, OFF_COPIES), Some(3));
        let fields = u32_at(&dm, OFF_FIELDS).unwrap();
        assert_eq!(
            fields & (DM_ORIENTATION | DM_PAPERSIZE | DM_COPIES),
            DM_ORIENTATION | DM_PAPERSIZE | DM_COPIES
        );
        assert!(validate_devmode(&dm[..100]).is_err());
    }

    #[test]
    fn grayscale_uses_rec601_luma_and_keeps_alpha() {
        let mut frame = Frame {
            page: 0,
            count: 1,
            width: 1,
            height: 1,
            pixels: vec![0, 0, 255, 200],
        };
        grayscale(&mut frame);
        assert_eq!(frame.pixels, vec![54, 54, 54, 200]);
    }

    #[test]
    fn plan_validation_rejects_bad_values() {
        let mut dm = vec![0u8; DEVMODE_MIN];
        put_u16(&mut dm, OFF_SIZE, DEVMODE_MIN as u16);
        let mut plan = PrintPlan {
            printer: "Printer".into(),
            devmode: dm,
            pages: vec![0],
            dpi: PrintPlan::STANDARD_DPI,
            grayscale: false,
            scale: Scale::Fit,
        };
        assert!(plan.validate().is_ok());
        plan.printer.clear();
        assert!(plan.validate().is_err());
        plan.printer = "Printer".into();
        plan.dpi = 600;
        assert!(plan.validate().is_err());
        plan.dpi = PrintPlan::RESTRICTED_DPI;
        plan.scale = Scale::Custom(f64::INFINITY);
        assert!(plan.validate().is_err());
    }
}
