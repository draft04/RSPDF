//! Versioned binary IPC protocol shared by the RSPDF reader and its PDFium
//! auxiliary process. All integers are little-endian; every frame is an 8-byte
//! header (version, message type, payload length) followed by the payload.

use crate::text::{MAX_CHARS_PER_PAGE, TextChar, TextPage, TextRect};
use std::path::Path;

/// Current protocol version. Increment when message layouts change.
pub const PROTOCOL_VERSION: u16 = 15;
/// Size of the frame header in bytes.
pub const HEADER_SIZE: usize = 8;
/// Maximum payload accepted in either direction. One BGRA frame at the shared
/// raster bounds needs about 23 MiB, so 64 MiB leaves room for saved copies.
pub const MAX_PAYLOAD: usize = 64 * 1024 * 1024;
/// Maximum number of pages accepted in an editing request.
pub const MAX_PAGES_PER_REQUEST: usize = 100_000;

/// Message identifiers. Values are part of the wire format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum MessageType {
    Handshake = 1,
    OpenDocument = 2,
    CloseDocument = 3,
    GetCapabilities = 4,
    GetPageCount = 5,
    GetPageDimensions = 6,
    RenderPage = 7,
    ExtractText = 8,
    GetTextPage = 9,
    Shutdown = 11,
    SetPageRotation = 12,
    MovePages = 13,
    DeletePages = 14,
    InsertBlankPage = 15,
    DuplicatePage = 16,
    ImportPages = 17,
    SaveAs = 18,
    GetPageRotation = 19,
    ExtractPages = 20,
    CombinePages = 21,
    AddAnnotation = 22,
    ListAnnotations = 23,
    UpdateAnnotation = 24,
    RemoveAnnotation = 25,
    InsertText = 26,
    InsertImage = 27,
    ListPageObjects = 28,
    MoveObject = 29,
    ScaleObject = 30,
    RemoveObject = 31,
    SetObjectText = 32,
    RenderForExport = 33,
    AddTextOverlays = 34,
    ListFormFields = 35,
    SetFormText = 36,
    ToggleFormField = 37,
    SelectFormOption = 38,
    CompressImages = 39,
    AddOcrTextLayer = 40,
    EditTextStyle = 41,
    ObjectLayers = 42,
    PrepareImageWatermark = 43,
    PlaceImageWatermark = 44,
    CompressObjects = 45,
    PlaceImageWatermarkBatch = 46,
}

impl MessageType {
    pub fn from_u16(value: u16) -> Option<Self> {
        Some(match value {
            1 => Self::Handshake,
            2 => Self::OpenDocument,
            3 => Self::CloseDocument,
            4 => Self::GetCapabilities,
            5 => Self::GetPageCount,
            6 => Self::GetPageDimensions,
            7 => Self::RenderPage,
            8 => Self::ExtractText,
            9 => Self::GetTextPage,
            11 => Self::Shutdown,
            12 => Self::SetPageRotation,
            13 => Self::MovePages,
            14 => Self::DeletePages,
            15 => Self::InsertBlankPage,
            16 => Self::DuplicatePage,
            17 => Self::ImportPages,
            18 => Self::SaveAs,
            19 => Self::GetPageRotation,
            20 => Self::ExtractPages,
            21 => Self::CombinePages,
            22 => Self::AddAnnotation,
            23 => Self::ListAnnotations,
            24 => Self::UpdateAnnotation,
            25 => Self::RemoveAnnotation,
            26 => Self::InsertText,
            27 => Self::InsertImage,
            28 => Self::ListPageObjects,
            29 => Self::MoveObject,
            30 => Self::ScaleObject,
            31 => Self::RemoveObject,
            32 => Self::SetObjectText,
            33 => Self::RenderForExport,
            34 => Self::AddTextOverlays,
            35 => Self::ListFormFields,
            36 => Self::SetFormText,
            37 => Self::ToggleFormField,
            38 => Self::SelectFormOption,
            39 => Self::CompressImages,
            40 => Self::AddOcrTextLayer,
            41 => Self::EditTextStyle,
            42 => Self::ObjectLayers,
            43 => Self::PrepareImageWatermark,
            44 => Self::PlaceImageWatermark,
            45 => Self::CompressObjects,
            46 => Self::PlaceImageWatermarkBatch,
            _ => return None,
        })
    }
}

