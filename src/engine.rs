//! Renderer contract. A worker owns each document and drops it to close it.
use crate::text::{SearchQuery, TextPage, TextRect};
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Shared rasterization bounds used by both engines.
pub mod raster {
    /// Maximum bitmap width in pixels.
    pub const MAX_WIDTH: u32 = 1400;
    /// PDFium may use wider rows within the same bitmap area and height.
    pub const MAX_PDFIUM_WIDTH: u32 = 4000;
    /// Maximum bitmap height in pixels.
    pub const MAX_HEIGHT: u32 = 4000;
    /// Maximum bitmap area in pixels (about 21 MiB of BGRA pixels).
    pub const MAX_PIXELS: u64 = 5_600_000;
    /// Maximum side of an exported page in pixels.
    pub const MAX_EXPORT_SIDE: u32 = 8_000;
    /// Maximum area of an exported page in pixels.
    pub const MAX_EXPORT_PIXELS: u64 = 16_000_000;

    /// Scales a requested width proportionally inside the shared bounds.
    /// Returns `None` for invalid inputs or pages that cannot fit.
    #[must_use]
    pub fn dimensions(
        requested_width: u32,
        width_points: f64,
        height_points: f64,
    ) -> Option<(u32, u32)> {
        if requested_width == 0 || requested_width > MAX_PDFIUM_WIDTH {
            return None;
        }
        if !(width_points.is_finite()
            && height_points.is_finite()
            && width_points > 0.0
            && height_points > 0.0)
        {
            return None;
        }
        let ratio = height_points / width_points;
        if !ratio.is_finite() || ratio <= 0.0 {
            return None;
        }
        let by_height = (f64::from(MAX_HEIGHT) / ratio).floor().max(1.0);
        let by_pixels = ((MAX_PIXELS as f64 / ratio).sqrt().floor()).max(1.0);
        let width = f64::from(requested_width)
            .min(by_height)
            .min(by_pixels)
            .floor();
        if width < 1.0 {
            return None;
        }
        let width = width as u32;
        let height = (f64::from(width) * ratio).round().max(1.0);
        if height > f64::from(MAX_HEIGHT) {
            return None;
        }
        let height = height as u32;
        if u64::from(width) * u64::from(height) > MAX_PIXELS {
            return None;
        }
        Some((width, height))
    }
}

#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn check(&self) -> Result<(), PdfError> {
        if self.0.load(Ordering::Relaxed) {
            Err(PdfError::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PdfError {
    Cancelled,
    Unsupported,
    InvalidPage,
    InvalidDocument(String),
    PasswordProtected,
    Access(String),
    Render(String),
    Backend(String),
}

impl fmt::Display for PdfError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("PDF operation cancelled"),
            Self::Unsupported => formatter.write_str("PDF operation unsupported"),
            Self::InvalidPage => formatter.write_str("Page index out of range"),
            Self::InvalidDocument(message) | Self::Access(message) | Self::Render(message) => {
                formatter.write_str(message)
            }
            Self::PasswordProtected => formatter.write_str("This PDF requires a password"),
            Self::Backend(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for PdfError {}

impl From<String> for PdfError {
    fn from(message: String) -> Self {
        Self::Backend(message)
    }
}

impl From<&str> for PdfError {
    fn from(message: &str) -> Self {
        Self::Backend(message.into())
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Capabilities {
    pub metadata: bool,
    pub page_dimensions: bool,
    pub text: bool,
    /// The document permits copying or extracting text.
    pub copy: bool,
    /// The document permits structural editing (permissions and backend).
    pub edit: bool,
    /// The document permits adding PDF annotations (permissions and backend).
    pub annotate: bool,
    /// The document permits printing and the backend confirms the permission.
    pub print: bool,
    /// The document permits high-quality printing (only when printing is allowed).
    pub print_high_quality: bool,
}

#[derive(Clone, Default)]
pub struct Metadata {
    pub title: Option<String>,
    pub author: Option<String>,
}

/// Supported PDF annotation types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum AnnotationKind {
    Highlight = 0,
    Underline = 1,
    Strikeout = 2,
    Text = 3,
    Rectangle = 4,
    Circle = 5,
    /// Straight stroke. PDFium 161 cannot create /Line annotations, so this
    /// is stored as a real /Ink annotation with one two-point stroke.
    Line = 6,
    /// Straight stroke with two arrow-head strokes. Stored as /Ink.
    Arrow = 7,
    /// Freehand strokes stored as a real /Ink annotation.
    Ink = 8,
}

impl AnnotationKind {
    pub fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::Highlight,
            1 => Self::Underline,
            2 => Self::Strikeout,
            3 => Self::Text,
            4 => Self::Rectangle,
            5 => Self::Circle,
            6 => Self::Line,
            7 => Self::Arrow,
            8 => Self::Ink,
            _ => return None,
        })
    }

    pub fn is_stroke(self) -> bool {
        matches!(self, Self::Line | Self::Arrow | Self::Ink)
    }
}

/// Bounded image payload for JPEG/PNG insertion.
pub const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_IMAGE_SIDE: u32 = 16_384;
pub const MAX_IMAGE_PIXELS: u64 = 40_000_000;

/// Reads validated PNG IHDR dimensions without decompressing pixels.
pub fn png_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    crate::png::dimensions(data)
}

