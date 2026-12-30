//! Local PNG/JPEG encoder for page export using the Windows GDI+ codecs.
//!
//! The input is a tightly packed BGRA frame with the bottom row first (the
//! renderer layout). Rows are flipped to top-down and alpha is forced opaque
//! because exported pages are flattened paper images, not transparent layers.
//! GDI+ is loaded from System32 on demand; no new crate or runtime file is
//! required.

use std::ffi::c_void;
use std::path::Path;

pub const MAX_EXPORT_SIDE: u32 = 8_000;
pub const MAX_EXPORT_PIXELS: u64 = 16_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
}

impl ImageFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }
}

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

const CLSID_PNG: Guid = Guid(
    0x557cf406,
    0x1a04,
    0x11d3,
    [0x9a, 0x73, 0x00, 0x00, 0xf8, 0x1e, 0xf3, 0x2e],
);
const CLSID_JPEG: Guid = Guid(
    0x557cf401,
    0x1a04,
    0x11d3,
    [0x9a, 0x73, 0x00, 0x00, 0xf8, 0x1e, 0xf3, 0x2e],
);
const ENCODER_QUALITY: Guid = Guid(
    0x1d5be4b5,
    0xfa4a,
    0x452d,
    [0x9c, 0xdd, 0x5d, 0xb3, 0x51, 0x05, 0xe7, 0xeb],
);

#[repr(C)]
struct StartupInput {
    version: u32,
    debug_event_callback: *mut c_void,
    suppress_background_thread: i32,
    suppress_external_codecs: i32,
}

#[repr(C)]
struct EncoderParameter {
    guid: Guid,
    number_of_values: u32,
    kind: u32,
    value: *mut c_void,
}

#[repr(C)]
struct EncoderParameters {
    count: u32,
    parameters: [EncoderParameter; 1],
}

type GdiplusStartup =
    unsafe extern "system" fn(*mut usize, *const StartupInput, *mut c_void) -> i32;
type GdiplusShutdown = unsafe extern "system" fn(usize);
type GdipCreateBitmapFromScan0 =
    unsafe extern "system" fn(i32, i32, i32, i32, *mut u8, *mut *mut c_void) -> i32;
type GdipSaveImageToFile = unsafe extern "system" fn(
    *mut c_void,
    *const u16,
    *const Guid,
    *const EncoderParameters,
) -> i32;
type GdipSaveImageToStream = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *const Guid,
    *const EncoderParameters,
) -> i32;
type GdipDisposeImage = unsafe extern "system" fn(*mut c_void) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn symbol<T: Copy>(module: *mut c_void, name: &'static std::ffi::CStr) -> Option<T> {
    // SAFETY: documented GDI+ flat API export with the matching ABI.
    let address = unsafe { GetProcAddress(module, name.as_ptr().cast()) };
    if address.is_null() {
        return None;
    }
    // SAFETY: GDI+ flat API functions use the Windows system ABI.
    Some(unsafe { std::mem::transmute_copy(&address) })
}

/// Encodes a BGRA bottom-up frame to a PNG or JPEG file at `path`.
/// Forces alpha opaque (exported pages are paper, not transparent layers).
/// Rejects invalid dimensions, oversized buffers and encoder failures.
pub fn encode_frame(
    path: &Path,
    width: i32,
    height: i32,
    pixels: &[u8],
    format: ImageFormat,
    quality: u8,
) -> Result<(), String> {
    encode_inner(Some(path), width, height, pixels, format, quality, false).map(|_| ())
}

/// Like [`encode_frame`], but keeps the input alpha channel (PNG signatures).
pub fn encode_frame_alpha(
    path: &Path,
    width: i32,
    height: i32,
    pixels: &[u8],
    format: ImageFormat,
    quality: u8,
) -> Result<(), String> {
    encode_inner(Some(path), width, height, pixels, format, quality, true).map(|_| ())
}

/// Encodes bottom-up BGRA as a PNG without flattening its alpha channel.
pub fn encode_png_alpha_memory(width: i32, height: i32, pixels: &[u8]) -> Result<Vec<u8>, String> {
    encode_inner(None, width, height, pixels, ImageFormat::Png, 90, true)
}

pub fn encode_frame_memory(
    width: i32,
    height: i32,
    pixels: &[u8],
    format: ImageFormat,
    quality: u8,
) -> Result<Vec<u8>, String> {
    encode_inner(None, width, height, pixels, format, quality, false)
}

#[cfg(windows)]
pub(crate) fn encode_jpeg_memory(
    width: i32,
    height: i32,
    pixels: &[u8],
    quality: u8,
) -> Result<Vec<u8>, String> {
    encode_inner(
        None,
        width,
        height,
        pixels,
        ImageFormat::Jpeg,
        quality,
        false,
    )
}