/// Error codes transported in response frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ErrorCode {
    Ok = 0,
    Cancelled = 1,
    Unsupported = 2,
    InvalidPage = 3,
    InvalidDocument = 4,
    PasswordProtected = 5,
    Access = 6,
    Render = 7,
    Backend = 8,
}

impl ErrorCode {
    pub fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::Ok,
            1 => Self::Cancelled,
            2 => Self::Unsupported,
            3 => Self::InvalidPage,
            4 => Self::InvalidDocument,
            5 => Self::PasswordProtected,
            6 => Self::Access,
            7 => Self::Render,
            8 => Self::Backend,
            _ => return None,
        })
    }
}

/// Encodes a frame header for a payload of `payload_len` bytes.
pub fn encode_header(
    message: MessageType,
    payload_len: usize,
) -> Result<[u8; HEADER_SIZE], String> {
    if payload_len > MAX_PAYLOAD {
        return Err(format!("IPC payload too large: {payload_len}"));
    }
    let len = u32::try_from(payload_len).map_err(|_| "IPC payload too large".to_string())?;
    let mut header = [0u8; HEADER_SIZE];
    header[0..2].copy_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    header[2..4].copy_from_slice(&(message as u16).to_le_bytes());
    header[4..8].copy_from_slice(&len.to_le_bytes());
    Ok(header)
}

/// Decodes and validates a frame header.
pub fn decode_header(header: &[u8; HEADER_SIZE]) -> Result<(MessageType, usize), String> {
    let version = u16::from_le_bytes([header[0], header[1]]);
    if version != PROTOCOL_VERSION {
        return Err(format!(
            "IPC protocol version mismatch: got {version}, expected {PROTOCOL_VERSION}"
        ));
    }
    let kind = u16::from_le_bytes([header[2], header[3]]);
    let message =
        MessageType::from_u16(kind).ok_or_else(|| format!("Unknown IPC message {kind}"))?;
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if len > MAX_PAYLOAD {
        return Err(format!("IPC payload too large: {len}"));
    }
    Ok((message, len))
}

/// Successful response status byte plus payload helpers.
pub struct PayloadWriter(Vec<u8>);

impl PayloadWriter {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    pub fn ok() -> Self {
        let mut writer = Self::new();
        writer.u8(ErrorCode::Ok as u8);
        writer
    }

    pub fn error(code: ErrorCode, message: &str) -> Self {
        let mut writer = Self::new();
        writer.u8(code as u8);
        writer.string(message);
        writer
    }

    pub fn u8(&mut self, value: u8) -> &mut Self {
        self.0.push(value);
        self
    }

    pub fn u32(&mut self, value: u32) -> &mut Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn i32(&mut self, value: i32) -> &mut Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn u64(&mut self, value: u64) -> &mut Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn f64(&mut self, value: f64) -> &mut Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn string(&mut self, value: &str) -> &mut Self {
        let bytes = value.as_bytes();
        self.u32(bytes.len() as u32);
        self.0.extend_from_slice(bytes);
        self
    }

    pub fn bytes(&mut self, value: &[u8]) -> &mut Self {
        self.0.extend_from_slice(value);
        self
    }

    pub fn indices(&mut self, values: &[u32]) -> &mut Self {
        self.u32(values.len() as u32);
        for &value in values {
            self.u32(value);
        }
        self
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl Default for PayloadWriter {
    fn default() -> Self {
        Self::new()
    }
}

/// Cursor over a received payload with bounds checked reads.
pub struct PayloadReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> PayloadReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.position)
    }

    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.position.min(self.data.len())..]
    }

    pub fn u8(&mut self) -> Result<u8, String> {
        let bytes = self.take(1)?;
        Ok(bytes[0])
    }

    pub fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub fn i32(&mut self) -> Result<i32, String> {
        Ok(self.u32()? as i32)
    }

    pub fn u64(&mut self) -> Result<u64, String> {
        let bytes = self.take(8)?;
        let mut array = [0u8; 8];
        array.copy_from_slice(bytes);
        Ok(u64::from_le_bytes(array))
    }

    pub fn f64(&mut self) -> Result<f64, String> {
        let bytes = self.take(8)?;
        let mut array = [0u8; 8];
        array.copy_from_slice(bytes);
        Ok(f64::from_le_bytes(array))
    }

    pub fn string(&mut self) -> Result<String, String> {
        let len = self.u32()? as usize;
        if len > self.remaining() {
            return Err("IPC string exceeds payload".into());
        }
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| "IPC string is not UTF-8".into())
    }

    pub fn path(&mut self) -> Result<std::path::PathBuf, String> {
        let text = self.string()?;
        if text.is_empty() || text.contains('\0') {
            return Err("Invalid IPC path".into());
        }
        Ok(Path::new(&text).to_path_buf())
    }

    pub fn bytes(&mut self) -> Result<Vec<u8>, String> {
        let len = self.u32()? as usize;
        if len > self.remaining() {
            return Err("IPC bytes exceed payload".into());
        }
        Ok(self.take(len)?.to_vec())
    }

    pub fn indices(&mut self) -> Result<Vec<u32>, String> {
        let count = self.u32()? as usize;
        if count > MAX_PAGES_PER_REQUEST {
            return Err("Too many page indices in IPC request".into());
        }
        if count * 4 > self.remaining() {
            return Err("IPC page index list exceeds payload".into());
        }
        let mut indices = Vec::with_capacity(count);
        for _ in 0..count {
            indices.push(self.u32()?);
        }
        Ok(indices)
    }

    pub fn finish(&mut self) -> Result<(), String> {
        if self.remaining() == 0 {
            Ok(())
        } else {
            Err("Unexpected trailing bytes in IPC payload".into())
        }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        if len > self.remaining() {
            return Err("IPC payload truncated".into());
        }
        let start = self.position;
        self.position += len;
        Ok(&self.data[start..self.position])
    }
}