/// Reads JPEG SOF or PNG IHDR dimensions without decoding pixels.
pub fn image_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if data.starts_with(&[0xFF, 0xD8]) {
        jpeg_dimensions(data)
    } else if data.starts_with(&[0x89, b'P', b'N', b'G', 13, 10, 26, 10]) {
        png_dimensions(data)
    } else {
        None
    }
}

/// Reads JPEG SOF dimensions without decoding pixels. Rejects truncated or
/// non-JPEG data, oversized sides and oversized decoded pixel budgets.
pub fn jpeg_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 4 || data.len() > MAX_IMAGE_BYTES || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut index = 2usize;
    while index + 3 < data.len() {
        if data[index] != 0xFF {
            index += 1;
            continue;
        }
        let mut marker = data[index + 1];
        while marker == 0xFF {
            index += 1;
            marker = *data.get(index + 1)?;
        }
        index += 2;
        if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        let length = usize::from(u16::from_be_bytes([
            *data.get(index)?,
            *data.get(index + 1)?,
        ]));
        if length < 2 || index + length > data.len() {
            return None;
        }
        if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            if length < 7 {
                return None;
            }
            let height = u32::from(u16::from_be_bytes([data[index + 3], data[index + 4]]));
            let width = u32::from(u16::from_be_bytes([data[index + 5], data[index + 6]]));
            if width == 0
                || height == 0
                || width > MAX_IMAGE_SIDE
                || height > MAX_IMAGE_SIDE
                || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS
            {
                return None;
            }
            return Some((width, height));
        }
        index += length;
    }
    None
}

/// Bounded stroke payload for line, arrow and freehand annotations.
#[derive(Clone, Debug, PartialEq)]
pub struct AnnotationStroke {
    /// Stroke width in PDF user-space points.
    pub width: f32,
    /// Paths of normalized displayed-page points (0..1, top-left origin).
    pub paths: Vec<Vec<(f64, f64)>>,
}

/// Upper bound on a cancellable, watchdog-protected watermark IPC batch.
pub const WATERMARK_BATCH_PAGES: usize = 8;

/// Shared IPC and backend limits for stroke annotations.
pub const MAX_STROKE_PATHS: usize = 64;
pub const MAX_STROKE_POINTS: usize = 2_048;
pub const MIN_STROKE_WIDTH: f32 = 0.25;
pub const MAX_STROKE_WIDTH: f32 = 32.0;

impl AnnotationStroke {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn valid_for(kind: AnnotationKind, stroke: Option<&Self>) -> bool {
        match stroke {
            Some(stroke) if kind.is_stroke() => stroke.validate(),
            Some(stroke) if matches!(kind, AnnotationKind::Rectangle | AnnotationKind::Circle) => {
                stroke.paths.is_empty()
                    && (MIN_STROKE_WIDTH..=MAX_STROKE_WIDTH).contains(&stroke.width)
            }
            None => !kind.is_stroke(),
            _ => false,
        }
    }

    pub fn validate(&self) -> bool {
        if !self.width.is_finite()
            || self.width < MIN_STROKE_WIDTH
            || self.width > MAX_STROKE_WIDTH
            || self.paths.is_empty()
            || self.paths.len() > MAX_STROKE_PATHS
        {
            return false;
        }
        let mut total = 0usize;
        for path in &self.paths {
            if path.len() < 2 {
                return false;
            }
            total = total.saturating_add(path.len());
            if total > MAX_STROKE_POINTS {
                return false;
            }
            if path.iter().any(|(x, y)| {
                !x.is_finite()
                    || !y.is_finite()
                    || !(0.0..=1.0).contains(x)
                    || !(0.0..=1.0).contains(y)
            }) {
                return false;
            }
        }
        true
    }
}

/// Maximum top-level page objects returned for one page.
pub const MAX_PAGE_OBJECTS: usize = 4096;
/// Maximum characters read or written for one text object.
pub const MAX_OBJECT_TEXT_CHARS: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageObjectKind {
    Text,
    Image,
    Path,
    Shading,
    Form,
    Unknown,
}