fn encode_inner(
    path: Option<&Path>,
    width: i32,
    height: i32,
    pixels: &[u8],
    format: ImageFormat,
    quality: u8,
    keep_alpha: bool,
) -> Result<Vec<u8>, String> {
    if !(1..=MAX_EXPORT_SIDE as i32).contains(&width)
        || !(1..=MAX_EXPORT_SIDE as i32).contains(&height)
    {
        return Err("Image dimensions are outside export limits".into());
    }
    let pixels_count = u64::from(width as u32) * u64::from(height as u32);
    if pixels_count == 0 || pixels_count > MAX_EXPORT_PIXELS {
        return Err("Image exceeds export limits".into());
    }
    let expected = usize::try_from(pixels_count)
        .ok()
        .and_then(|count| count.checked_mul(4))
        .ok_or_else(|| "Image size overflow".to_string())?;
    if pixels.len() != expected {
        return Err("Image buffer does not match its dimensions".into());
    }
    if !(1..=100).contains(&quality) {
        return Err("Invalid JPEG quality".into());
    }
    let stride = width as usize * 4;
    let mut top_down = vec![0u8; expected];
    for row in 0..height as usize {
        let source_row = height as usize - 1 - row;
        let source = &pixels[source_row * stride..(source_row + 1) * stride];
        let target = &mut top_down[row * stride..(row + 1) * stride];
        let mut offset = 0usize;
        while offset + 4 <= stride {
            target[offset] = source[offset];
            target[offset + 1] = source[offset + 1];
            target[offset + 2] = source[offset + 2];
            target[offset + 3] = if keep_alpha { source[offset + 3] } else { 255 };
            offset += 4;
        }
    }
    // SAFETY: the module name is NUL terminated and restricted to System32.
    let module =
        unsafe { LoadLibraryExW(wide("gdiplus.dll").as_ptr(), std::ptr::null_mut(), 0x800) };
    if module.is_null() {
        return Err("GDI+ is not available in System32".into());
    }
    struct Module(*mut c_void);
    impl Drop for Module {
        fn drop(&mut self) {
            // SAFETY: this guard owns the LoadLibrary reference.
            unsafe {
                FreeLibrary(self.0);
            }
        }
    }
    let _module = Module(module);
    let startup: GdiplusStartup =
        symbol(module, c"GdiplusStartup").ok_or("GDI+ startup is unavailable")?;
    let shutdown: GdiplusShutdown =
        symbol(module, c"GdiplusShutdown").ok_or("GDI+ shutdown is unavailable")?;
    let create_bitmap: GdipCreateBitmapFromScan0 = symbol(module, c"GdipCreateBitmapFromScan0")
        .ok_or("GDI+ bitmap creation is unavailable")?;
    let dispose_image: GdipDisposeImage =
        symbol(module, c"GdipDisposeImage").ok_or("GDI+ image disposal is unavailable")?;
    let input = StartupInput {
        version: 1,
        debug_event_callback: std::ptr::null_mut(),
        suppress_background_thread: 0,
        suppress_external_codecs: 0,
    };
    let mut token = 0usize;
    // SAFETY: valid startup structure for the lifetime of the call.
    let status = unsafe { startup(&mut token, &input, std::ptr::null_mut()) };
    if status != 0 {
        return Err(format!("GDI+ startup failed with status {status}"));
    }
    struct Lifetime(usize, GdiplusShutdown);
    impl Drop for Lifetime {
        fn drop(&mut self) {
            // SAFETY: token was returned by GdiplusStartup.
            unsafe {
                (self.1)(self.0);
            }
        }
    }
    let _lifetime = Lifetime(token, shutdown);
    const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x26200a;
    let mut bitmap: *mut c_void = std::ptr::null_mut();
    // SAFETY: top_down holds width*height*4 bytes for the duration of the call
    // and remains alive until after the image is disposed.
    let status = unsafe {
        create_bitmap(
            width,
            height,
            width * 4,
            PIXEL_FORMAT_32BPP_ARGB,
            top_down.as_mut_ptr(),
            &mut bitmap,
        )
    };
    if status != 0 || bitmap.is_null() {
        return Err(format!("GDI+ bitmap creation failed with status {status}"));
    }
    struct Image(*mut c_void, GdipDisposeImage);
    impl Drop for Image {
        fn drop(&mut self) {
            // SAFETY: the bitmap is owned by this guard.
            unsafe {
                (self.1)(self.0);
            }
        }
    }
    let _image = Image(bitmap, dispose_image);
    let clsid = match format {
        ImageFormat::Png => &CLSID_PNG,
        ImageFormat::Jpeg => &CLSID_JPEG,
    };
    let mut quality_value = u32::from(quality);
    let parameters = EncoderParameters {
        count: 1,
        parameters: [EncoderParameter {
            guid: ENCODER_QUALITY,
            number_of_values: 1,
            kind: 4,
            value: (&raw mut quality_value).cast(),
        }],
    };
    let params = if format == ImageFormat::Jpeg {
        &raw const parameters
    } else {
        std::ptr::null()
    };
    if let Some(path) = path {
        let save: GdipSaveImageToFile =
            symbol(module, c"GdipSaveImageToFile").ok_or("GDI+ image saving is unavailable")?;
        let target = wide(&path.to_string_lossy());
        // SAFETY: the bitmap, encoder parameters and NUL-terminated path are live.
        let status = unsafe { save(bitmap, target.as_ptr(), clsid, params) };
        if status != 0 {
            return Err(format!("GDI+ image encoding failed with status {status}"));
        }
        Ok(Vec::new())
    } else {
        let save: GdipSaveImageToStream = symbol(module, c"GdipSaveImageToStream")
            .ok_or("GDI+ stream encoding is unavailable")?;
        encode_stream(bitmap, clsid, params, save)
    }
}

