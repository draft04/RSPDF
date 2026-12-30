use std::{
    io::Read,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use rspdf::engine::{Cancellation, Capabilities, Frame, PdfDocument, PdfEngine, PdfError, raster};

use crate::win::{GetDesktopWindow, GetDpiForWindow};

pub struct SystemEngine;

pub struct SystemDocument {
    path: PathBuf,
    count: Option<u32>,
}

impl PdfEngine for SystemEngine {
    type Document = SystemDocument;

    fn open(&self, path: &Path, cancel: &Cancellation) -> Result<SystemDocument, PdfError> {
        cancel.check()?;
        let path = std::path::absolute(path)
            .map_err(|error| PdfError::Access(format!("Invalid path: {error}")))?;
        let local = path
            .to_str()
            .ok_or_else(|| PdfError::Access("Invalid path".into()))?;
        let local = local.strip_prefix(r"\\?\").unwrap_or(local);
        if !Path::new(local).is_absolute() || local.starts_with(r"\\") {
            return Err(PdfError::Access("Expected a local PDF".into()));
        }
        let metadata = std::fs::metadata(local)
            .map_err(|error| PdfError::Access(format!("Cannot access PDF: {error}")))?;
        if !metadata.is_file() || metadata.len() > 256 * 1024 * 1024 {
            return Err(PdfError::InvalidDocument(
                "Expected a PDF up to 256 MiB".into(),
            ));
        }
        Ok(SystemDocument {
            path: PathBuf::from(local),
            count: None,
        })
    }
}

impl PdfDocument for SystemDocument {
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    fn page_count(&self) -> Option<u32> {
        self.count
    }

    fn render(&mut self, page: u32, cancel: &Cancellation) -> Result<Frame, PdfError> {
        if self.count.is_some_and(|count| page >= count) {
            return Err(PdfError::InvalidPage);
        }
        let frame = render_helper(&self.path, page, cancel)?;
        self.count = Some(frame.count);
        Ok(frame)
    }
}
const WIDTH: u32 = raster::MAX_WIDTH;
const MAX_HEIGHT: u32 = raster::MAX_HEIGHT;
const HEADER: usize = 12 + 54;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const KIND_FRAME: u32 = 0;
const KIND_PAGE_OUT_OF_RANGE: u32 = 1;
const KIND_INVALID_DOCUMENT: u32 = 2;
const KIND_PASSWORD_PROTECTED: u32 = 3;
const KIND_ACCESS: u32 = 4;
const KIND_RENDER: u32 = 5;
const KIND_CANCELLED: u32 = 6;

fn field(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn decode(mut stream: impl Read, requested: u32) -> Result<Frame, PdfError> {
    let mut status = [0; 12];
    stream
        .read_exact(&mut status)
        .map_err(|error| PdfError::Render(format!("Invalid renderer response: {error}")))?;
    let kind = field(&status, 0);
    if kind != KIND_FRAME && kind != KIND_PAGE_OUT_OF_RANGE {
        return Err(match kind {
            KIND_INVALID_DOCUMENT => PdfError::InvalidDocument("Invalid or damaged PDF".into()),
            KIND_PASSWORD_PROTECTED => PdfError::PasswordProtected,
            KIND_ACCESS => PdfError::Access("Cannot access PDF".into()),
            KIND_CANCELLED => PdfError::Cancelled,
            KIND_RENDER => PdfError::Render("PDF rendering failed".into()),
            _ => PdfError::Render("Invalid renderer response".into()),
        });
    }
    let count = field(&status, 4);
    let page = field(&status, 8);
    if count == 0 || page >= count {
        return Err(PdfError::Render("Invalid renderer page response".into()));
    }
    if kind == KIND_FRAME && page != requested {
        return Err(PdfError::Render("Unexpected rendered page".into()));
    }
    if kind == KIND_PAGE_OUT_OF_RANGE && (requested < count || page != count - 1) {
        return Err(PdfError::Render("Invalid page adjustment".into()));
    }
    let mut header = [0u8; HEADER];
    header[..12].copy_from_slice(&status);
    stream
        .read_exact(&mut header[12..])
        .map_err(|error| PdfError::Render(format!("Invalid bitmap header: {error}")))?;
    let width = field(&header, 30);
    let height = field(&header, 34);
    if &header[12..14] != b"BM"
        || field(&header, 22) != 54
        || field(&header, 26) != 40
        || !(1..=WIDTH).contains(&width)
        || !(1..=MAX_HEIGHT).contains(&height)
        || u64::from(width) * u64::from(height) > raster::MAX_PIXELS
        || field(&header, 38) != 0x0020_0001 // 1 plane, 32 bits per pixel
        || field(&header, 42) != 0
    // BI_RGB
    {
        return Err(PdfError::Render("Invalid bitmap header".into()));
    }
    let size = width * height * 4;
    if field(&header, 14) != size + 54 || (field(&header, 46) != 0 && field(&header, 46) != size) {
        return Err(PdfError::Render("Invalid bitmap size".into()));
    }
    let mut pixels = vec![0; size as usize];
    stream
        .read_exact(&mut pixels)
        .map_err(|error| PdfError::Render(format!("Incomplete bitmap data: {error}")))?;
    if stream
        .read(&mut [0])
        .map_err(|error| PdfError::Render(error.to_string()))?
        != 0
    {
        return Err(PdfError::Render("Unexpected bitmap data".into()));
    }
    Ok(Frame {
        page,
        count,
        width: width as i32,
        height: height as i32,
        pixels,
    })
}

fn render_helper(path: &Path, page: u32, cancel: &Cancellation) -> Result<Frame, PdfError> {
    cancel.check()?;
    let system = PathBuf::from(
        std::env::var_os("SystemRoot")
            .ok_or_else(|| PdfError::Render("Missing SystemRoot".into()))?,
    )
    .join("System32");
    if !system.is_absolute() {
        return Err(PdfError::Render("Invalid SystemRoot".into()));
    }
    // SAFETY: the desktop window is a borrowed system handle. Its DPI is independent of the
    // reader window's monitor and provides an initial estimate for the PowerShell renderer.
    let dpi = unsafe { GetDpiForWindow(GetDesktopWindow()) };
    let stderr = if std::env::var_os("RSPDF_TRACE_STARTUP").as_deref() == Some("1".as_ref()) {
        Stdio::inherit()
    } else {
        Stdio::null()
    };
    let mut child = Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"))
        .current_dir(system)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("render.ps1"),
        ])
        .env("RSPDF_PATH", path)
        .env("RSPDF_WIDTH", WIDTH.to_string())
        .env("RSPDF_PAGE", page.to_string())
        .env("RSPDF_SYSTEM_DPI", dpi.to_string())
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(stderr)
        .spawn()
        .map_err(|error| PdfError::Render(format!("Cannot start renderer: {error}")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| PdfError::Render("Missing renderer output".into()))?;
    let reader = thread::spawn(move || decode(stdout, page));
    let start = Instant::now();
    loop {
        if let Err(error) = cancel.check() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err(error);
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                return reader
                    .join()
                    .map_err(|_| PdfError::Render("Bitmap reader failed".into()))?;
            }
            Ok(Some(_)) => {
                let _ = reader.join();
                return Err(PdfError::Render("PDF rendering failed".into()));
            }
            Ok(None) if start.elapsed() < Duration::from_secs(20) => {
                thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(PdfError::Render(
                    "Renderer timed out or stopped responding".into(),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn sample(kind: u32, page: u32, count: u32) -> [u8; HEADER + 4] {
        let mut data = [0; HEADER + 4];
        put(&mut data, 0, kind);
        put(&mut data, 4, count);
        put(&mut data, 8, page);
        data[12..14].copy_from_slice(b"BM");
        put(&mut data, 14, 58);
        put(&mut data, 22, 54);
        put(&mut data, 26, 40);
        put(&mut data, 30, 1);
        put(&mut data, 34, 1);
        put(&mut data, 38, 0x0020_0001);
        put(&mut data, 46, 4);
        data[HEADER..].copy_from_slice(&[5, 8, 13, 255]);
        data
    }

    #[test]
    fn reads_last_page() {
        let frame = decode(&sample(KIND_FRAME, 1, 2)[..], 1).unwrap();
        assert_eq!(
            (frame.page, frame.count, frame.width, frame.height),
            (1, 2, 1, 1)
        );
        assert_eq!(frame.pixels, [5, 8, 13, 255]);
    }

    #[test]
    fn out_of_range_response_returns_last_page() {
        let frame = decode(&sample(KIND_PAGE_OUT_OF_RANGE, 2, 3)[..], 999).unwrap();
        assert_eq!((frame.page, frame.count), (2, 3));
        assert!(decode(&sample(KIND_FRAME, 2, 3)[..], 999).is_err());
        assert!(decode(&sample(KIND_PAGE_OUT_OF_RANGE, 2, 3)[..], 1).is_err());
    }

    #[test]
    fn structured_errors_map_to_distinct_variants() {
        for (kind, expected) in [
            (KIND_INVALID_DOCUMENT, "invalid"),
            (KIND_PASSWORD_PROTECTED, "protected"),
            (KIND_ACCESS, "access"),
            (KIND_RENDER, "render"),
            (KIND_CANCELLED, "cancelled"),
        ] {
            let data = sample(kind, 0, 0);
            let error = match decode(&data[..12], 0) {
                Err(error) => error,
                Ok(_) => panic!("expected structured error for kind {kind}"),
            };
            let actual = match error {
                PdfError::InvalidDocument(_) => "invalid",
                PdfError::PasswordProtected => "protected",
                PdfError::Access(_) => "access",
                PdfError::Render(_) => "render",
                PdfError::Cancelled => "cancelled",
                _ => "other",
            };
            assert_eq!(actual, expected, "kind {kind}");
        }
        assert!(decode(&sample(99, 0, 0)[..12], 0).is_err());
    }

    #[test]
    fn rejects_invalid_streams() {
        let data = sample(KIND_FRAME, 0, 2);
        assert!(decode(&data[..], 2).is_err());
        for len in 0..data.len() {
            assert!(decode(&data[..len], 0).is_err());
        }
        for index in [0, 8, 12, 14, 22, 26, 29, 30, 34, 38, 42, 46] {
            let mut bad = data;
            bad[index] = 255;
            assert!(decode(&bad[..], 0).is_err(), "offset {index}");
        }
        let mut empty_count = data;
        put(&mut empty_count, 4, 0);
        assert!(decode(&empty_count[..], 0).is_err());
    }
}