impl PageObjectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Image => "image",
            Self::Path => "path",
            Self::Shading => "shading",
            Self::Form => "form",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            1 => Self::Text,
            2 => Self::Path,
            3 => Self::Image,
            4 => Self::Shading,
            5 => Self::Form,
            _ => return None,
        })
    }

    pub fn to_u8(self) -> u8 {
        match self {
            Self::Text => 1,
            Self::Path => 2,
            Self::Image => 3,
            Self::Shading => 4,
            Self::Form => 5,
            Self::Unknown => 0,
        }
    }
}

/// Snapshot of one top-level page content object. `index` is temporary and
/// only valid for the page generation reported with it.
#[derive(Clone, Debug, PartialEq)]
pub struct PageObjectInfo {
    pub page: u32,
    pub generation: u64,
    pub index: u32,
    pub kind: PageObjectKind,
    /// Visible bounds in normalized displayed-page coordinates (top-left origin).
    pub bounds: TextRect,
    /// PDF object matrix `[a, b, c, d, e, f]`.
    pub matrix: [f32; 6],
    pub text: Option<String>,
    pub font: Option<String>,
    pub font_size: Option<f32>,
    pub color: Option<AnnotationColor>,
    pub pixel_size: Option<(u32, u32)>,
    pub transparent: bool,
    pub movable: bool,
    pub resizable: bool,
    pub text_editable: bool,
    pub style_edits: u8,
}

#[derive(Clone, Copy)]
pub enum TextStyleEdit {
    Font(TextFont),
    Size(f32),
    Color(AnnotationColor),
}

impl TextStyleEdit {
    pub const FONT: u8 = 1;
    pub const SIZE: u8 = 2;
    pub const COLOR: u8 = 4;

    pub fn flag(self) -> u8 {
        match self {
            Self::Font(_) => Self::FONT,
            Self::Size(_) => Self::SIZE,
            Self::Color(_) => Self::COLOR,
        }
    }
}

pub struct ObjectLayers {
    pub width: i32,
    pub height: i32,
    pub background: Vec<u8>,
    /// Top-down BGRA with straight alpha.
    pub foreground: Vec<u8>,
}

impl ObjectLayers {
    /// High bit distinguishes an annotation index from a page-object index on IPC.
    pub const ANNOTATION_INDEX: u32 = 1 << 31;
    pub const MAX_PIXELS: usize = 2 * 1024 * 1024;

    /// Source patch in original raster pixels, including the glyph antialiasing fringe.
    pub fn crop(bounds: TextRect, [width, height]: [i32; 2]) -> [i32; 4] {
        const PAD: i32 = 3;
        [
            ((bounds.left * f64::from(width)).floor() as i32 - PAD).max(0),
            ((bounds.top * f64::from(height)).floor() as i32 - PAD).max(0),
            ((bounds.right * f64::from(width)).ceil() as i32 + PAD).min(width),
            ((bounds.bottom * f64::from(height)).ceil() as i32 + PAD).min(height),
        ]
    }

    pub fn byte_len(width: i32, height: i32) -> Option<usize> {
        let pixels = usize::try_from(width)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?;
        (pixels > 0 && pixels <= Self::MAX_PIXELS).then_some(pixels * 4)
    }
}

/// Annotation color with straight opacity (alpha 255 is opaque).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnnotationColor {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
    pub alpha: u8,
}

impl AnnotationColor {
    pub const YELLOW: Self = Self {
        red: 255,
        green: 235,
        blue: 59,
        alpha: 128,
    };
    pub const GREEN: Self = Self {
        red: 76,
        green: 200,
        blue: 120,
        alpha: 110,
    };
    pub const BLUE: Self = Self {
        red: 90,
        green: 160,
        blue: 255,
        alpha: 110,
    };
    pub const PINK: Self = Self {
        red: 255,
        green: 120,
        blue: 180,
        alpha: 110,
    };
    pub const ORANGE: Self = Self {
        red: 255,
        green: 160,
        blue: 60,
        alpha: 120,
    };
}