fn encode_stream(
    image: *mut c_void,
    clsid: &Guid,
    params: *const EncoderParameters,
    save: GdipSaveImageToStream,
) -> Result<Vec<u8>, String> {
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CreateStreamOnHGlobal(
            memory: *mut c_void,
            release: i32,
            stream: *mut *mut c_void,
        ) -> i32;
    }
    #[repr(C)]
    struct StreamVtable {
        query: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        read: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut u32) -> i32,
        write: usize,
        seek: unsafe extern "system" fn(*mut c_void, i64, u32, *mut u64) -> i32,
    }
    struct Stream(*mut c_void, *const StreamVtable);
    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: releases the owning COM reference and its backing memory.
            unsafe { ((*self.1).release)(self.0) };
        }
    }
    let mut stream = std::ptr::null_mut();
    // SAFETY: the stream is owned on success and uses the documented IStream ABI.
    unsafe {
        if CreateStreamOnHGlobal(std::ptr::null_mut(), 1, &mut stream) < 0 || stream.is_null() {
            return Err("Cannot create JPEG memory stream".into());
        }
        let stream = Stream(stream, *stream.cast::<*const StreamVtable>());
        if save(image, stream.0, clsid, params) != 0 {
            return Err("Cannot encode JPEG in memory".into());
        }
        let methods = &*stream.1;
        let mut size = 0u64;
        if (methods.seek)(stream.0, 0, 2, &mut size) < 0
            || !(1..=64 * 1024 * 1024).contains(&size)
            || (methods.seek)(stream.0, 0, 0, std::ptr::null_mut()) < 0
        {
            return Err("Invalid JPEG stream size".into());
        }
        let mut bytes = vec![0u8; size as usize];
        let mut read = 0;
        if (methods.read)(stream.0, bytes.as_mut_ptr().cast(), size as u32, &mut read) < 0
            || u64::from(read) != size
        {
            return Err("Cannot read complete JPEG stream".into());
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_buffers_and_dimensions() {
        let path = std::env::temp_dir().join("rspdf-encode-invalid.png");
        assert!(encode_frame(&path, 0, 1, &[], ImageFormat::Png, 80).is_err());
        assert!(encode_frame(&path, 2, 2, &[0; 4], ImageFormat::Png, 80).is_err());
        let big = vec![0u8; 16];
        assert!(encode_frame(&path, 2, 2, &big, ImageFormat::Jpeg, 0).is_err());
        assert!(!path.exists());
    }

    #[cfg(windows)]
    #[test]
    fn encodes_png_and_jpeg_with_expected_signatures() {
        let folder = std::env::temp_dir().join(format!("rspdf-encode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        // 3x2 BGRA bottom-up: bottom row blue, top row red.
        let mut pixels = Vec::new();
        for _ in 0..3 {
            pixels.extend_from_slice(&[255, 0, 0, 255]);
        }
        for _ in 0..3 {
            pixels.extend_from_slice(&[0, 0, 255, 255]);
        }
        let png = folder.join("out.png");
        encode_frame(&png, 3, 2, &pixels, ImageFormat::Png, 80).unwrap();
        let bytes = std::fs::read(&png).unwrap();
        assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G', 13, 10, 26, 10]));
        assert!(bytes.len() > 32);
        let jpeg = folder.join("out.jpg");
        encode_frame(&jpeg, 3, 2, &pixels, ImageFormat::Jpeg, 85).unwrap();
        let bytes = std::fs::read(&jpeg).unwrap();
        assert!(bytes.starts_with(&[0xff, 0xd8]));
        assert!(bytes.ends_with(&[0xff, 0xd9]));
        let _ = std::fs::remove_dir_all(&folder);
    }
}