/// Appends a full text page with per-character geometry after the OK status.
pub fn write_text_page(writer: &mut PayloadWriter, page: &TextPage) {
    writer.u32(page.page);
    writer.f64(page.width_points);
    writer.f64(page.height_points);
    writer.u32(page.chars.len() as u32);
    for entry in &page.chars {
        writer.u32(entry.unicode);
        match entry.rect {
            Some(rect) => {
                writer.u8(1);
                writer.f64(rect.left);
                writer.f64(rect.top);
                writer.f64(rect.right);
                writer.f64(rect.bottom);
            }
            None => {
                writer.u8(0);
            }
        }
    }
}

/// Decodes a text page and enforces the shared text bounds.
pub fn read_text_page(reader: &mut PayloadReader<'_>) -> Result<TextPage, String> {
    let page = reader.u32()?;
    let width_points = reader.f64()?;
    let height_points = reader.f64()?;
    let count = reader.u32()? as usize;
    if count > MAX_CHARS_PER_PAGE {
        return Err("IPC text page exceeds character bound".into());
    }
    if count * 5 > reader.remaining() {
        return Err("IPC text page exceeds payload".into());
    }
    let mut chars = Vec::with_capacity(count);
    for _ in 0..count {
        let unicode = reader.u32()?;
        let rect = match reader.u8()? {
            0 => None,
            1 => Some(TextRect {
                left: reader.f64()?,
                top: reader.f64()?,
                right: reader.f64()?,
                bottom: reader.f64()?,
            }),
            _ => return Err("Invalid IPC text rectangle flag".into()),
        };
        chars.push(TextChar { unicode, rect });
    }
    let text = TextPage {
        page,
        width_points,
        height_points,
        chars,
    };
    text.validate().map_err(str::to_string)?;
    Ok(text)
}