/// Properties of one stored PDF annotation. `index` is the annotation slot on
/// its page in the current document revision; revisions invalidate it.
#[derive(Clone, Debug, PartialEq)]
pub struct AnnotationInfo {
    pub page: u32,
    pub index: u32,
    pub kind: AnnotationKind,
    pub color: AnnotationColor,
    /// Normalized displayed-page box (0..1, top-left origin).
    pub rect: TextRect,
    pub contents: String,
    /// Stroke or border width in PDF points, when the annotation has one.
    pub width: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OcrWord {
    pub text: String,
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

/// Result of one bounded image-compression batch on a page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompressBatch {
    /// Next page-object index to inspect, or the page total when finished.
    pub next: u32,
    /// Total page-level objects reported by the engine.
    pub total: u32,
    /// Image objects replaced in this batch.
    pub replaced: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageDimensions {
    pub width_points: f64,
    pub height_points: f64,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TextFont {
    #[default]
    Helvetica,
    HelveticaBold,
    HelveticaOblique,
    Times,
    TimesBold,
    TimesItalic,
    Courier,
    CourierBold,
    CourierOblique,
}

impl TextFont {
    pub const ALL: [Self; 9] = [
        Self::Helvetica,
        Self::HelveticaBold,
        Self::HelveticaOblique,
        Self::Times,
        Self::TimesBold,
        Self::TimesItalic,
        Self::Courier,
        Self::CourierBold,
        Self::CourierOblique,
    ];

    pub const fn name(self) -> &'static std::ffi::CStr {
        match self {
            Self::Helvetica => c"Helvetica",
            Self::HelveticaBold => c"Helvetica-Bold",
            Self::HelveticaOblique => c"Helvetica-Oblique",
            Self::Times => c"Times-Roman",
            Self::TimesBold => c"Times-Bold",
            Self::TimesItalic => c"Times-Italic",
            Self::Courier => c"Courier",
            Self::CourierBold => c"Courier-Bold",
            Self::CourierOblique => c"Courier-Oblique",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

impl TextAlign {
    pub fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::Left,
            1 => Self::Center,
            2 => Self::Right,
            _ => return None,
        })
    }

    pub fn to_u8(self) -> u8 {
        self as u8
    }
}

/// Image pixels are top-down BGRA with straight alpha.
#[derive(Clone)]
pub struct WatermarkImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl WatermarkImage {
    pub const MAX_PIXELS: usize = 8 * 1024 * 1024;

    pub fn byte_len(width: u32, height: u32) -> Option<usize> {
        let count = (width as usize).checked_mul(height as usize)?;
        (count > 0 && count <= Self::MAX_PIXELS).then_some(4 * count)
    }
}

#[derive(Clone, Copy)]
pub struct WatermarkPlacement {
    pub position: u8,
    pub margin: f64,
    pub rotation: f64,
}

impl WatermarkPlacement {
    /// Returns the displayed center and uniform fit of a rotated rectangle.
    pub fn layout(self, page: [f64; 2], image: [f64; 2]) -> ([f64; 2], f64) {
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let [w, h] = image;
        let bounds = [w * cos.abs() + h * sin.abs(), w * sin.abs() + h * cos.abs()];
        let margin = page[0].min(page[1]) * self.margin / 100.0;
        let fit = ((page[0] - 2.0 * margin) / bounds[0])
            .min((page[1] - 2.0 * margin) / bounds[1])
            .min(1.0);
        let center = |axis: usize, slot| {
            let edge = margin + bounds[axis] * fit * 0.5;
            match slot {
                0 => edge,
                1 => page[axis] * 0.5,
                _ => page[axis] - edge,
            }
        };
        (
            [center(0, self.position % 3), center(1, self.position / 3)],
            fit,
        )
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub enum WatermarkEffect {
    #[default]
    Original,
    White,
    Gray,
    Red,
    Blue,
}

impl WatermarkEffect {
    pub const ALL: [Self; 5] = [
        Self::Original,
        Self::White,
        Self::Gray,
        Self::Red,
        Self::Blue,
    ];

    pub fn apply(self, pixels: &mut [u8]) {
        if matches!(self, Self::Original) {
            return;
        }
        for pixel in pixels.as_chunks_mut::<4>().0 {
            let gray = ((29 * u16::from(pixel[0])
                + 150 * u16::from(pixel[1])
                + 77 * u16::from(pixel[2])
                + 128)
                >> 8) as u8;
            let mid = gray / 2;
            let dark = gray / 4;
            let rgb = match self {
                Self::Original => unreachable!(),
                Self::White => [255; 3],
                Self::Gray => [gray; 3],
                Self::Red => [dark, mid, gray],
                Self::Blue => [gray, mid, dark],
            };
            pixel[..3].copy_from_slice(&rgb);
        }
    }
}

/// One real page-content text object placed by watermark/numbering tools.
/// Coordinates are normalized displayed-page values (0..1, top-left origin);
/// `rotation` is clockwise on screen in degrees; `align` shifts the baseline
/// anchor horizontally relative to the text start.
#[derive(Clone, Debug, PartialEq)]
pub struct TextOverlay {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub size: f32,
    pub font: TextFont,
    pub color: AnnotationColor,
    pub rotation: f32,
    pub align: TextAlign,
}

impl TextOverlay {
    pub fn validate(&self) -> bool {
        let count = self
            .text
            .chars()
            .filter(|ch| *ch != '\0' && *ch != '\r' && *ch != '\n')
            .count();
        if count == 0 || count > 512 || self.text.trim().is_empty() {
            return false;
        }
        self.x.is_finite()
            && (0.0..=1.0).contains(&self.x)
            && self.y.is_finite()
            && (0.0..=1.0).contains(&self.y)
            && self.size.is_finite()
            && (4.0..=144.0).contains(&self.size)
            && self.rotation.is_finite()
            && (-180.0..=180.0).contains(&self.rotation)
    }
}

pub struct Frame {
    pub page: u32,
    pub count: u32,
    pub width: i32,
    pub height: i32,
    /// Tightly packed BGRA pixels, bottom row first.
    pub pixels: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormFieldKind {
    Text,
    Checkbox,
    Radio,
    Combo,
    List,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FormField {
    pub index: u32,
    pub kind: FormFieldKind,
    pub name: String,
    pub value: String,
    pub checked: bool,
    pub read_only: bool,
    pub options: Vec<String>,
    pub selected_options: Vec<u32>,
    pub rect: TextRect,
}

/// Clears owned credential buffers before releasing their storage.
pub fn clear_secret<T: Copy + Default>(data: &mut [T]) {
    for value in data {
        // SAFETY: each element is exclusively borrowed and valid for a volatile write.
        unsafe {
            std::ptr::write_volatile(value, T::default());
        }
    }
}

pub struct Password(Vec<u8>);

impl Password {
    pub const MAX_BYTES: usize = 1024;

    pub fn from_text(text: String) -> Option<Self> {
        let mut bytes = text.into_bytes();
        if bytes.is_empty() || bytes.contains(&0) || bytes.len() > Self::MAX_BYTES {
            clear_secret(&mut bytes);
            return None;
        }
        // Avoid reallocating and leaving a copy of the credential in the old allocation.
        let mut terminated = Vec::with_capacity(bytes.len() + 1);
        terminated.extend_from_slice(&bytes);
        terminated.push(0);
        clear_secret(&mut bytes);
        Some(Self(terminated))
    }

    pub fn as_c_str(&self) -> &std::ffi::CStr {
        std::ffi::CStr::from_bytes_with_nul(&self.0).expect("validated password")
    }
}

impl Drop for Password {
    fn drop(&mut self) {
        clear_secret(&mut self.0);
    }
}

pub trait PdfEngine {
    type Document: PdfDocument;

    /// Whether saved edit snapshots are independently reopened before committing.
    fn validates_snapshots(&self) -> bool {
        false
    }

    fn open(&self, path: &Path, cancel: &Cancellation) -> Result<Self::Document, PdfError>;

    fn open_with_password(
        &self,
        _path: &Path,
        _password: &std::ffi::CStr,
        _cancel: &Cancellation,
    ) -> Result<Self::Document, PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Writes a new PDF combining `indices` from each source path in order.
    fn combine(
        &self,
        _sources: &[(PathBuf, Vec<u32>)],
        _writer: &mut dyn std::io::Write,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }
}

pub trait PdfDocument {
    fn capabilities(&self) -> Capabilities;

    /// Some adapters discover the count on the first successful render.
    fn page_count(&self) -> Option<u32>;

    fn metadata(&mut self, _cancel: &Cancellation) -> Result<Metadata, PdfError> {
        Err(PdfError::Unsupported)
    }

    fn page_dimensions(
        &mut self,
        _page: u32,
        _cancel: &Cancellation,
    ) -> Result<PageDimensions, PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Render a zero-based page. Dimensions may be reduced by backend limits.
    fn render(&mut self, page: u32, cancel: &Cancellation) -> Result<Frame, PdfError>;

    fn extract_text(&mut self, page: u32, cancel: &Cancellation) -> Result<String, PdfError> {
        self.text_page(page, cancel).map(|text| text.text())
    }

    /// Extracts text and per-character geometry for one zero-based page.
    /// Backends without a text layer return `Unsupported`, never an empty page.
    fn text_page(&mut self, _page: u32, _cancel: &Cancellation) -> Result<TextPage, PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Searches one page and returns non-overlapping matches within `limit`.
    /// The default uses the backend text layer; backends without text fail.
    fn search_page(
        &mut self,
        page: u32,
        query: &SearchQuery,
        limit: usize,
        cancel: &Cancellation,
    ) -> Result<Vec<crate::text::TextMatch>, PdfError> {
        let text = self.text_page(page, cancel)?;
        cancel.check()?;
        Ok(crate::text::find_matches(&text, query, limit))
    }

    /// Render a zero-based page with a requested bitmap width.
    /// Backends without width control fall back to their regular render.
    fn render_at_width(
        &mut self,
        page: u32,
        _width: u32,
        cancel: &Cancellation,
    ) -> Result<Frame, PdfError> {
        self.render(page, cancel)
    }

    /// Render a zero-based page for image export at `dpi` (72..=600).
    /// The default derives a width from page dimensions inside the display
    /// raster bounds. PDFium overrides this with a larger export-only budget.
    fn render_for_export(
        &mut self,
        page: u32,
        dpi: u32,
        cancel: &Cancellation,
    ) -> Result<Frame, PdfError> {
        let dimensions = self.page_dimensions(page, cancel)?;
        let width = (dimensions.width_points * f64::from(dpi) / 72.0).round() as u32;
        let width = width.clamp(1, raster::MAX_EXPORT_SIDE.min(raster::MAX_PDFIUM_WIDTH));
        self.render_at_width(page, width, cancel)
    }

    /// True when the backend can structurally edit the open document.
    fn editable(&self) -> bool {
        false
    }

    /// True when the backend can add PDF annotations to the open document.
    fn annotate(&self) -> bool {
        false
    }

    /// Adds a PDF annotation on `page`. `rects` are normalized line boxes in
    /// displayed page coordinates (0..1, top-left origin). `contents` stores
    /// UTF-8 text for notes; text is empty for markup annotations.
    #[allow(clippy::too_many_arguments)]
    fn add_annotation(
        &mut self,
        _page: u32,
        _kind: AnnotationKind,
        _color: AnnotationColor,
        _rects: &[TextRect],
        _contents: Option<&str>,
        _stroke: Option<&AnnotationStroke>,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    fn list_annotations(
        &mut self,
        _cancel: &Cancellation,
    ) -> Result<Vec<AnnotationInfo>, PdfError> {
        Err(PdfError::Unsupported)
    }

    #[allow(clippy::too_many_arguments)]
    fn update_annotation(
        &mut self,
        _page: u32,
        _index: u32,
        _color: Option<AnnotationColor>,
        _contents: Option<&str>,
        _width: Option<f32>,
        _bounds: Option<crate::text::TextRect>,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    fn remove_annotation(
        &mut self,
        _page: u32,
        _index: u32,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Inserts real page content text using a standard PDF font. `x` and `y`
    /// are normalized displayed-page coordinates (0..1, top-left origin) of
    /// the text baseline start; `size` is in PDF points.
    #[allow(clippy::too_many_arguments)]
    fn insert_text(
        &mut self,
        page: u32,
        text: &str,
        x: f64,
        y: f64,
        size: f32,
        color: AnnotationColor,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        self.insert_text_with_font(page, text, x, y, size, TextFont::Helvetica, color, cancel)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_text_with_font(
        &mut self,
        _page: u32,
        _text: &str,
        _x: f64,
        _y: f64,
        _size: f32,
        _font: TextFont,
        _color: AnnotationColor,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Lists interactive AcroForm widget annotations on a page.
    fn list_form_fields(
        &mut self,
        _page: u32,
        _cancel: &Cancellation,
    ) -> Result<Vec<FormField>, PdfError> {
        Ok(Vec::new())
    }

    /// Replaces the text value of one AcroForm text field using form events.
    fn set_form_text(
        &mut self,
        _page: u32,
        _field: u32,
        _text: &str,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Adds invisible, searchable text objects from OCR words. Rects are
    /// normalized to the rendered page (top-left origin) and converted to
    /// page coordinates with rotation and CropBox applied.
    fn add_ocr_text_layer(
        &mut self,
        _page: u32,
        _words: &[OcrWord],
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Recompresses oversized image objects as JPEG at `max_dpi` and returns
    /// the number of replaced image objects. Conservative: skips images with
    /// alpha/soft masks or unsafe geometry.
    fn compress_images(
        &mut self,
        _max_dpi: u32,
        _quality: u8,
        _cancel: &Cancellation,
    ) -> Result<u32, PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Compresses at most `limit` page-level objects starting at `start` on
    /// one page. Lets callers report real progress and cancel between objects.
    fn compress_objects(
        &mut self,
        _page: u32,
        _max_dpi: u32,
        _quality: u8,
        _start: u32,
        _limit: u32,
        _cancel: &Cancellation,
    ) -> Result<CompressBatch, PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Toggles a checkbox or selects a radio button widget with form events.
    fn toggle_form_field(
        &mut self,
        _page: u32,
        _field: u32,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Selects one option of a combobox or listbox widget.
    fn select_form_option(
        &mut self,
        _page: u32,
        _field: u32,
        _option: u32,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Inserts real page-content text objects (watermarks, page numbers or
    /// headers/footers) on one page in a single content regeneration. The
    /// caller batches multiple pages into one history transaction.
    #[allow(clippy::too_many_arguments)]
    fn add_text_overlays(
        &mut self,
        _page: u32,
        _overlays: &[TextOverlay],
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Inserts a real JPEG or PNG page content image. `x` and `y` are the
    /// normalized displayed-page top-left corner; `width` and `height` are
    /// normalized displayed-page dimensions (0..1).
    #[allow(clippy::too_many_arguments)]
    fn prepare_image_watermark(
        &mut self,
        _image: &mut WatermarkImage,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    fn place_image_watermark(
        &mut self,
        _page: u32,
        _placement: WatermarkPlacement,
        _scale: f64,
        _last: bool,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    fn place_image_watermark_batch(
        &mut self,
        pages: &[u32],
        placement: WatermarkPlacement,
        scale: f64,
        last: bool,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        if pages.is_empty()
            || pages.len() > WATERMARK_BATCH_PAGES
            || !pages.windows(2).all(|pair| pair[0] < pair[1])
            || pages
                .last()
                .is_some_and(|&page| page >= self.page_count().unwrap_or(0))
        {
            return Err(PdfError::InvalidPage);
        }
        for (index, &page) in pages.iter().enumerate() {
            cancel.check()?;
            self.place_image_watermark(
                page,
                placement,
                scale,
                last && index + 1 == pages.len(),
                cancel,
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_image(
        &mut self,
        _page: u32,
        _data: &[u8],
        _x: f64,
        _y: f64,
        _width: f64,
        _height: f64,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Lists top-level content objects on one page in paint order.
    fn list_page_objects(
        &mut self,
        _page: u32,
        _cancel: &Cancellation,
    ) -> Result<Vec<PageObjectInfo>, PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Translates one top-level object by normalized display coordinates.
    #[allow(clippy::too_many_arguments)]
    fn move_object_rotated(
        &mut self,
        page: u32,
        index: u32,
        generation: u64,
        dx: f64,
        dy: f64,
        rotation: f64,
        cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        if rotation != 0.0 {
            return Err(PdfError::Unsupported);
        }
        self.move_object(page, index, generation, dx, dy, cancel)
    }

    fn move_object(
        &mut self,
        _page: u32,
        _index: u32,
        _generation: u64,
        _dx: f64,
        _dy: f64,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Scales one top-level object around its visible top-left corner.
    #[allow(clippy::too_many_arguments)]
    fn scale_object(
        &mut self,
        _page: u32,
        _index: u32,
        _generation: u64,
        _sx: f64,
        _sy: f64,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Removes one top-level object from the page content.
    fn remove_object(
        &mut self,
        _page: u32,
        _index: u32,
        _generation: u64,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    fn edit_text_style(
        &mut self,
        _page: u32,
        _index: u32,
        _generation: u64,
        _edit: TextStyleEdit,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    fn object_layers(
        &mut self,
        _page: u32,
        _index: u32,
        _generation: u64,
        _size: [i32; 2],
        _cancel: &Cancellation,
    ) -> Result<ObjectLayers, PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Replaces the text of one top-level text object.
    fn set_object_text(
        &mut self,
        _page: u32,
        _index: u32,
        _generation: u64,
        _text: &str,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Move the selected pages to the destination slot. Indices are zero-based
    /// and must be unique. The destination must be a valid slot after removing
    /// the moved pages, as defined by the backend.
    fn move_pages(
        &mut self,
        _page_indices: &[u32],
        _dest_page_index: u32,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Delete the selected pages. Duplicate indices are rejected.
    fn delete_pages(
        &mut self,
        _page_indices: &[u32],
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Set page rotation in clockwise quarter turns (0 = 0°, 1 = 90°, 2 = 180°,
    /// 3 = 270°), matching PDFium's `FPDFPage_SetRotation` values.
    fn set_page_rotation(
        &mut self,
        _page: u32,
        _quarter_turns: u8,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Reads page rotation in clockwise quarter turns (0..=3).
    fn page_rotation(&mut self, _page: u32, _cancel: &Cancellation) -> Result<u8, PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Insert a blank page at `index` using the dimensions of the page that
    /// precedes it, or of the first page when `index` is zero.
    fn insert_blank_page(&mut self, _index: u32, _cancel: &Cancellation) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Duplicate a page and insert the copy at `dest_index`.
    fn duplicate_page(
        &mut self,
        _page: u32,
        _dest_index: u32,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Import pages from another local PDF at `dest_index`.
    /// Pass a PDFium-style 1-based `range` (for example `"1-3,5"`) or
    /// zero-based `indices`; when both are `None` every page is imported.
    /// Passing both a range and indices is invalid.
    fn import_pages(
        &mut self,
        _source: &Path,
        _range: Option<&str>,
        _indices: Option<&[u32]>,
        _dest_index: u32,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    /// Save the current document state as a PDF copy into `writer`.
    /// Writes a new PDF containing only `page_indices`, in the given order.
    fn extract_pages(
        &mut self,
        _page_indices: &[u32],
        _writer: &mut dyn std::io::Write,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }

    fn save_as_copy(
        &mut self,
        _writer: &mut dyn std::io::Write,
        _cancel: &Cancellation,
    ) -> Result<(), PdfError> {
        Err(PdfError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_is_visible_to_clones() {
        let owner = Cancellation::default();
        let worker = owner.clone();
        assert_eq!(worker.check(), Ok(()));
        owner.cancel();
        assert_eq!(worker.check(), Err(PdfError::Cancelled));
    }

    #[test]
    fn stroke_validation_bounds_width_paths_and_points() {
        let ok = AnnotationStroke {
            width: 3.0,
            paths: vec![vec![(0.0, 0.0), (1.0, 1.0)]],
        };
        assert!(ok.validate());
        let mut bad = ok.clone();
        bad.width = 0.0;
        assert!(!bad.validate());
        let mut bad = ok.clone();
        bad.width = f32::NAN;
        assert!(!bad.validate());
        let mut bad = ok.clone();
        bad.paths = vec![vec![(0.0, 0.0)]];
        assert!(!bad.validate());
        let mut bad = ok.clone();
        bad.paths = vec![vec![(0.0, 0.0), (1.1, 0.5)]];
        assert!(!bad.validate());
        let mut bad = ok.clone();
        bad.paths = vec![vec![(0.0, 0.0), (f64::NAN, 0.5)]];
        assert!(!bad.validate());
        let mut bad = ok.clone();
        bad.paths = vec![ok.paths[0].clone(); MAX_STROKE_PATHS + 1];
        assert!(!bad.validate());
        let mut bad = ok.clone();
        bad.paths = vec![vec![(0.5, 0.5); MAX_STROKE_POINTS + 1]];
        assert!(!bad.validate());
        assert!(AnnotationKind::from_u8(8) == Some(AnnotationKind::Ink));
        assert!(AnnotationKind::from_u8(9).is_none());
        assert!(AnnotationKind::Line.is_stroke() && !AnnotationKind::Circle.is_stroke());
    }

    #[test]
    fn jpeg_dimensions_rejects_truncated_and_oversized_headers() {
        assert!(super::jpeg_dimensions(&[0xFF, 0xD8, 0xFF]).is_none());
        let mut sof = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08];
        sof.extend_from_slice(&320u16.to_be_bytes());
        sof.extend_from_slice(&420u16.to_be_bytes());
        sof.extend_from_slice(&[0x01, 0x01, 0x11, 0x00, 0xFF, 0xD9]);
        assert_eq!(super::jpeg_dimensions(&sof), Some((420, 320)));
        let mut huge = sof.clone();
        huge[7..9].copy_from_slice(&20_000u16.to_be_bytes());
        assert!(super::jpeg_dimensions(&huge).is_none());
    }

    #[test]
    fn raster_bounds_scale_extreme_pages_proportionally() {
        use super::raster::{MAX_HEIGHT, MAX_PIXELS, MAX_WIDTH, dimensions};
        assert_eq!(dimensions(900, 595.0, 842.0), Some((900, 1274)));
        assert_eq!(dimensions(1400, 595.0, 842.0), Some((1400, 1981)));
        // Wide 3000x20 page: full requested width, minimum one pixel high.
        assert_eq!(dimensions(900, 3000.0, 20.0), Some((900, 6)));
        // Tall 20x3000 page: width is reduced so height stays in bounds.
        assert_eq!(dimensions(900, 20.0, 3000.0), Some((26, 3900)));
        for (requested, w, h) in [
            (0, 595.0, 842.0),
            (super::raster::MAX_PDFIUM_WIDTH + 1, 595.0, 842.0),
            (900, 0.0, 842.0),
            (900, 595.0, f64::NAN),
            (900, 595.0, f64::INFINITY),
            (900, 1.0, 1e12),
        ] {
            assert_eq!(dimensions(requested, w, h), None, "{requested} {w} {h}");
        }
        for (w, h) in [(1400.0, 4000.0), (3000.0, 20.0), (20.0, 3000.0)] {
            let (width, height) = dimensions(MAX_WIDTH, w, h).unwrap();
            assert!(width <= MAX_WIDTH);
            assert!(height <= MAX_HEIGHT);
            assert!(u64::from(width) * u64::from(height) <= MAX_PIXELS);
        }
    }
}