/// Response status from a server reply. On success returns a reader placed
/// after the status byte.
pub fn read_status<'a>(payload: &'a [u8]) -> Result<PayloadReader<'a>, (ErrorCode, String)> {
    let mut reader = PayloadReader::new(payload);
    let code = reader
        .u8()
        .ok()
        .and_then(ErrorCode::from_u8)
        .ok_or_else(|| {
            (
                ErrorCode::Backend,
                "Invalid IPC response status".to_string(),
            )
        })?;
    if code == ErrorCode::Ok {
        Ok(reader)
    } else {
        let message = reader.string().unwrap_or_default();
        Err((code, message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trip_and_validation() {
        let header = encode_header(MessageType::MovePages, 12).unwrap();
        assert_eq!(
            decode_header(&header).unwrap(),
            (MessageType::MovePages, 12)
        );

        let mut wrong_version = header;
        wrong_version[0..2].copy_from_slice(&PROTOCOL_VERSION.wrapping_add(1).to_le_bytes());
        assert!(
            decode_header(&wrong_version)
                .unwrap_err()
                .contains("version")
        );

        let mut unknown = header;
        unknown[2..4].copy_from_slice(&999u16.to_le_bytes());
        assert!(decode_header(&unknown).unwrap_err().contains("Unknown"));

        let mut oversized = header;
        oversized[4..8].copy_from_slice(&((MAX_PAYLOAD + 1) as u32).to_le_bytes());
        assert!(decode_header(&oversized).unwrap_err().contains("too large"));

        assert!(encode_header(MessageType::Handshake, MAX_PAYLOAD + 1).is_err());
    }

    #[test]
    fn header_rejects_corrupt_truncated_and_overflow_frames() {
        // A truncated header cannot even be represented as HEADER_SIZE bytes;
        // every partial read leaves bytes less than HEADER_SIZE and the server
        // treats it as EOF without parsing a frame.
        let header = encode_header(MessageType::Handshake, 0).unwrap();
        assert_eq!(decode_header(&header).unwrap(), (MessageType::Handshake, 0));

        let mut zero = [0u8; HEADER_SIZE];
        assert!(decode_header(&zero).unwrap_err().contains("version"));
        zero[0..2].copy_from_slice(&PROTOCOL_VERSION.to_le_bytes());
        zero[2..4].copy_from_slice(&0u16.to_le_bytes());
        assert!(decode_header(&zero).is_err(), "message type 0 is invalid");
        let mut empty = encode_header(MessageType::Shutdown, 0).unwrap();
        assert_eq!(decode_header(&empty).unwrap(), (MessageType::Shutdown, 0));
        empty[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_header(&empty).unwrap_err().contains("too large"));

        let mut max = encode_header(MessageType::RenderPage, MAX_PAYLOAD).unwrap();
        assert_eq!(decode_header(&max).unwrap().1, MAX_PAYLOAD);
        max[4..8].copy_from_slice(&((MAX_PAYLOAD + 1) as u32).to_le_bytes());
        assert!(decode_header(&max).unwrap_err().contains("too large"));
    }

    #[test]
    fn payload_rejects_truncated_values_and_trailing_bytes() {
        let mut writer = PayloadWriter::ok();
        writer.u32(7).string("abc");
        let payload = writer.into_vec();
        let mut reader = read_status(&payload).unwrap();
        assert_eq!(reader.u32().unwrap(), 7);
        assert_eq!(reader.string().unwrap(), "abc");
        let mut truncated = PayloadReader::new(&payload[1..3]);
        assert!(truncated.u32().is_err());
        assert!(PayloadReader::new(&[]).string().is_err());
        assert!(PayloadReader::new(&[1, 0, 0]).string().is_err());
        let mut one = PayloadReader::new(&[1]);
        assert!(one.u8().is_ok());
        assert!(one.u8().is_err());
        assert!(PayloadReader::new(&[0; 7]).u64().is_err());
        assert!(PayloadReader::new(&[0; 3]).f64().is_err());
        reader.finish().unwrap();
        let mut trailing = PayloadReader::new(&payload);
        assert!(trailing.finish().is_err());
        assert!(read_status(&[]).is_err());
        assert!(read_status(&[0]).is_ok());
        let invalid_code = [250u8];
        assert!(read_status(&invalid_code).is_err());
    }

    #[test]
    fn payload_round_trip_and_bounds() {
        let mut writer = PayloadWriter::ok();
        writer.string("hola").u32(7).i32(-2).indices(&[0, 4]);

        let payload = writer.into_vec();
        let (code, message) = read_status(&payload)
            .err()
            .unwrap_or((ErrorCode::Ok, String::new()));
        assert_eq!(code, ErrorCode::Ok);
        assert!(message.is_empty());

        let mut reader = read_status(&payload).unwrap();
        assert_eq!(reader.string().unwrap(), "hola");
        assert_eq!(reader.u32().unwrap(), 7);
        assert_eq!(reader.i32().unwrap(), -2);
        assert_eq!(reader.indices().unwrap(), [0, 4]);
        reader.finish().unwrap();

        assert!(PayloadReader::new(&[1, 2]).u32().is_err());
        assert!(PayloadReader::new(&[]).u8().is_err());

        let error = PayloadWriter::error(ErrorCode::Access, "denied").into_vec();
        let (code, message) = read_status(&error).err().unwrap();
        assert_eq!(code, ErrorCode::Access);
        assert_eq!(message, "denied");

        let mut bad_count = PayloadWriter::ok();
        bad_count.u32(MAX_PAGES_PER_REQUEST as u32 + 1);
        let payload = bad_count.into_vec();
        assert!(read_status(&payload).unwrap().indices().is_err());
    }
}
